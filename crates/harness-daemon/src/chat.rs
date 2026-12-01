//! Synchronous chat turns: build a run from the session transcript, drive the
//! model loop, persist the transcript. The HTTP layer wraps this in
//! `spawn_blocking`; the CLI REPL calls it directly.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use harness_artifact::{bundle_layout, digest_bundle, load as load_bundle, load_profile};
use harness_core::{Config, Event, LoggedEvent, SystemClock};
use harness_guard::{redact, redact_patterns, ApprovalLedger};
use harness_loop::{
    run_loop, ModelPolicy, Policy, PolicyAction, RunContext, RunReport, ScriptedPolicy,
    StepObserver, StepRecord,
};
use harness_provider::provider_config::tool_tokens;
use harness_provider::{resolve, ProviderKind};
use harness_sandbox::{Config as SandboxConfig, Sandbox};
use harness_schema::{schema_document, validate, PolicyRef, Provenance, RunId, RunManifest, Split};
use harness_sim::{append_attempt, load_record, save_record, AttemptProposal};
use harness_tools::BuiltinProvider;
use serde::{Deserialize, Serialize};

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatError {
    NoProvider,
    BadRequest(String),
    Busy(String),
    Io(String),
    Internal(String),
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChatError::NoProvider => f.write_str(
                "no provider configured: save a key in the Provider tab, export OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY, or run `sim_harn login anthropic|openai`",
            ),
            ChatError::BadRequest(message) => f.write_str(message),
            ChatError::Busy(message) => write!(f, "busy: {message}"),
            ChatError::Io(message) => write!(f, "io: {message}"),
            ChatError::Internal(message) => write!(f, "internal: {message}"),
        }
    }
}

impl std::error::Error for ChatError {}

impl From<std::io::Error> for ChatError {
    fn from(error: std::io::Error) -> Self {
        ChatError::Io(error.to_string())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatOutcome {
    pub session_id: String,
    pub run_id: RunId,
    pub status: String,
    pub text: Option<String>,
    pub reason: String,
    pub steps: Vec<StepRecord>,
    pub turns: u32,
    pub tool_calls: u32,
    pub duration_ms: u64,
    /// Estimated tokens of the last assembled context.
    pub context_tokens: u32,
    /// The context window that turn was assembled against.
    pub context_window: u32,
    pub tokens_in: u32,
    pub tokens_out: u32,
    /// Approximate list-price cost for this turn; `0.0` for local/unknown models.
    pub estimated_cost_usd: f64,
    pub blocked: u32,
    pub approvals_required: u32,
    pub pending_approvals: Vec<harness_loop::run_report::PendingApproval>,
    pub trace_path: String,
    pub sim_path: String,
    /// Snapshot taken before the run, the baseline `undo` restores.
    pub snapshot: Option<String>,
    /// Files whose content the run changed relative to that baseline.
    pub files_changed: Vec<String>,
}

/// Per-turn knobs the HTTP layer and CLI pass through. `model=false` is for
/// tests and demos; the CLI chat and UI always request a model turn.
#[derive(Default)]
pub struct ChatOptions {
    pub model: bool,
    /// Extra grants for this turn only, merged with the session's grants.
    pub approved: Vec<String>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub on_step: Option<StepObserver>,
}

impl std::fmt::Debug for ChatOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatOptions")
            .field("model", &self.model)
            .field("approved", &self.approved)
            .field("cancel", &self.cancel)
            .field("on_step", &self.on_step.is_some())
            .finish()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatSession {
    id: String,
    updated_at: i64,
    events: Vec<LoggedEvent>,
    /// Operator grants (tool names or command prefixes) for this session.
    #[serde(default)]
    grants: Vec<String>,
    /// Snapshot taken before the most recent turn; `undo` restores it.
    #[serde(default)]
    snapshot: Option<String>,
}

impl ChatSession {
    fn empty(id: &str) -> Self {
        Self {
            id: id.to_string(),
            updated_at: now_ms(),
            events: Vec::new(),
            grants: Vec::new(),
            snapshot: None,
        }
    }
}

/// `GET /api/sessions` row.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub updated_at: i64,
    pub grants: Vec<String>,
    pub has_snapshot: bool,
}

pub fn list_harnesses(root: &Path) -> Vec<String> {
    let dir = root.join("harness");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().join("harness.json").is_file() {
                out.push(entry.file_name().to_string_lossy().to_string());
            }
        }
    }
    out.sort();
    out
}

/// Compatibility wrapper for the native desktop app and the CLI.
pub fn chat_once(
    root: &Path,
    prompt: &str,
    session: Option<&str>,
    harness: Option<&str>,
    model: bool,
) -> Result<ChatOutcome, ChatError> {
    chat_once_with(
        root,
        prompt,
        session,
        harness,
        ChatOptions {
            model,
            ..ChatOptions::default()
        },
    )
}

/// One chat turn under explicit options: cancellation, step streaming, and
/// extra grants. The bundle's execution profile decides the prompts, the tool
/// set, the budget, and the redaction patterns.
pub fn chat_once_with(
    root: &Path,
    prompt: &str,
    session: Option<&str>,
    harness: Option<&str>,
    options: ChatOptions,
) -> Result<ChatOutcome, ChatError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(ChatError::BadRequest("prompt must not be empty".into()));
    }
    if prompt.chars().count() > 64 * 1024 {
        return Err(ChatError::BadRequest("prompt is too long".into()));
    }

    let requested = match session {
        Some(id) => validate_session_id(id)?,
        None => new_session_id(),
    };
    let _session_lock = crate::lock::session_lock(root, &requested).map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            ChatError::Busy(format!(
                "session `{requested}` is running in another client"
            ))
        } else {
            ChatError::Io(error.to_string())
        }
    })?;
    let (session_id, chat_session) = load_session(root, Some(&requested))?;
    let harness_dir = resolve_harness(root, harness)?;
    let bundle =
        load_bundle(&harness_dir).map_err(|error| ChatError::BadRequest(error.to_string()))?;
    let profile =
        load_profile(&harness_dir).map_err(|error| ChatError::BadRequest(error.to_string()))?;
    let digest =
        digest_bundle(&harness_dir).map_err(|error| ChatError::Internal(error.to_string()))?;

    let provider = if options.model {
        Some(resolve().ok_or(ChatError::NoProvider)?.config)
    } else {
        None
    };
    let label = provider
        .as_ref()
        .map(|config| policy_label(config.kind, &config.model))
        .unwrap_or_else(|| PolicyRef {
            provider: "scripted".into(),
            model: "scripted".into(),
        });
    let fitted = provider
        .as_ref()
        .map(|config| config.fit(profile.context_budget_tokens, tool_tokens(&profile.tools)));

    let run_id = new_run_id();
    let run_dir = root.join(".sim_harn").join("runs").join(run_id.as_str());
    std::fs::create_dir_all(&run_dir)?;

    let builtin = BuiltinProvider::with_descriptors_at(root, profile.tools.clone())
        .map_err(|error| ChatError::Io(error.to_string()))?;
    let sandbox = builtin.sandbox_arc();
    let mcp_servers = harness_tools::mcp::load_servers(root).map_err(ChatError::BadRequest)?;
    let mut mcp = Vec::with_capacity(mcp_servers.len());
    for server in &mcp_servers {
        mcp.push(
            harness_tools::mcp::McpProvider::connect(server).map_err(|error| {
                ChatError::BadRequest(format!("mcp `{}`: {error}", server.name))
            })?,
        );
    }
    let dispatcher = harness_tools::mcp::CompositeProvider {
        primary: builtin,
        mcp,
    };
    let snapshot_before = sandbox
        .snapshot(&format!("chat-{session_id}"))
        .ok()
        .map(|meta| meta.id);
    let mut ctx = RunContext::new(
        run_id.clone(),
        root.to_path_buf(),
        Box::new(dispatcher),
        sandbox.clone(),
        Arc::new(SystemClock) as Arc<dyn harness_core::Clock>,
        &run_dir,
        label.clone(),
    )
    .map_err(|error| ChatError::Io(error.to_string()))?;
    ctx.history = chat_session.events.clone();
    // The bundle sets the harness's context ceiling; a model session is also
    // held to the model's own window, with its reply ceiling kept free and the
    // tool schemas subtracted from the prompt budget.
    let defaults = Config::default();
    // `budget_tokens` includes the reply; the planner's effective prompt is
    // the window minus the reply and the tool-schema cost.
    let (budget_tokens, reserve_tokens, max_tool_tokens) = match fitted {
        Some(fitted) => (
            fitted.prompt.saturating_add(fitted.reply),
            fitted.reply,
            (fitted.prompt / 8).max(512),
        ),
        None => {
            let prompt = profile
                .context_budget_tokens
                .saturating_sub(profile.reserve_tokens);
            (
                profile.context_budget_tokens,
                profile.reserve_tokens,
                (prompt / 16).max(defaults.max_tool_tokens),
            )
        }
    };
    ctx.config = Config {
        system_prompt: profile.system_prompt.clone(),
        budget_tokens,
        reserve_tokens,
        max_tool_tokens,
        ..defaults
    };
    ctx.budget = profile.budget.clone();
    ctx.domain = bundle.domain.clone();
    ctx.benchmark = "local_coding_v1".into();
    ctx.verifiers = Vec::new();
    ctx.redact_patterns = profile.redaction_patterns.clone();
    ctx.trace
        .set_redaction_patterns(profile.redaction_patterns.clone());
    ctx.guard.approved = merged_grants(&chat_session.grants, &options.approved);
    ctx.guard.soft_guard = profile.soft_guard;
    ctx.cancel = options.cancel;
    ctx.on_step = options.on_step;
    // A bare greeting should be answered, not turned into a repository sweep.
    // Only suppress tools for an unmistakable one-liner; any code/work keyword
    // keeps the normal agent loop.
    if options.model && is_greeting(prompt) {
        ctx.tools.clear();
        ctx.config.system_prompt.push_str(
            "\n\nConversational turn: answer the greeting directly. Do not inspect \
             the repository, do not call tools, and do not invent work.",
        );
    }

    let manifest = RunManifest {
        v: 1,
        run_id: run_id.clone(),
        created_at: now_ms(),
        task: prompt.to_string(),
        domain: bundle.domain.clone(),
        benchmark: "local_coding_v1".into(),
        split: Split::None,
        policy: label.clone(),
        harness_digest: digest.clone(),
        budget: ctx.budget.clone(),
        workspace_root: root.display().to_string(),
        parent_run_id: None,
        sim_path: None,
    };
    write_manifest(&run_dir, &manifest)?;

    let mut policy: Box<dyn Policy> = match provider {
        Some(mut config) => {
            if let Some(fitted) = fitted {
                config.max_tokens = fitted.reply;
            }
            Box::new(ModelPolicy::new(config))
        }
        None => Box::new(
            ScriptedPolicy::new(vec![
                PolicyAction::Call {
                    tool: "list_dir".into(),
                    arguments: serde_json::json!({"path": ".", "depth": 1}),
                },
                PolicyAction::Stop {
                    reason: "scripted chat turn complete".into(),
                },
            ])
            .closing("scripted chat turn complete"),
        ),
    };
    // Chat is a conversation, not a benchmark task: the bundle's task template
    // ("stop only after the verifier passes") makes greetings and questions
    // turn into repository searches. The system prompt still carries the coding
    // policy, tools, guard, and verification expectations.
    let report = run_loop(prompt, &mut ctx, policy.as_mut());

    let snapshot_after = sandbox
        .snapshot(&format!("chat-{session_id}-after"))
        .ok()
        .map(|meta| meta.id);
    let files_changed = match (&snapshot_before, &snapshot_after) {
        (Some(from), Some(to)) => sandbox.changed_files(from, to).unwrap_or_default(),
        _ => Vec::new(),
    };
    // The after snapshot exists only to diff against the baseline. Keeping it
    // would leak one snapshot per turn, so drop it now that the diff is done.
    // ChatOutcome has no warnings/notes field (and this task must not change
    // its shape), so only successful snapshots are recorded; a failed
    // `snapshot()`/`changed_files` above is simply absent from the outcome.
    if let Some(after) = snapshot_after.as_deref() {
        let _ = sandbox.drop_snapshot(after);
    }
    let stored_snapshot = snapshot_before
        .clone()
        .or_else(|| chat_session.snapshot.clone());
    save_session(
        root,
        &session_id,
        &report,
        &chat_session.grants,
        stored_snapshot.as_deref(),
        &profile.redaction_patterns,
    )?;
    // The session's undo point has been replaced: retire the snapshot it
    // referred to before this turn, unless it is the one now stored (a failed
    // before-snapshot keeps the old baseline). Dropping after `save_session`
    // keeps the old baseline alive if persistence failed.
    if let Some(old) = chat_session.snapshot.as_deref() {
        if Some(old) != stored_snapshot.as_deref() {
            let _ = sandbox.drop_snapshot(old);
        }
    }
    let sim_path = record_session_turn(
        root,
        &session_id,
        &report,
        prompt,
        &bundle.domain,
        &digest,
        &label,
        &files_changed,
    )?;

    Ok(ChatOutcome {
        session_id,
        run_id: report.run_id.clone(),
        status: status_label(&report),
        text: report.final_text.clone(),
        reason: report.reason.clone(),
        steps: report.steps.clone(),
        turns: report.turns,
        tool_calls: report.tool_calls,
        context_tokens: report.tokens,
        context_window: budget_tokens,
        duration_ms: report.duration_ms,
        tokens_in: report.tokens_in,
        tokens_out: report.tokens_out,
        estimated_cost_usd: estimate_cost_usd(&label.model, report.tokens_in, report.tokens_out),
        blocked: report.blocked,
        approvals_required: report.approvals_required,
        pending_approvals: report.pending_approvals.clone(),
        trace_path: report.trace_path.display().to_string(),
        sim_path: sim_path.display().to_string(),
        snapshot: stored_snapshot,
        files_changed,
    })
}

fn is_greeting(prompt: &str) -> bool {
    let lower = prompt.trim().to_ascii_lowercase();
    if lower.chars().count() > 80 {
        return false;
    }
    let first = lower
        .split(|ch: char| !ch.is_ascii_alphabetic())
        .find(|word| !word.is_empty())
        .unwrap_or("");
    if !matches!(
        first,
        "hi" | "hello" | "hey" | "yo" | "thanks" | "thank" | "good" | "morning" | "evening"
    ) {
        return false;
    }
    const WORK: &[&str] = &[
        "fix",
        "file",
        "code",
        "test",
        "crate",
        "repo",
        "error",
        "build",
        "run",
        "edit",
        "read",
        "write",
        "search",
        "shell",
        "cargo",
        "git",
        "compile",
        "debug",
        "function",
        "implement",
        "change",
        "review",
        "document",
        "refactor",
        "bug",
    ];
    !WORK.iter().any(|word| lower.contains(word))
}

/// Session grants first, then one-shot grants, trimmed and deduplicated.
fn merged_grants(session_grants: &[String], extra: &[String]) -> Vec<String> {
    let mut grants: Vec<String> = Vec::new();
    for grant in session_grants.iter().chain(extra.iter()) {
        let grant = grant.trim();
        if grant.is_empty() {
            continue;
        }
        if !grants.iter().any(|existing| existing == grant) {
            grants.push(grant.to_string());
        }
    }
    grants
}

/// The session ledger uses the SIM record shape for work history: one problem
/// per session, one attempt per turn. It is intentionally separate from the
/// harness-editing SIM rounds; this domain is `interactive`.
// The parameters are one ledger row; a struct would only rename them.
#[allow(clippy::too_many_arguments)]
fn record_session_turn(
    root: &Path,
    session_id: &str,
    report: &RunReport,
    prompt: &str,
    bundle_domain: &str,
    digest: &harness_schema::HarnessDigest,
    label: &PolicyRef,
    files_changed: &[String],
) -> Result<PathBuf, ChatError> {
    let path = root
        .join(".sim_harn")
        .join("sim")
        .join(format!("{session_id}.json"));
    let mut record = if path.exists() {
        load_record(&path).map_err(|error| ChatError::Internal(error.to_string()))?
    } else {
        harness_schema::SimRecord::empty()
    };
    let problem_name = record
        .problems
        .first()
        .map(|problem| problem.name.clone())
        .unwrap_or_else(|| {
            let first = prompt.lines().next().unwrap_or(prompt).trim();
            let mut name: String = first.chars().take(120).collect();
            if name.is_empty() {
                name = "interactive coding session".into();
            }
            name
        });
    let round = record
        .problems
        .first()
        .map(|problem| problem.attempts.len() as u32 + 1)
        .unwrap_or(1);
    let tool_steps: Vec<_> = report
        .steps
        .iter()
        .filter(|step| step.kind == "tool")
        .collect();
    let total = tool_steps.len() as u32;
    let passed = tool_steps.iter().filter(|step| step.ok).count() as u32;
    let proposal = AttemptProposal {
        problem_id: None,
        problem_name,
        round,
        sample: 0,
        accepted: report.status == harness_schema::RunStatus::Completed,
        backfilled: false,
        what: format!(
            "{} — {}",
            prompt.trim().chars().take(160).collect::<String>(),
            report.reason
        ),
        files: files_changed.to_vec(),
        predicted: Vec::new(),
        fixed: Vec::new(),
        missed: Vec::new(),
        passed,
        total,
        domain: "interactive".into(),
        provenance: Provenance {
            run_id: report.run_id.clone(),
            domain: if bundle_domain.is_empty() {
                "interactive".into()
            } else {
                format!("{bundle_domain}:interactive")
            },
            benchmark: "local_coding_v1".into(),
            policy: label.clone(),
            harness_digest: digest.clone(),
            round,
        },
    };
    append_attempt(&mut record, &proposal)
        .map_err(|error| ChatError::Internal(error.to_string()))?;
    save_record(&path, &record).map_err(|error| ChatError::Internal(error.to_string()))?;
    Ok(path)
}

fn resolve_harness(root: &Path, requested: Option<&str>) -> Result<PathBuf, ChatError> {
    let harness_root = root.join("harness");
    let candidate = match requested {
        Some(name) if !name.trim().is_empty() => {
            if name.contains('/') || name.contains('\\') || name.contains("..") {
                return Err(ChatError::BadRequest(format!(
                    "harness `{name}` must be a bundle directory name"
                )));
            }
            harness_root.join(name)
        }
        _ => {
            let default = harness_root.join("coding-default");
            if default.join("harness.json").is_file() {
                default
            } else {
                let first = list_harnesses(root).into_iter().next();
                match first {
                    Some(first) => harness_root.join(first),
                    None => seed_harness(root)?,
                }
            }
        }
    };
    if !candidate.join("harness.json").is_file() {
        return Err(ChatError::BadRequest(format!(
            "no harness at {}",
            candidate.display()
        )));
    }
    candidate
        .canonicalize()
        .map_err(|error| ChatError::BadRequest(format!("{}: {error}", candidate.display())))
}

fn validate_session_id(id: &str) -> Result<String, ChatError> {
    let id = id.trim();
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ChatError::BadRequest("invalid session id".into()));
    }
    Ok(id.to_string())
}

fn read_session(root: &Path, id: &str) -> Result<ChatSession, ChatError> {
    let path = session_path(root, id);
    if !path.exists() {
        return Ok(ChatSession::empty(id));
    }
    let text = std::fs::read_to_string(&path)?;
    serde_json::from_str(&text)
        .map_err(|error| ChatError::Internal(format!("{}: {error}", path.display())))
}

fn load_session(root: &Path, requested: Option<&str>) -> Result<(String, ChatSession), ChatError> {
    match requested.filter(|id| !id.trim().is_empty()) {
        None => {
            let id = new_session_id();
            let session = ChatSession::empty(&id);
            Ok((id, session))
        }
        Some(id) => {
            let id = validate_session_id(id)?;
            let session = read_session(root, &id)?;
            Ok((id, session))
        }
    }
}

fn save_session(
    root: &Path,
    id: &str,
    report: &RunReport,
    grants: &[String],
    snapshot: Option<&str>,
    patterns: &[String],
) -> Result<(), ChatError> {
    let events = report
        .transcript
        .iter()
        .cloned()
        .map(|mut logged| {
            scrub_event(&mut logged.event, patterns);
            logged
        })
        .collect();
    let session = ChatSession {
        id: id.to_string(),
        updated_at: now_ms(),
        events,
        grants: grants.to_vec(),
        snapshot: snapshot.map(str::to_string),
    };
    write_session(root, &session)
}

fn scrub(text: &mut String, patterns: &[String]) {
    let (clean, _) = redact(text);
    let (clean, _) = redact_patterns(&clean, patterns);
    *text = clean;
}

fn scrub_event(event: &mut Event, patterns: &[String]) {
    match event {
        Event::User { text }
        | Event::Assistant { text }
        | Event::ToolResult { text, .. }
        | Event::Scratchpad { text }
        | Event::Memo { text, .. } => scrub(text, patterns),
        Event::ToolCall { input, .. } => scrub(input, patterns),
        Event::Compact { summary, .. } => scrub(summary, patterns),
    }
}

/// Atomic session write: temp file in the same directory, then rename.
fn write_session(root: &Path, session: &ChatSession) -> Result<(), ChatError> {
    let dir = root.join(".sim_harn").join("sessions");
    std::fs::create_dir_all(&dir)?;
    let bytes = serde_json::to_vec_pretty(session)
        .map_err(|error| ChatError::Internal(error.to_string()))?;
    let path = session_path(root, &session.id);
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn session_path(root: &Path, id: &str) -> PathBuf {
    root.join(".sim_harn")
        .join("sessions")
        .join(format!("{id}.json"))
}

/// `GET /api/sessions`: every parseable session, newest first.
pub fn list_sessions(root: &Path) -> Vec<SessionSummary> {
    let dir = root.join(".sim_harn").join("sessions");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return out;
    };
    for entry in entries.flatten() {
        if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(session) = serde_json::from_str::<ChatSession>(&text) else {
            continue;
        };
        out.push(SessionSummary {
            id: session.id,
            updated_at: session.updated_at,
            grants: session.grants,
            has_snapshot: session.snapshot.is_some(),
        });
    }
    out.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    out
}

/// Byte cap for a rendered transcript. The desktop chat view only needs a
/// readable tail; the session file stays the source of truth.
const TRANSCRIPT_LIMIT: usize = 16 * 1024;

/// Render a stored session as Markdown-ish chat text (capped, read-only).
pub fn session_transcript(root: &Path, id: &str) -> Result<String, ChatError> {
    let id = validate_session_id(id)?;
    let session = read_session(root, &id)?;
    Ok(render_transcript(&session.events))
}

fn render_transcript(events: &[LoggedEvent]) -> String {
    const MARKER: &str = "_(older turns omitted)_";

    let chunks: Vec<String> = events
        .iter()
        .filter_map(|logged| transcript_line(&logged.event))
        .collect();
    if chunks.is_empty() {
        return String::new();
    }

    // Walk backwards from the newest chunk, keeping as many whole chunks as
    // fit in `budget`. Older chunks beyond that are dropped.
    let (mut kept, overflowed) = fill_chunks(&chunks, TRANSCRIPT_LIMIT);
    let mut marker = overflowed && chunks.len() > 1;
    if marker {
        // The omission marker shares the byte budget with the kept chunks.
        (kept, _) = fill_chunks(&chunks, TRANSCRIPT_LIMIT - MARKER.len() - 2);
        marker = true;
    }

    let mut out = String::new();
    if marker {
        out.push_str(MARKER);
    }
    if kept.is_empty() {
        // The newest chunk alone exceeds the budget: keep its safe tail.
        let newest = chunks.last().expect("chunks is non-empty");
        let budget = TRANSCRIPT_LIMIT - if marker { MARKER.len() + 2 } else { 0 };
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&tail_within(newest, budget));
    } else {
        for chunk in kept.iter().rev() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(chunk);
        }
    }
    out
}

/// Collect the newest chunks, in newest-first order, that fit `budget` bytes.
/// Returns the kept chunks and whether any older chunk was dropped.
fn fill_chunks<'a>(chunks: &'a [String], budget: usize) -> (Vec<&'a str>, bool) {
    let mut kept: Vec<&'a str> = Vec::new();
    let mut used = 0usize;
    let mut overflowed = false;
    for chunk in chunks.iter().rev() {
        let separator = if kept.is_empty() { 0 } else { 2 };
        if used + separator + chunk.len() <= budget {
            used += separator + chunk.len();
            kept.push(chunk.as_str());
        } else {
            overflowed = true;
            break;
        }
    }
    (kept, overflowed)
}

/// Keep the tail of `text` within `budget` bytes without splitting a character.
fn tail_within(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.to_string();
    }
    let keep = budget.saturating_sub('…'.len_utf8()).min(text.len());
    let mut start = text.len() - keep;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let mut out = String::with_capacity('…'.len_utf8() + text.len() - start);
    out.push('…');
    out.push_str(&text[start..]);
    out
}

fn transcript_line(event: &Event) -> Option<String> {
    Some(match event {
        Event::User { text } => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            format!("**You:** {text}")
        }
        Event::Assistant { text } => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            format!("**sim_harn:** {text}")
        }
        Event::ToolCall { name, input } => format!("`{name}` · {}", preview(input, 160)),
        Event::ToolResult { text, .. } => {
            format!("  ↳ {} · {}", result_status(text), preview(text, 240))
        }
        other => format!("· {}: {}", other.kind(), preview(other.text(), 160)),
    })
}

/// Collapse whitespace and cut to `limit` characters, marking the cut.
fn preview(text: &str, limit: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut gap = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            gap = !out.is_empty();
            continue;
        }
        if count >= limit {
            out.push('…');
            break;
        }
        if gap {
            out.push(' ');
            gap = false;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// Events store no explicit error flag, so recognise the failure line starts
/// the tool dispatcher produces.
fn result_status(text: &str) -> &'static str {
    let head: String = text
        .trim_start()
        .chars()
        .take(24)
        .collect::<String>()
        .to_lowercase();
    if head.starts_with("error")
        || head.starts_with("failed")
        || head.starts_with("denied")
        || head.starts_with("invalid")
        || head.starts_with("unknown tool")
        || head.starts_with("timed out")
    {
        "fail"
    } else {
        "ok"
    }
}

/// Grant a tool name or command prefix for the rest of the session. The grant
/// is stored on the session and appended to `.sim_harn/approvals.jsonl`.
fn lock_session(root: &Path, id: &str) -> Result<crate::lock::FileLock, ChatError> {
    crate::lock::session_lock(root, id).map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            ChatError::Busy(format!("session `{id}` is running in another client"))
        } else {
            ChatError::Io(error.to_string())
        }
    })
}

pub fn approve_session(root: &Path, session: &str, prefix: &str) -> Result<Vec<String>, ChatError> {
    let id = validate_session_id(session)?;
    let _lock = lock_session(root, &id)?;
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err(ChatError::BadRequest(
            "approval prefix must not be empty".into(),
        ));
    }
    if prefix.chars().count() > 200 || prefix.contains(['\n', '\r']) {
        return Err(ChatError::BadRequest(
            "approval prefix is too long or contains a newline".into(),
        ));
    }

    let mut state = read_session(root, &id)?;
    if !state.grants.iter().any(|grant| grant == prefix) {
        state.grants.push(prefix.to_string());
    }
    state.updated_at = now_ms();
    write_session(root, &state)?;

    ApprovalLedger::open(root)
        .map_err(|error| ChatError::Io(error.to_string()))?
        .grant(prefix)
        .map_err(|error| ChatError::Io(error.to_string()))?;
    Ok(state.grants)
}

/// Restore the snapshot taken before the session's latest turn and return its
/// id.
pub fn undo_session(root: &Path, session: &str) -> Result<String, ChatError> {
    let id = validate_session_id(session)?;
    let _lock = lock_session(root, &id)?;
    let mut state = read_session(root, &id)?;
    let snapshot = state
        .snapshot
        .clone()
        .ok_or_else(|| ChatError::BadRequest(format!("session `{id}` has no snapshot to undo")))?;
    let sandbox =
        Sandbox::new(SandboxConfig::new(root)).map_err(|error| ChatError::Io(error.to_string()))?;
    sandbox
        .restore(&snapshot)
        .map_err(|error| ChatError::Internal(error.to_string()))?;
    state.updated_at = now_ms();
    write_session(root, &state)?;
    Ok(snapshot)
}

fn write_manifest(run_dir: &Path, manifest: &RunManifest) -> Result<(), ChatError> {
    let value =
        serde_json::to_value(manifest).map_err(|error| ChatError::Internal(error.to_string()))?;
    let schema =
        schema_document::document("harness/run-manifest.schema.json").expect("run manifest schema");
    if let Err(errors) = validate(&schema, &value) {
        return Err(ChatError::Internal(format!("run manifest: {errors:?}")));
    }
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|error| ChatError::Internal(error.to_string()))?;
    std::fs::write(run_dir.join("manifest.json"), bytes)?;
    Ok(())
}

fn estimate_cost_usd(model: &str, tokens_in: u32, tokens_out: u32) -> f64 {
    let model = model.to_ascii_lowercase();
    let (input, output) = if model.contains("deepseek") {
        (0.27, 1.10)
    } else if model.contains("gpt-4o-mini") {
        (0.15, 0.60)
    } else if model.contains("gpt-4o") {
        (2.50, 10.00)
    } else if model.contains("claude") {
        (3.00, 15.00)
    } else if model.contains("gemini") {
        (1.25, 5.00)
    } else {
        (0.0, 0.0)
    };
    (f64::from(tokens_in) * input + f64::from(tokens_out) * output) / 1_000_000.0
}

fn policy_label(kind: ProviderKind, model: &str) -> PolicyRef {
    let provider = match kind {
        ProviderKind::OpenAi => "openai",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::OpenAiCodex => "openai-codex",
    };
    PolicyRef {
        provider: provider.to_string(),
        model: model.to_string(),
    }
}

fn status_label(report: &RunReport) -> String {
    serde_json::to_value(report.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", report.status))
}

fn new_run_id() -> RunId {
    let (millis, counter) = next_ids();
    RunId::parse(&format!("run-{millis:013}-{counter:06x}")).expect("generated run id")
}

fn new_session_id() -> String {
    let (millis, counter) = next_ids();
    format!("s-{millis}-{counter:06x}")
}

fn next_ids() -> (u64, u64) {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let counter = ID_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
    (millis, counter)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Fixture helper: a valid bundle for tests and a clean first run.
pub fn seed_harness(root: &Path) -> Result<PathBuf, ChatError> {
    let id = harness_schema::BundleId::parse("coding-default")
        .map_err(|error| ChatError::Internal(error.to_string()))?;
    bundle_layout::init_bundle(root, &id, "coding_source")
        .map_err(|error| ChatError::Io(error.to_string()))
}

/// Used by tests to prove the session round-trips without a model.
pub fn chat_scripted(
    root: &Path,
    prompt: &str,
    session: Option<&str>,
) -> Result<ChatOutcome, ChatError> {
    chat_once(root, prompt, session, None, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("daemon-chat-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn approve_session_persists_grants_and_writes_ledger_scope() {
        let root = temp_root("grants");
        seed_harness(&root).unwrap();

        assert_eq!(
            approve_session(&root, "s-grants", "git push").unwrap(),
            vec!["git push".to_string()]
        );
        // Whitespace is trimmed and duplicates are not added twice.
        assert_eq!(
            approve_session(&root, "s-grants", "  git push  ").unwrap(),
            vec!["git push".to_string()]
        );
        assert!(approve_session(&root, "s-grants", "   ").is_err());
        assert!(approve_session(&root, "../escape", "git push").is_err());

        let session: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(session_path(&root, "s-grants")).unwrap(),
        )
        .unwrap();
        assert_eq!(session["grants"], serde_json::json!(["git push"]));

        let ledger = std::fs::read_to_string(root.join(".sim_harn/approvals.jsonl")).unwrap();
        let lines: Vec<serde_json::Value> = ledger
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            assert_eq!(line["decision"], "granted");
            assert_eq!(line["scope"], "git push");
            assert!(
                line.get("stepId").is_none(),
                "grants are not step scoped: {line}"
            );
        }

        let sessions = list_sessions(&root);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "s-grants");
        assert_eq!(sessions[0].grants, vec!["git push".to_string()]);
        assert!(!sessions[0].has_snapshot);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_after_run_reports_writes_and_undo_restores_content() {
        let root = temp_root("snapshot");
        seed_harness(&root).unwrap();
        std::fs::write(root.join("notes.txt"), b"original").unwrap();

        let wrote = Arc::new(AtomicBool::new(false));
        let wrote_step = Arc::clone(&wrote);
        let write_root = root.clone();
        let options = ChatOptions {
            model: false,
            approved: Vec::new(),
            cancel: None,
            on_step: Some(Arc::new(move |_step: &StepRecord| {
                if !wrote_step.swap(true, Ordering::SeqCst) {
                    std::fs::write(write_root.join("made-during-run.txt"), b"written").unwrap();
                }
            })),
        };
        let outcome = chat_once_with(&root, "write something", None, None, options).unwrap();
        assert_eq!(outcome.status, "completed", "{}", outcome.reason);
        assert!(outcome.snapshot.is_some());
        assert!(
            outcome
                .files_changed
                .contains(&"made-during-run.txt".to_string()),
            "{:?}",
            outcome.files_changed
        );

        // The snapshot is stored on the session and undo restores it.
        assert_eq!(
            read_session(&root, &outcome.session_id).unwrap().snapshot,
            outcome.snapshot
        );
        std::fs::write(root.join("notes.txt"), b"tampered").unwrap();
        let restored = undo_session(&root, &outcome.session_id).unwrap();
        assert_eq!(restored, outcome.snapshot.clone().unwrap());
        assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"original");
        assert!(!root.join("made-during-run.txt").exists());

        // Only the stored undo snapshot survives the turn: the `-after`
        // snapshot used for the diff is gone.
        let sandbox = Sandbox::new(SandboxConfig::new(&root)).unwrap();
        let stored = outcome.snapshot.clone().unwrap();
        let ids: Vec<String> = sandbox.snapshots().into_iter().map(|s| s.id).collect();
        assert!(
            ids.iter().all(|id| !id.ends_with("-after")),
            "after snapshots survived: {ids:?}"
        );
        assert_eq!(ids, vec![stored.clone()]);

        // A snapshot this turn did not create must survive cleanup.
        let unrelated = sandbox.snapshot("unrelated").unwrap().id;

        // A following turn replaces the stored undo point and drops the old
        // one, so previous before-snapshots do not accumulate.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let next = chat_once_with(
            &root,
            "again",
            Some(&outcome.session_id),
            None,
            ChatOptions {
                model: false,
                approved: Vec::new(),
                cancel: None,
                on_step: None,
            },
        )
        .unwrap();
        assert_eq!(next.status, "completed", "{}", next.reason);
        let stored_next = next.snapshot.clone().unwrap();
        assert_ne!(stored_next, stored);
        let mut ids: Vec<String> = sandbox.snapshots().into_iter().map(|s| s.id).collect();
        assert!(
            ids.iter().all(|id| !id.ends_with("-after")),
            "after snapshots survived: {ids:?}"
        );
        ids.sort();
        let mut expected = vec![stored_next.clone(), unrelated.clone()];
        expected.sort();
        assert_eq!(ids, expected);
        assert!(
            !ids.contains(&stored),
            "previous undo snapshot was not dropped: {ids:?}"
        );

        assert!(undo_session(&root, "s-no-snapshot").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_turn_returns_cancelled() {
        let root = temp_root("cancel");
        seed_harness(&root).unwrap();
        let options = ChatOptions {
            model: false,
            approved: Vec::new(),
            cancel: Some(Arc::new(AtomicBool::new(true))),
            on_step: None,
        };
        let outcome = chat_once_with(&root, "stop now", None, None, options).unwrap();
        assert_eq!(outcome.status, "cancelled");
        assert_eq!(outcome.reason, "cancelled by the caller");
        assert_eq!(outcome.turns, 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn merged_grants_are_trimmed_and_deduplicated() {
        assert_eq!(
            merged_grants(
                &["git push".to_string(), " rm".to_string()],
                &[
                    "git push".to_string(),
                    "  ".to_string(),
                    "shell".to_string()
                ]
            ),
            vec![
                "git push".to_string(),
                "rm".to_string(),
                "shell".to_string()
            ]
        );
    }

    #[test]
    fn persisted_events_are_scrubbed() {
        let mut event = Event::ToolResult {
            name: "shell".into(),
            text: "OPENAI_API_KEY=sk-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH custom-secret"
                .into(),
        };
        scrub_event(&mut event, &["custom-[a-z]+".into()]);
        let text = event.text();
        assert!(
            !text.contains("sk-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH"),
            "{text}"
        );
        assert!(!text.contains("custom-secret"), "{text}");
    }

    #[test]
    fn session_transcript_renders_stored_events_and_caps_output() {
        let root = temp_root("transcript");
        let logged = |seq, event| LoggedEvent { seq, at: 0, event };
        let session = ChatSession {
            id: "s-transcript".into(),
            updated_at: 1,
            events: vec![
                logged(
                    0,
                    Event::User {
                        text: "hello".into(),
                    },
                ),
                logged(
                    1,
                    Event::ToolCall {
                        name: "read".into(),
                        input: "{\"path\": \"README.md\"}".into(),
                    },
                ),
                logged(
                    2,
                    Event::ToolResult {
                        name: "read".into(),
                        text: "hi".into(),
                    },
                ),
                logged(
                    3,
                    Event::Assistant {
                        text: "done".into(),
                    },
                ),
                logged(
                    4,
                    Event::Scratchpad {
                        text: "note".into(),
                    },
                ),
            ],
            grants: Vec::new(),
            snapshot: None,
        };
        write_session(&root, &session).unwrap();
        assert_eq!(
            session_transcript(&root, "s-transcript").unwrap(),
            "**You:** hello\n\n`read` · {\"path\": \"README.md\"}\n\n  ↳ ok · hi\n\n**sim_harn:** done\n\n· scratchpad: note"
        );
        assert!(session_transcript(&root, "../escape").is_err());

        let huge = ChatSession {
            id: "s-huge".into(),
            updated_at: 2,
            grants: Vec::new(),
            snapshot: None,
            events: (0..64)
                .map(|i| {
                    logged(
                        i,
                        Event::Assistant {
                            text: format!("turn {i:02} {}", "x".repeat(600)),
                        },
                    )
                })
                .collect(),
        };
        write_session(&root, &huge).unwrap();
        let text = session_transcript(&root, "s-huge").unwrap();
        assert!(
            text.starts_with("_(older turns omitted)_\n\n"),
            "{}",
            &text[..text.len().min(64)]
        );
        assert!(text.contains("turn 63 "), "newest turn missing");
        assert!(!text.contains("turn 00 "), "oldest turn should be dropped");
        assert!(!text.contains("(transcript truncated)"));
        assert!(text.len() <= TRANSCRIPT_LIMIT, "{}", text.len());
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());

        // A newest chunk larger than the cap, with a multibyte payload whose
        // cut lands mid-character: the tail must stay valid UTF-8.
        let multibyte = ChatSession {
            id: "s-multibyte".into(),
            updated_at: 3,
            grants: Vec::new(),
            snapshot: None,
            events: vec![
                logged(
                    0,
                    Event::User {
                        text: "oldest turn".into(),
                    },
                ),
                logged(
                    1,
                    Event::Assistant {
                        text: "é".repeat(TRANSCRIPT_LIMIT),
                    },
                ),
            ],
        };
        write_session(&root, &multibyte).unwrap();
        let text = session_transcript(&root, "s-multibyte").unwrap();
        assert!(
            text.starts_with("_(older turns omitted)_\n\n"),
            "{}",
            text.len()
        );
        assert!(!text.contains("oldest turn"));
        assert!(text.contains('é'));
        assert!(text.len() <= TRANSCRIPT_LIMIT, "{}", text.len());
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_second_client_gets_busy_for_the_same_session() {
        let root = temp_root("lock");
        seed_harness(&root).unwrap();
        let _held = crate::lock::session_lock(&root, "s-locked").unwrap();
        let error = chat_once_with(
            &root,
            "hello",
            Some("s-locked"),
            None,
            ChatOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(error, ChatError::Busy(_)), "{error:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn greetings_skip_tools_but_work_requests_do_not() {
        assert!(is_greeting("hello world"));
        assert!(is_greeting("Hi"));
        assert!(is_greeting("thanks!"));
        assert!(!is_greeting("hello, fix the failing test"));
        assert!(!is_greeting("hello world file"));
        assert!(!is_greeting("what is in README.md?"));
    }
}
