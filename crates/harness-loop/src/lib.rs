//! Control loop: observe -> decide -> act -> feed back, with budgets.
//!
//! The policy is the model seam. `ScriptedPolicy` is deterministic and exists
//! for tests and demos; a provider policy implements the same trait, receiving
//! the compiled prompt and the transcript.
//!
//! Every turn assembles context through `harness-context` (so compaction and
//! budget pressure are real), and every tool call goes through
//! `harness-tools` (so the sandbox applies).

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use harness_context::{compile, next_compaction, token};
use harness_guard::{check_call, redact, Guardrails, Verdict};
use harness_core::{Config as ContextConfig, Event, LoggedEvent, Seq};
use harness_tools::parse::{Format, ParsedCall};
use harness_tools::{catalog, Router, ToolSpec};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    MaxTurns,
    MaxToolCalls,
    TokenBudget,
    Timeout,
    Stall,
    Cancelled,
    Error,
}

#[derive(Clone, Debug)]
pub enum Step {
    /// Assistant message with no tool call; the loop continues.
    Say(String),
    Call { name: String, args: Value },
    Delegate { agent: String, task: String },
    /// Terminal answer.
    Finish(String),
    /// Terminal failure: provider, policy, or harness bug.
    Fail(String),
}

/// Everything a policy may look at. `prompt` is the assembled context, so a
/// provider policy can send it verbatim.
pub struct PolicyContext<'a> {
    pub agent: &'a str,
    pub task: &'a str,
    pub turn: u32,
    pub prompt: &'a str,
    pub remaining_tokens: u32,
    pub history: &'a [StepRecord],
    pub tools: &'a [ToolSpec],
}

pub trait Policy: Send {
    fn name(&self) -> &str;
    fn next(&mut self, ctx: &PolicyContext) -> Step;
}

/// Deterministic policy: replays steps, then finishes.
pub struct ScriptedPolicy {
    name: String,
    steps: VecDeque<Step>,
    closing: String,
}

impl ScriptedPolicy {
    pub fn new(name: &str, steps: Vec<Step>) -> Self {
        Self {
            name: name.to_string(),
            steps: steps.into(),
            closing: "script exhausted".into(),
        }
    }

    pub fn closing(mut self, text: &str) -> Self {
        self.closing = text.to_string();
        self
    }
}

impl Policy for ScriptedPolicy {
    fn name(&self) -> &str {
        &self.name
    }

    fn next(&mut self, _ctx: &PolicyContext) -> Step {
        self.steps
            .pop_front()
            .unwrap_or_else(|| Step::Finish(self.closing.clone()))
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub turn: u32,
    pub kind: String,
    pub label: String,
    pub detail: String,
    pub ok: bool,
    pub tokens: u32,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubRun {
    pub agent: String,
    pub task: String,
    pub status: Status,
    pub turns: u32,
    pub tool_calls: u32,
    pub tokens: u32,
    pub summary: String,
    pub duration_ms: u64,
    pub steps: Vec<StepRecord>,
    pub children: Vec<SubRun>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    pub command: String,
    pub ok: bool,
    pub exit: Option<i32>,
    pub duration_ms: u64,
    pub output: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReport {
    pub agent: String,
    pub task: String,
    pub status: Status,
    pub reason: String,
    pub turns: u32,
    pub tool_calls: u32,
    /// Context tokens in the final assembled plan.
    pub tokens: u32,
    /// Estimated tokens of everything appended to the transcript.
    pub total_tokens: u32,
    pub duration_ms: u64,
    pub final_text: Option<String>,
    pub steps: Vec<StepRecord>,
    pub children: Vec<SubRun>,
    pub blocked: u32,
    pub redactions: u32,
    pub verifications: Vec<Verification>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// Full event log for this run, seeded from history when continuing a
    /// session. Not serialized: the daemon owns it, the UI uses `steps`.
    #[serde(skip)]
    pub transcript: Vec<LoggedEvent>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub max_turns: u32,
    pub max_tool_calls: u32,
    pub max_context_tokens: u32,
    pub max_total_tokens: u32,
    pub max_seconds: u64,
    pub stall_after: u32,
    pub max_depth: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_turns: 12,
            max_tool_calls: 24,
            max_context_tokens: 8192,
            max_total_tokens: 120_000,
            max_seconds: 120,
            stall_after: 3,
            max_depth: 2,
        }
    }
}

pub struct Runner {
    router: Arc<Router>,
    limits: Limits,
    guards: Guardrails,
    verifiers: Vec<String>,
    history: Vec<LoggedEvent>,
    cancel: Option<Arc<AtomicBool>>,
    agents: BTreeMap<String, Box<dyn Policy>>,
}

impl Runner {
    pub fn new(router: Arc<Router>) -> Self {
        Self {
            router,
            limits: Limits::default(),
            guards: Guardrails::default(),
            verifiers: Vec::new(),
            history: Vec::new(),
            cancel: None,
            agents: BTreeMap::new(),
        }
    }

    /// Seed the lead agent with a prior transcript so follow-up prompts see
    /// the conversation (and any recorded compactions) instead of starting cold.
    pub fn history(mut self, events: Vec<LoggedEvent>) -> Self {
        self.history = events;
        self
    }

    /// Cooperative cancellation: checked between steps, so it takes effect
    /// after the in-flight model call or tool returns.
    pub fn cancel(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancel = Some(flag);
        self
    }

    pub fn guards(mut self, guards: Guardrails) -> Self {
        self.guards = guards;
        self
    }

    pub fn verifiers(mut self, verifiers: Vec<String>) -> Self {
        self.verifiers = verifiers;
        self
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn agent(mut self, policy: Box<dyn Policy>) -> Self {
        self.agents.insert(policy.name().to_string(), policy);
        self
    }

    pub fn run(&mut self, lead: &str, task: &str) -> RunReport {
        let seed = std::mem::take(&mut self.history);
        self.run_agent(lead, task, 0, seed)
    }

    fn run_agent(
        &mut self,
        name: &str,
        task: &str,
        depth: u32,
        seed: Vec<LoggedEvent>,
    ) -> RunReport {
        let started = Instant::now();
        let Some(mut policy) = self.agents.remove(name) else {
            return error_report(name, task, format!("unknown agent `{name}`"));
        };

        let context = context_config(name, task, self.limits.max_context_tokens);
        let mut trace = TraceWriter::start(self.router.root(), name);
        trace.event(serde_json::json!({
            "type": "start", "agent": name, "task": task, "limits": &self.limits, "ts": now_millis()
        }));
        let mut log = Log::from_events(seed);
        log.push(Event::User { text: task.to_string() });

        let mut records: Vec<StepRecord> = Vec::new();
        let mut children: Vec<SubRun> = Vec::new();
        let status;
        let reason;
        let mut final_text: Option<String> = None;
        let mut turns = 0u32;
        let mut calls = 0u32;
        let mut total_tokens = 0u32;
        let mut last_call = String::new();
        let mut repeats = 0u32;
        let mut blocked = 0u32;
        let mut redactions = 0u32;
        let mut verifications: Vec<Verification> = Vec::new();

        loop {
            if self
                .cancel
                .as_ref()
                .map(|flag| flag.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                reason = "cancelled by the caller".into();
                status = Status::Cancelled;
                break;
            }
            if turns >= self.limits.max_turns {
                reason = format!("stopped after {} turns", self.limits.max_turns);
                status = Status::MaxTurns;
                break;
            }
            if started.elapsed() > Duration::from_secs(self.limits.max_seconds) {
                reason = format!("stopped after {}s", self.limits.max_seconds);
                status = Status::Timeout;
                break;
            }
            if total_tokens > self.limits.max_total_tokens {
                reason = format!("token ceiling {} reached", self.limits.max_total_tokens);
                status = Status::TokenBudget;
                break;
            }

            // Observe: assemble (and compact if needed) before deciding.
            let mut plan = compile(&log.events, &context);
            if plan.used > plan.effective {
                for _ in 0..8 {
                    let Some(record) = next_compaction(&log.events, &context) else {
                        break;
                    };
                    log.push(record);
                    plan = compile(&log.events, &context);
                    if plan.used <= plan.effective {
                        break;
                    }
                }
            }
            if plan.used > plan.effective {
                reason = format!(
                    "context {} exceeds the {} window",
                    plan.used, plan.effective
                );
                status = Status::TokenBudget;
                break;
            }

            turns += 1;
            let (prompt, redacted) = redact(&plan.prompt);
            redactions += redacted as u32;
            trace.event(serde_json::json!({
                "type": "context", "agent": name, "turn": turns,
                "tokens": plan.used, "fingerprint": plan.fingerprint,
                "redactions": redacted, "prompt": prompt, "ts": now_millis()
            }));
            let step = {
                let ctx = PolicyContext {
                    agent: name,
                    task,
                    turn: turns,
                    prompt: &prompt,
                    remaining_tokens: plan.effective.saturating_sub(plan.used),
                    history: &records,
                    tools: catalog(),
                };
                policy.next(&ctx)
            };

            match step {
                Step::Say(text) => {
                    total_tokens += token::count(&text);
                    log.push(Event::Assistant { text: text.clone() });
                    records.push(StepRecord {
                        turn: turns,
                        kind: "assistant".into(),
                        label: name.to_string(),
                        detail: cap(&text, 4000),
                        ok: true,
                        tokens: token::count(&text),
                        duration_ms: 0,
                    });
                }
                Step::Fail(error) => {
                    trace.event(serde_json::json!({
                        "type": "error", "agent": name, "turn": turns,
                        "detail": error, "ts": now_millis()
                    }));
                    status = Status::Error;
                    reason = error;
                    break;
                }
                Step::Finish(text) => {
                    total_tokens += token::count(&text);
                    log.push(Event::Assistant { text: text.clone() });
                    records.push(StepRecord {
                        turn: turns,
                        kind: "finish".into(),
                        label: name.to_string(),
                        detail: cap(&text, 4000),
                        ok: true,
                        tokens: token::count(&text),
                        duration_ms: 0,
                    });
                    trace.event(serde_json::json!({
                        "type": "finish", "agent": name, "turn": turns, "detail": text, "ts": now_millis()
                    }));
                    final_text = Some(text);
                    status = Status::Completed;
                    reason = format!("finished in {turns} turns");
                    break;
                }
                Step::Call { name: tool, args } => {
                    let key = format!("{tool}:{args}");
                    if key == last_call {
                        repeats += 1;
                    } else {
                        last_call = key;
                        repeats = 1;
                    }
                    if repeats >= self.limits.stall_after.max(2) {
                        reason = format!(
                            "`{tool}` repeated {repeats} times with identical arguments"
                        );
                        status = Status::Stall;
                        break;
                    }
                    if calls >= self.limits.max_tool_calls {
                        reason = format!("tool-call ceiling {} reached", self.limits.max_tool_calls);
                        status = Status::MaxToolCalls;
                        break;
                    }
                    let input = serde_json::to_string(&args).unwrap_or_default();
                    if let Verdict::Deny { reason } | Verdict::Approve { reason } =
                        check_call(&tool, &args, &self.guards)
                    {
                        let text = format!("blocked: {reason}");
                        log.push(Event::ToolCall {
                            name: tool.clone(),
                            input: input.clone(),
                        });
                        log.push(Event::ToolResult {
                            name: tool.clone(),
                            text: text.clone(),
                        });
                        total_tokens += token::count(&input) + token::count(&text);
                        records.push(StepRecord {
                            turn: turns,
                            kind: "guard".into(),
                            label: tool.clone(),
                            detail: text.clone(),
                            ok: false,
                            tokens: token::count(&text),
                            duration_ms: 0,
                        });
                        trace.event(serde_json::json!({
                            "type": "guard", "agent": name, "turn": turns, "name": tool,
                            "args": args, "reason": text, "ts": now_millis()
                        }));
                        blocked += 1;
                        continue;
                    }
                    calls += 1;

                    log.push(Event::ToolCall {
                        name: tool.clone(),
                        input: input.clone(),
                    });
                    total_tokens += token::count(&input);

                    let call = ParsedCall {
                        id: Some(format!("call_{calls}")),
                        name: tool.clone(),
                        args,
                        format: Format::Inline,
                    };
                    let target = call.args.get("path").and_then(Value::as_str).map(|p| {
                        self.router.root().join(p)
                    });
                    let before = matches!(tool.as_str(), "write_file" | "edit_file")
                        .then(|| target.as_ref().and_then(|p| std::fs::read_to_string(p).ok()))
                        .flatten()
                        .unwrap_or_default();
                    let outcome = self.router.dispatch(&call);
                    let output = if outcome.ok {
                        outcome.output.clone()
                    } else {
                        outcome
                            .error
                            .as_ref()
                            .map(|error| error.message())
                            .unwrap_or_default()
                    };
                    let diff = if outcome.ok {
                        target
                            .as_ref()
                            .and_then(|p| std::fs::read_to_string(p).ok())
                            .map(|after| line_diff(&before, &after))
                            .filter(|d| !d.is_empty())
                    } else {
                        None
                    };
                    log.push(Event::ToolResult {
                        name: tool.clone(),
                        text: output.clone(),
                    });
                    total_tokens += token::count(&output);
                    let detail = match &diff {
                        Some(diff) => format!("{output}\n--- diff ---\n{diff}"),
                        None => output.clone(),
                    };
                    trace.event(serde_json::json!({
                        "type": "tool", "agent": name, "turn": turns, "name": tool,
                        "args": call.args, "ok": outcome.ok, "durationMs": outcome.duration_us / 1000,
                        "output": output, "diff": diff, "ts": now_millis()
                    }));
                    records.push(StepRecord {
                        turn: turns,
                        kind: "tool".into(),
                        label: tool.clone(),
                        detail: cap(&detail, 4000),
                        ok: outcome.ok,
                        tokens: token::count(&output),
                        duration_ms: outcome.duration_us / 1000,
                    });

                    if matches!(tool.as_str(), "write_file" | "edit_file")
                        && !self.verifiers.is_empty()
                    {
                        for command in &self.verifiers {
                            let exec = self.router.sandbox().run(command);
                            let mut text = String::new();
                            if let Some(error) = &exec.error {
                                text.push_str(error);
                                text.push('\n');
                            }
                            text.push_str(&format!(
                                "exit={}\n{}{}",
                                exec.exit
                                    .map(|code| code.to_string())
                                    .unwrap_or_else(|| "signal".into()),
                                exec.stdout.trim_end(),
                                exec.stderr.trim_end()
                            ));
                            let ok = exec.error.is_none()
                                && !exec.timed_out
                                && exec.exit == Some(0);
                            log.push(Event::ToolResult {
                                name: format!("verify:{command}"),
                                text: text.clone(),
                            });
                            total_tokens += token::count(&text);
                            records.push(StepRecord {
                                turn: turns,
                                kind: "verify".into(),
                                label: command.clone(),
                                detail: cap(&text, 4000),
                                ok,
                                tokens: token::count(&text),
                                duration_ms: exec.duration_ms,
                            });
                            trace.event(serde_json::json!({
                                "type": "verify", "agent": name, "turn": turns,
                                "command": command, "ok": ok, "exit": exec.exit,
                                "durationMs": exec.duration_ms, "output": text, "ts": now_millis()
                            }));
                            verifications.push(Verification {
                                command: command.clone(),
                                ok,
                                exit: exec.exit,
                                duration_ms: exec.duration_ms,
                                output: cap(&text, 2000),
                            });
                        }
                    }
                }
                Step::Delegate {
                    agent: target,
                    task: sub_task,
                } => {
                    if depth + 1 > self.limits.max_depth {
                        records.push(StepRecord {
                            turn: turns,
                            kind: "delegate".into(),
                            label: target.clone(),
                            detail: format!("refused: max delegation depth {}", self.limits.max_depth),
                            ok: false,
                            tokens: 0,
                            duration_ms: 0,
                        });
                        continue;
                    }
                    if !self.agents.contains_key(&target) {
                        records.push(StepRecord {
                            turn: turns,
                            kind: "delegate".into(),
                            label: target.clone(),
                            detail: "refused: unknown agent".into(),
                            ok: false,
                            tokens: 0,
                            duration_ms: 0,
                        });
                        continue;
                    }

                    let child = self.run_agent(&target, &sub_task, depth + 1, Vec::new());
                    let summary = child
                        .final_text
                        .clone()
                        .unwrap_or_else(|| child.reason.clone());
                    children.push(SubRun {
                        agent: target.clone(),
                        task: sub_task.clone(),
                        status: child.status.clone(),
                        turns: child.turns,
                        tool_calls: child.tool_calls,
                        tokens: child.tokens,
                        summary: summary.clone(),
                        duration_ms: child.duration_ms,
                        steps: child.steps.clone(),
                        children: child.children.clone(),
                    });
                    trace.event(serde_json::json!({
                        "type": "delegate", "agent": name, "turn": turns, "target": target,
                        "task": sub_task, "status": child.status, "turns": child.turns,
                        "summary": summary, "ts": now_millis()
                    }));
                    log.push(Event::ToolResult {
                        name: format!("delegate:{target}"),
                        text: summary.clone(),
                    });
                    total_tokens += token::count(&summary);
                    records.push(StepRecord {
                        turn: turns,
                        kind: "delegate".into(),
                        label: target.clone(),
                        detail: cap(&summary, 4000),
                        ok: child.status == Status::Completed,
                        tokens: child.tokens,
                        duration_ms: child.duration_ms,
                    });
                }
            }
        }

        self.agents.insert(name.to_string(), policy);
        let final_plan = compile(&log.events, &context);
        trace.event(serde_json::json!({
            "type": "run", "agent": name, "status": status, "reason": reason,
            "turns": turns, "toolCalls": calls, "blocked": blocked,
            "tokens": final_plan.used, "totalTokens": total_tokens,
            "ts": now_millis()
        }));
        let trace_id = trace.id.clone();
        RunReport {
            agent: name.to_string(),
            task: task.to_string(),
            status,
            reason,
            turns,
            tool_calls: calls,
            tokens: final_plan.used,
            total_tokens,
            duration_ms: started.elapsed().as_millis() as u64,
            final_text,
            steps: records,
            children,
            blocked,
            redactions,
            verifications,
            trace_id: Some(trace_id),
            transcript: log.events.clone(),
        }
    }
}

/// One JSONL file per run under `.sim_harn/traces`, written as the run happens
/// so a crash still leaves the prefix.
struct TraceWriter {
    file: Option<std::fs::File>,
    id: String,
}

impl TraceWriter {
    fn start(root: &std::path::Path, agent: &str) -> Self {
        let id = format!("{}-{}-{}", now_millis(), std::process::id(), agent);
        let dir = root.join(".sim_harn").join("traces");
        let file = std::fs::create_dir_all(&dir)
            .ok()
            .and_then(|_| std::fs::File::create(dir.join(format!("{id}.jsonl"))).ok());
        Self { file, id }
    }

    fn event(&mut self, value: serde_json::Value) {
        use std::io::Write;
        if let Some(file) = &mut self.file {
            let _ = writeln!(file, "{value}");
        }
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Line diff (LCS) capped for large files. Only changed lines are emitted.
pub fn line_diff(before: &str, after: &str) -> String {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    if (a.len() + b.len()) > 4000 {
        return format!("{} lines -> {} lines", a.len(), b.len());
    }
    let mut table = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0usize, 0usize);
    let mut out = String::new();
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            out.push('-');
            out.push_str(a[i]);
            out.push('\n');
            i += 1;
        } else {
            out.push('+');
            out.push_str(b[j]);
            out.push('\n');
            j += 1;
        }
    }
    while i < a.len() {
        out.push('-');
        out.push_str(a[i]);
        out.push('\n');
        i += 1;
    }
    while j < b.len() {
        out.push('+');
        out.push_str(b[j]);
        out.push('\n');
        j += 1;
    }
    out
}

struct Log {
    events: Vec<LoggedEvent>,
    next: Seq,
}

impl Log {
    fn from_events(events: Vec<LoggedEvent>) -> Self {
        let next = events
            .iter()
            .map(|event| event.seq)
            .max()
            .map(|seq| seq + 1)
            .unwrap_or(1);
        Self { events, next }
    }

    fn push(&mut self, event: Event) {
        let seq = self.next;
        self.next += 1;
        self.events.push(LoggedEvent {
            seq,
            at: 0,
            event,
        });
    }
}

fn context_config(agent: &str, task: &str, window: u32) -> ContextConfig {
    let mut config = ContextConfig::default();
    config.model = "policy".into();
    config.budget_tokens = window;
    config.reserve_tokens = 256;
    config.system_prompt = format!(
        "You are the `{agent}` agent in a harness. Use the available tools, verify before claiming, and finish with a short report."
    );
    config.task = task.to_string();
    config
}

fn error_report(agent: &str, task: &str, reason: String) -> RunReport {
    RunReport {
        agent: agent.to_string(),
        task: task.to_string(),
        status: Status::Error,
        reason,
        turns: 0,
        tool_calls: 0,
        tokens: 0,
        total_tokens: 0,
        duration_ms: 0,
        final_text: None,
        steps: Vec::new(),
        children: Vec::new(),
        blocked: 0,
        redactions: 0,
        verifications: Vec::new(),
        trace_id: None,
        transcript: Vec::new(),
    }
}

fn cap(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}
