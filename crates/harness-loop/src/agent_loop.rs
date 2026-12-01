//! The loop: observe -> decide -> act -> feed back. Every step writes exactly
//! one schema-validated trace record; budget and stall are terminal, a guard
//! denial is a recorded error result that the model may recover from.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use harness_context::{compile_at, next_compaction, token_estimate::count, PlanHead};
use harness_core::{Clock, Config, Event, LoggedEvent, Seq};
use harness_guard::{redact, redact_patterns, ApprovalLedger, Decision, GuardRules};
use harness_protocol::{Approval, HarnessMeta, ToolProvider};
use harness_sandbox::Sandbox;
use harness_schema::{
    Budget, BudgetLimit, GuardVerdictKind, PolicyRef, RunId, RunStatus, StepId, ToolDescriptor,
    TraceRecord,
};

use crate::guard_interception::{intercept, Interception};
use crate::policy::{Policy, PolicyAction, PolicyView};
use crate::run_report::RunReport;
use crate::stall_detector::StallDetector;
use crate::step_kind::StepKind;
use crate::step_record::StepRecord;
use crate::tool_dispatch;
use crate::trace_writer::TraceWriter;
use crate::turn_budget;
use crate::verification::{self, Verification};

/// Called with every step record as soon as it is appended.
pub type StepObserver = Arc<dyn Fn(&StepRecord) + Send + Sync>;

pub struct RunContext {
    pub run_id: RunId,
    pub domain: String,
    pub benchmark: String,
    pub policy_label: PolicyRef,
    pub config: Config,
    pub budget: Budget,
    pub workspace: std::path::PathBuf,
    pub tools: Vec<ToolDescriptor>,
    pub guard: GuardRules,
    pub verifiers: Vec<String>,
    pub clock: Arc<dyn Clock>,
    pub trace: TraceWriter,
    pub history: Vec<LoggedEvent>,
    pub approvals: Option<ApprovalLedger>,
    pub dispatcher: Box<dyn ToolProvider>,
    pub sandbox: Arc<Sandbox>,
    pub depth: u32,
    /// Caller-supplied regexes redacted from every compiled prompt in addition
    /// to the built-in credential shapes.
    pub redact_patterns: Vec<String>,
    /// Cooperative cancellation: set by the caller, observed at turn boundaries
    /// and immediately before each tool dispatch.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Invoked with every step record as soon as it is appended.
    pub on_step: Option<StepObserver>,
}

impl RunContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_id: RunId,
        workspace: std::path::PathBuf,
        dispatcher: Box<dyn ToolProvider>,
        sandbox: Arc<Sandbox>,
        clock: Arc<dyn Clock>,
        run_dir: &Path,
        policy_label: PolicyRef,
    ) -> std::io::Result<Self> {
        let tools = dispatcher.list_tools();
        let trace = TraceWriter::create(run_dir, &run_id)?;
        Ok(Self {
            run_id,
            domain: "coding_source".into(),
            benchmark: "local_coding_v1".into(),
            policy_label,
            config: Config::default(),
            budget: Budget::default(),
            workspace,
            tools,
            guard: GuardRules::default(),
            verifiers: Vec::new(),
            clock,
            trace,
            history: Vec::new(),
            approvals: None,
            dispatcher,
            sandbox,
            depth: 0,
            redact_patterns: Vec::new(),
            cancel: None,
            on_step: None,
        })
    }
}

#[allow(clippy::too_many_lines)]
pub fn run_loop(prompt: &str, ctx: &mut RunContext, policy: &mut dyn Policy) -> RunReport {
    let started = Instant::now();
    let mut events: Vec<LoggedEvent> = std::mem::take(&mut ctx.history);
    let mut next_seq: Seq = events
        .iter()
        .map(|event| event.seq)
        .max()
        .map(|seq| seq + 1)
        .unwrap_or(1);
    let mut step: u32 = 0;
    let mut turn: u32 = 0;
    let mut records: Vec<StepRecord> = Vec::new();
    let mut total_tokens: u32 = 0;
    let mut tokens_in_total: u32 = 0;
    let mut tokens_out_total: u32 = 0;
    let mut tool_calls: u32 = 0;
    let mut blocked: u32 = 0;
    let mut approvals_required: u32 = 0;
    let mut pending_approvals: Vec<crate::run_report::PendingApproval> = Vec::new();
    let mut redactions: u32 = 0;
    let mut verifications: Vec<Verification> = Vec::new();
    let mut stall = StallDetector::default();
    let mut final_text: Option<String> = None;
    let mut stop: Option<(RunStatus, String)> = None;
    let mut last_used: u32 = 0;

    push_event(
        &mut events,
        &mut next_seq,
        Event::User {
            text: prompt.into(),
        },
    );

    let started_record = TraceRecord::RunStarted {
        v: 1,
        ts: ctx.clock.now_ms(),
        run_id: ctx.run_id.clone(),
        turn: 0,
        step,
        task: prompt.to_string(),
        domain: ctx.domain.clone(),
        benchmark: ctx.benchmark.clone(),
        policy: ctx.policy_label.clone(),
        budget: ctx.budget.clone(),
    };
    if let Err(error) = write_trace(ctx, started_record, &mut step) {
        return report_without_trace(
            ctx,
            prompt,
            started,
            RunStatus::Error,
            format!("trace: {error}"),
        );
    }

    loop {
        if cancel_requested(ctx) {
            stop = Some((RunStatus::Cancelled, "cancelled by the caller".into()));
            break;
        }

        if let Some((limit, reason)) = turn_budget::exhausted(
            &ctx.budget,
            turn,
            tool_calls,
            total_tokens,
            started.elapsed(),
        ) {
            emit_budget_exhausted(ctx, &mut step, turn, &limit, &reason);
            stop = Some((status_for_limit(limit), reason));
            break;
        }

        turn += 1;
        let head = PlanHead {
            run_id: ctx.run_id.clone(),
            turn,
        };
        let mut plan = compile_at(&events, &ctx.config, &head);
        for _ in 0..8 {
            if plan.used_tokens <= plan.effective_tokens {
                break;
            }
            let Some(event) = next_compaction(&events, &ctx.config) else {
                break;
            };
            push_event(&mut events, &mut next_seq, event);
            plan = compile_at(&events, &ctx.config, &head);
        }
        last_used = plan.used_tokens;

        if let Some((limit, reason)) =
            turn_budget::context_exhausted(plan.used_tokens, plan.effective_tokens)
        {
            emit_budget_exhausted(ctx, &mut step, turn, &limit, &reason);
            stop = Some((status_for_limit(limit), reason));
            break;
        }

        let (redacted, redacted_count) = redact(&plan.prompt);
        redactions += redacted_count as u32;
        let (redacted, custom_count) = redact_patterns(&redacted, &ctx.redact_patterns);
        redactions += custom_count as u32;

        let record = TraceRecord::ContextCompiled {
            v: 1,
            ts: ctx.clock.now_ms(),
            run_id: ctx.run_id.clone(),
            turn,
            step,
            prompt_digest: plan.prompt_digest.clone(),
            used_tokens: plan.used_tokens,
            effective_tokens: plan.effective_tokens,
        };
        if let Err(error) = write_trace(ctx, record, &mut step) {
            stop = Some((RunStatus::Error, format!("trace: {error}")));
            break;
        }

        let record = TraceRecord::ModelRequest {
            v: 1,
            ts: ctx.clock.now_ms(),
            run_id: ctx.run_id.clone(),
            turn,
            step,
            provider: ctx.policy_label.provider.clone(),
            model: ctx.policy_label.model.clone(),
            prompt_digest: plan.prompt_digest.clone(),
        };
        if let Err(error) = write_trace(ctx, record, &mut step) {
            stop = Some((RunStatus::Error, format!("trace: {error}")));
            break;
        }

        let view = PolicyView {
            prompt: &redacted,
            turn,
            remaining_tokens: plan.effective_tokens.saturating_sub(plan.used_tokens),
            history: &records,
            tools: &ctx.tools,
        };
        let action = policy.next(&view);
        let usage = policy.last_usage();

        match action {
            PolicyAction::Reply { text } => {
                let estimated = count(&text);
                let (tokens_in, tokens) = match usage {
                    Some((tokens_in, tokens_out)) => (tokens_in, tokens_out),
                    None => (plan.used_tokens, estimated),
                };
                total_tokens = total_tokens.saturating_add(tokens);
                tokens_in_total = tokens_in_total.saturating_add(tokens_in);
                tokens_out_total = tokens_out_total.saturating_add(tokens);
                push_event(
                    &mut events,
                    &mut next_seq,
                    Event::Assistant { text: text.clone() },
                );
                let reply_step = step;
                let record = TraceRecord::ModelReply {
                    v: 1,
                    ts: ctx.clock.now_ms(),
                    run_id: ctx.run_id.clone(),
                    turn,
                    step: reply_step,
                    text: text.clone(),
                    tokens_in,
                    tokens_out: tokens,
                    tool_calls: Vec::new(),
                };
                if let Err(error) = write_trace(ctx, record, &mut step) {
                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                    break;
                }
                push_step(
                    ctx,
                    &mut records,
                    StepRecord {
                        turn,
                        step: reply_step,
                        kind: StepKind::Assistant.as_str().into(),
                        label: "assistant".into(),
                        detail: cap(&text, 4000),
                        ok: true,
                        tokens,
                        duration_ms: 0,
                    },
                );
            }
            PolicyAction::Call { tool, arguments } => {
                let call_step = step;
                if let Some(repeats) = stall.observe(&tool, &arguments, ctx.budget.stall_after) {
                    let reason =
                        format!("`{tool}` repeated {repeats} times with identical arguments");
                    let record = TraceRecord::LoopStalled {
                        v: 1,
                        ts: ctx.clock.now_ms(),
                        run_id: ctx.run_id.clone(),
                        turn,
                        step: call_step,
                        reason: reason.clone(),
                        repeats,
                    };
                    let _ = write_trace(ctx, record, &mut step);
                    stop = Some((RunStatus::Stall, reason));
                    break;
                }
                if tool_calls >= ctx.budget.max_tool_calls {
                    let limit = BudgetLimit::ToolCalls;
                    let reason = format!("tool-call ceiling {} reached", ctx.budget.max_tool_calls);
                    emit_budget_exhausted(ctx, &mut step, turn, &limit, &reason);
                    stop = Some((status_for_limit(limit), reason));
                    break;
                }

                let record = TraceRecord::ToolCall {
                    v: 1,
                    ts: ctx.clock.now_ms(),
                    run_id: ctx.run_id.clone(),
                    turn,
                    step: call_step,
                    name: tool.clone(),
                    arguments: arguments.clone(),
                };
                if let Err(error) = write_trace(ctx, record, &mut step) {
                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                    break;
                }

                let step_id = StepId::parse(&format!("{}:t{}:s{}", ctx.run_id, turn, call_step))
                    .expect("step id is well formed");
                let input = serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".into());
                push_event(
                    &mut events,
                    &mut next_seq,
                    Event::ToolCall {
                        name: tool.clone(),
                        input: input.clone(),
                    },
                );
                total_tokens = total_tokens.saturating_add(count(&input));

                let descriptor = ctx
                    .tools
                    .iter()
                    .find(|descriptor| descriptor.name == tool)
                    .cloned();
                let mut dispatched = false;
                let mut kind = StepKind::Tool;
                let (text, is_error, exit_code, sandboxed, duration_ms) = match descriptor {
                    None => (format!("unknown tool `{tool}`"), true, None, false, 0),
                    Some(descriptor) => {
                        let interception = intercept(
                            &descriptor,
                            &arguments,
                            &ctx.guard,
                            ctx.approvals.as_ref(),
                            &step_id,
                        );
                        match interception {
                            Interception::Denied { detail } => {
                                blocked += 1;
                                kind = StepKind::Guard;
                                let record = TraceRecord::GuardVerdict {
                                    v: 1,
                                    ts: ctx.clock.now_ms(),
                                    run_id: ctx.run_id.clone(),
                                    turn,
                                    step,
                                    name: tool.clone(),
                                    verdict: GuardVerdictKind::Deny,
                                    rule: Some(detail.clone()),
                                };
                                if let Err(error) = write_trace(ctx, record, &mut step) {
                                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                                    break;
                                }
                                (detail, true, None, false, 0)
                            }
                            Interception::ApprovalRequired { detail } => {
                                approvals_required += 1;
                                pending_approvals.push(crate::run_report::PendingApproval {
                                    tool: tool.clone(),
                                    arguments: arguments.clone(),
                                    reason: detail.clone(),
                                });
                                kind = StepKind::Guard;
                                let record = TraceRecord::GuardVerdict {
                                    v: 1,
                                    ts: ctx.clock.now_ms(),
                                    run_id: ctx.run_id.clone(),
                                    turn,
                                    step,
                                    name: tool.clone(),
                                    verdict: GuardVerdictKind::RequireApproval,
                                    rule: Some(detail.clone()),
                                };
                                if let Err(error) = write_trace(ctx, record, &mut step) {
                                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                                    break;
                                }
                                (detail, true, None, false, 0)
                            }
                            Interception::Allow => {
                                let record = TraceRecord::GuardVerdict {
                                    v: 1,
                                    ts: ctx.clock.now_ms(),
                                    run_id: ctx.run_id.clone(),
                                    turn,
                                    step,
                                    name: tool.clone(),
                                    verdict: GuardVerdictKind::Allow,
                                    rule: None,
                                };
                                if let Err(error) = write_trace(ctx, record, &mut step) {
                                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                                    break;
                                }
                                let approval = match ctx
                                    .approvals
                                    .as_ref()
                                    .and_then(|ledger| ledger.lookup(&step_id))
                                {
                                    Some(Decision::Granted) => Approval::Granted,
                                    Some(Decision::Denied) => Approval::Denied,
                                    None => Approval::None,
                                };
                                let meta = HarnessMeta {
                                    run_id: ctx.run_id.clone(),
                                    turn,
                                    step_id: step_id.clone(),
                                    deadline_ms: ctx.clock.now_ms().max(0) as u64
                                        + descriptor.timeout_ms as u64,
                                    approval,
                                };
                                if cancel_requested(ctx) {
                                    stop = Some((
                                        RunStatus::Cancelled,
                                        "cancelled by the caller".into(),
                                    ));
                                    break;
                                }
                                let result = tool_dispatch::dispatch(
                                    ctx.dispatcher.as_mut(),
                                    &tool,
                                    &arguments,
                                    Some(&meta),
                                );
                                dispatched = true;
                                tool_calls += 1;
                                (
                                    result.text,
                                    result.is_error,
                                    result.exit_code,
                                    result.sandboxed,
                                    result.duration_ms,
                                )
                            }
                        }
                    }
                };

                // `break` inside the match sets `stop`; do not record a result
                // for a run that is already terminal.
                if stop.is_some() {
                    break;
                }

                push_event(
                    &mut events,
                    &mut next_seq,
                    Event::ToolResult {
                        name: tool.clone(),
                        text: text.clone(),
                    },
                );
                let tokens = count(&text);
                total_tokens = total_tokens.saturating_add(tokens);
                push_step(
                    ctx,
                    &mut records,
                    StepRecord {
                        turn,
                        step: call_step,
                        kind: kind.as_str().into(),
                        label: tool.clone(),
                        detail: cap(&text, 4000),
                        ok: !is_error,
                        tokens,
                        duration_ms,
                    },
                );

                let record = TraceRecord::ToolResult {
                    v: 1,
                    ts: ctx.clock.now_ms(),
                    run_id: ctx.run_id.clone(),
                    turn,
                    step,
                    name: tool.clone(),
                    is_error,
                    output: cap(&text, 8000),
                    duration_ms,
                    exit_code,
                    sandboxed,
                };
                if let Err(error) = write_trace(ctx, record, &mut step) {
                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                    break;
                }

                if dispatched
                    && !is_error
                    && verification::needs_verification(&tool)
                    && !ctx.verifiers.is_empty()
                {
                    for command in ctx.verifiers.clone() {
                        let verification = verification::run_command(&ctx.sandbox, &command);
                        push_event(
                            &mut events,
                            &mut next_seq,
                            Event::ToolResult {
                                name: format!("verify:{command}"),
                                text: verification.output.clone(),
                            },
                        );
                        let tokens = count(&verification.output);
                        total_tokens = total_tokens.saturating_add(tokens);
                        let verify_step = step;
                        push_step(
                            ctx,
                            &mut records,
                            StepRecord {
                                turn,
                                step: verify_step,
                                kind: StepKind::Verify.as_str().into(),
                                label: command.clone(),
                                detail: cap(&verification.output, 4000),
                                ok: verification.ok,
                                tokens,
                                duration_ms: verification.duration_ms,
                            },
                        );
                        let record = TraceRecord::VerifyResult {
                            v: 1,
                            ts: ctx.clock.now_ms(),
                            run_id: ctx.run_id.clone(),
                            turn,
                            step: verify_step,
                            command: command.clone(),
                            ok: verification.ok,
                            exit_code: verification.exit,
                            duration_ms: verification.duration_ms,
                            output: cap(&verification.output, 4000),
                        };
                        if let Err(error) = write_trace(ctx, record, &mut step) {
                            stop = Some((RunStatus::Error, format!("trace: {error}")));
                            break;
                        }
                        verifications.push(verification);
                    }
                    if stop.is_some() {
                        break;
                    }
                }
            }
            PolicyAction::Stop { reason } => {
                let failed = reason.starts_with("provider error:");
                let estimated = count(&reason);
                let (tokens_in, tokens) = match usage {
                    Some((tokens_in, tokens_out)) => (tokens_in, tokens_out),
                    None => (plan.used_tokens, estimated),
                };
                total_tokens = total_tokens.saturating_add(tokens);
                tokens_in_total = tokens_in_total.saturating_add(tokens_in);
                tokens_out_total = tokens_out_total.saturating_add(tokens);
                push_event(
                    &mut events,
                    &mut next_seq,
                    Event::Assistant {
                        text: reason.clone(),
                    },
                );
                let finish_step = step;
                let record = TraceRecord::ModelReply {
                    v: 1,
                    ts: ctx.clock.now_ms(),
                    run_id: ctx.run_id.clone(),
                    turn,
                    step: finish_step,
                    text: reason.clone(),
                    tokens_in,
                    tokens_out: tokens,
                    tool_calls: Vec::new(),
                };
                if let Err(error) = write_trace(ctx, record, &mut step) {
                    stop = Some((RunStatus::Error, format!("trace: {error}")));
                    break;
                }
                push_step(
                    ctx,
                    &mut records,
                    StepRecord {
                        turn,
                        step: finish_step,
                        kind: StepKind::Finish.as_str().into(),
                        label: "finish".into(),
                        detail: cap(&reason, 4000),
                        ok: !failed,
                        tokens,
                        duration_ms: 0,
                    },
                );
                if !failed {
                    final_text = Some(reason.clone());
                }
                stop = Some((
                    if failed {
                        RunStatus::Error
                    } else {
                        RunStatus::Completed
                    },
                    reason,
                ));
                break;
            }
        }
    }

    let (status, reason) = stop.unwrap_or_else(|| {
        (
            RunStatus::Error,
            "loop ended without a terminal action".into(),
        )
    });

    let head = PlanHead {
        run_id: ctx.run_id.clone(),
        turn: turn.max(1),
    };
    let final_plan = compile_at(&events, &ctx.config, &head);
    let duration_ms = started.elapsed().as_millis() as u64;

    let record = TraceRecord::RunFinished {
        v: 1,
        ts: ctx.clock.now_ms(),
        run_id: ctx.run_id.clone(),
        turn,
        step,
        status,
        reason: reason.clone(),
        turns: turn,
        tool_calls,
        tokens: final_plan.used_tokens,
        duration_ms,
    };
    let trace_error = write_trace(ctx, record, &mut step).err();

    let (status, reason) = match trace_error {
        Some(error) => (RunStatus::Error, format!("trace: {error}")),
        None => (status, reason),
    };

    let mut report = RunReport {
        run_id: ctx.run_id.clone(),
        status,
        reason,
        turns: turn,
        tool_calls,
        tokens: final_plan.used_tokens.max(last_used),
        total_tokens,
        tokens_in: tokens_in_total,
        tokens_out: tokens_out_total,
        duration_ms,
        final_text,
        steps: records,
        children: Vec::new(),
        blocked,
        approvals_required,
        pending_approvals,
        redactions,
        verifications,
        trace_path: ctx.trace.path().to_path_buf(),
        transcript: events,
    };
    report.redact_secrets(&ctx.redact_patterns);
    report
}

fn write_trace(ctx: &mut RunContext, record: TraceRecord, step: &mut u32) -> Result<(), String> {
    ctx.trace
        .write(&record)
        .map_err(|error| error.to_string())?;
    *step += 1;
    Ok(())
}

fn emit_budget_exhausted(
    ctx: &mut RunContext,
    step: &mut u32,
    turn: u32,
    limit: &BudgetLimit,
    reason: &str,
) {
    let record = TraceRecord::BudgetExhausted {
        v: 1,
        ts: ctx.clock.now_ms(),
        run_id: ctx.run_id.clone(),
        turn,
        step: *step,
        reason: reason.to_string(),
        limit: *limit,
    };
    let _ = write_trace(ctx, record, step);
}

fn status_for_limit(limit: BudgetLimit) -> RunStatus {
    match limit {
        BudgetLimit::Turns => RunStatus::MaxTurns,
        BudgetLimit::ToolCalls => RunStatus::MaxToolCalls,
        BudgetLimit::TotalTokens | BudgetLimit::ContextTokens => RunStatus::TokenBudget,
        BudgetLimit::Seconds => RunStatus::Timeout,
        BudgetLimit::Depth => RunStatus::Error,
    }
}

fn push_event(events: &mut Vec<LoggedEvent>, seq: &mut Seq, event: Event) {
    events.push(LoggedEvent {
        seq: *seq,
        at: 0,
        event,
    });
    *seq += 1;
}

fn cancel_requested(ctx: &RunContext) -> bool {
    ctx.cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
}

fn push_step(ctx: &RunContext, records: &mut Vec<StepRecord>, record: StepRecord) {
    records.push(record);
    if let Some(callback) = ctx.on_step.clone() {
        if let Some(record) = records.last() {
            callback(record);
        }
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

fn report_without_trace(
    ctx: &RunContext,
    _prompt: &str,
    started: Instant,
    status: RunStatus,
    reason: String,
) -> RunReport {
    RunReport {
        run_id: ctx.run_id.clone(),
        status,
        reason,
        turns: 0,
        tool_calls: 0,
        tokens: 0,
        total_tokens: 0,
        tokens_in: 0,
        tokens_out: 0,
        duration_ms: started.elapsed().as_millis() as u64,
        final_text: None,
        steps: Vec::new(),
        children: Vec::new(),
        blocked: 0,
        approvals_required: 0,
        pending_approvals: Vec::new(),
        redactions: 0,
        verifications: Vec::new(),
        trace_path: ctx.trace.path().to_path_buf(),
        transcript: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use harness_core::{Config, FixedClock};
    use harness_schema::{Budget, PolicyRef, RunId, RunStatus};
    use harness_tools::BuiltinProvider;
    use serde_json::json;

    use super::{run_loop, RunContext};
    use crate::policy::{Policy, PolicyAction, PolicyView};
    use crate::step_record::StepRecord;

    fn workspace(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harness-loop-ctx-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn context(workspace: &Path) -> RunContext {
        let dispatcher = BuiltinProvider::new(workspace).unwrap();
        let sandbox = dispatcher.sandbox_arc();
        let run_id = RunId::parse("run-1700000000000-a1b2c3").unwrap();
        let run_dir = workspace
            .join(".sim_harn")
            .join("runs")
            .join(run_id.to_string());
        let mut ctx = RunContext::new(
            run_id,
            workspace.to_path_buf(),
            Box::new(dispatcher),
            sandbox,
            Arc::new(FixedClock::new(1000)),
            &run_dir,
            PolicyRef {
                provider: "scripted".into(),
                model: "scripted".into(),
            },
        )
        .unwrap();
        ctx.config = Config {
            system_prompt: "You are a coding agent.".into(),
            budget_tokens: 4000,
            reserve_tokens: 256,
            ..Config::default()
        };
        ctx.budget = Budget::default();
        ctx
    }

    fn trace_records(ctx: &RunContext) -> Vec<serde_json::Value> {
        std::fs::read_to_string(ctx.trace.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    struct UsagePolicy {
        actions: VecDeque<PolicyAction>,
        usage: Option<(u32, u32)>,
    }

    impl Policy for UsagePolicy {
        fn next(&mut self, _view: &PolicyView<'_>) -> PolicyAction {
            self.actions.pop_front().unwrap_or(PolicyAction::Stop {
                reason: "done".into(),
            })
        }

        fn last_usage(&self) -> Option<(u32, u32)> {
            self.usage
        }
    }

    #[test]
    fn a_cancelled_flag_stops_with_cancelled_status() {
        let dir = workspace("cancel");
        let mut ctx = context(&dir);
        ctx.cancel = Some(Arc::new(AtomicBool::new(true)));
        let mut policy = UsagePolicy {
            actions: VecDeque::new(),
            usage: None,
        };

        let report = run_loop("do work", &mut ctx, &mut policy);

        assert_eq!(report.status, RunStatus::Cancelled);
        assert_eq!(report.reason, "cancelled by the caller");
        assert!(report.steps.is_empty());
        assert!(!trace_records(&ctx)
            .iter()
            .any(|record| record["type"] == "budget_exhausted"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn on_step_sees_every_appended_record() {
        let dir = workspace("onstep");
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let mut ctx = context(&dir);
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        ctx.on_step = Some(Arc::new(move |record: &StepRecord| {
            sink.lock().unwrap().push(record.kind.clone());
        }));
        let mut policy = UsagePolicy {
            actions: VecDeque::from(vec![
                PolicyAction::Call {
                    tool: "list_dir".into(),
                    arguments: json!({"path": "."}),
                },
                PolicyAction::Reply {
                    text: "listed".into(),
                },
            ]),
            usage: None,
        };

        let report = run_loop("list the directory", &mut ctx, &mut policy);

        assert_eq!(report.status, RunStatus::Completed, "{}", report.reason);
        let seen = seen.lock().unwrap().clone();
        assert!(seen.iter().any(|kind| kind == "tool"), "{seen:?}");
        assert!(seen.iter().any(|kind| kind == "assistant"), "{seen:?}");
        assert_eq!(seen.len(), report.steps.len());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn provider_usage_replaces_the_character_estimate_in_traces() {
        let dir = workspace("usage");
        let mut ctx = context(&dir);
        let mut policy = UsagePolicy {
            actions: VecDeque::from(vec![
                PolicyAction::Reply {
                    text: "hello from the model".into(),
                },
                PolicyAction::Stop {
                    reason: "finished".into(),
                },
            ]),
            usage: Some((321, 54)),
        };

        let report = run_loop("say hello", &mut ctx, &mut policy);

        assert_eq!(report.status, RunStatus::Completed);
        assert_eq!(report.total_tokens, 108, "54 out for each of two replies");
        let replies: Vec<_> = trace_records(&ctx)
            .into_iter()
            .filter(|record| record["type"] == "model_reply")
            .collect();
        assert!(!replies.is_empty());
        for reply in replies {
            assert_eq!(reply["tokensIn"], 321, "{reply}");
            assert_eq!(reply["tokensOut"], 54, "{reply}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn custom_redaction_patterns_apply_to_the_prompt_and_are_counted() {
        let dir = workspace("redact");
        let mut ctx = context(&dir);
        ctx.redact_patterns = vec!["MYTOKEN[0-9]+".into()];
        let mut policy = UsagePolicy {
            actions: VecDeque::from(vec![PolicyAction::Stop {
                reason: "done".into(),
            }]),
            usage: None,
        };

        let report = run_loop("use MYTOKEN42 in the shell", &mut ctx, &mut policy);

        assert_eq!(report.status, RunStatus::Completed);
        assert_eq!(report.redactions, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
