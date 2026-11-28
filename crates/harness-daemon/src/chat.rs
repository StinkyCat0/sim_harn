//! Synchronous chat turns: build a run from the session transcript, drive the
//! model loop, persist the transcript. The HTTP layer wraps this in
//! `spawn_blocking`; the CLI REPL calls it directly.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use harness_artifact::{bundle_layout, digest_bundle, load as load_bundle, prompt as read_prompt};
use harness_core::{Config, LoggedEvent, SystemClock};
use harness_loop::{
    run_loop, ModelPolicy, Policy, PolicyAction, RunContext, RunReport, ScriptedPolicy, StepRecord,
};
use harness_provider::{resolve, ProviderKind};
use harness_schema::{
    schema_document, validate, Budget, PolicyRef, Provenance, RunId, RunManifest, Split,
};
use harness_sim::{append_attempt, load_record, save_record, AttemptProposal};
use harness_tools::BuiltinProvider;
use serde::{Deserialize, Serialize};

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatError {
    NoProvider,
    BadRequest(String),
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

#[derive(Clone, Debug, Serialize)]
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
    pub blocked: u32,
    pub approvals_required: u32,
    pub trace_path: String,
    pub sim_path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatSession {
    id: String,
    updated_at: i64,
    events: Vec<LoggedEvent>,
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

/// `model=false` is for tests and demos; the CLI chat and UI always request a
/// model turn.
pub fn chat_once(
    root: &Path,
    prompt: &str,
    session: Option<&str>,
    harness: Option<&str>,
    model: bool,
) -> Result<ChatOutcome, ChatError> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(ChatError::BadRequest("prompt must not be empty".into()));
    }
    if prompt.chars().count() > 64 * 1024 {
        return Err(ChatError::BadRequest("prompt is too long".into()));
    }

    let (session_id, history) = load_session(root, session)?;
    let harness_dir = resolve_harness(root, harness)?;
    let bundle =
        load_bundle(&harness_dir).map_err(|error| ChatError::BadRequest(error.to_string()))?;
    let system_prompt = read_prompt(&harness_dir, &bundle.prompt_policy.system_file)
        .map_err(|error| ChatError::BadRequest(error.to_string()))?;
    let digest =
        digest_bundle(&harness_dir).map_err(|error| ChatError::Internal(error.to_string()))?;

    let provider = if model {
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

    let run_id = new_run_id();
    let run_dir = root.join(".sim_harn").join("runs").join(run_id.as_str());
    std::fs::create_dir_all(&run_dir)?;

    let dispatcher =
        BuiltinProvider::new(root).map_err(|error| ChatError::Io(error.to_string()))?;
    let sandbox = dispatcher.sandbox_arc();
    let mut ctx = RunContext::new(
        run_id.clone(),
        root.to_path_buf(),
        Box::new(dispatcher),
        sandbox,
        Arc::new(SystemClock) as Arc<dyn harness_core::Clock>,
        &run_dir,
        label.clone(),
    )
    .map_err(|error| ChatError::Io(error.to_string()))?;
    ctx.history = history;
    // A model session gets the model's whole window minus the reply reserve;
    // the scripted policy keeps the small fixed plan its tests pin.
    let (window, reserve) = provider
        .as_ref()
        .map(|config| (config.context_window, config.reply_reserve()))
        .unwrap_or((4096, 256));
    let max_turns = 8;
    ctx.config = Config {
        system_prompt,
        budget_tokens: window,
        reserve_tokens: reserve,
        max_tool_tokens: ((window - reserve) / 16).max(2000),
        summarize_batch: 6,
        summary_max_tokens: 300,
        keep_recent: 6,
        ..Config::default()
    };
    ctx.budget = Budget {
        max_turns,
        max_tool_calls: 24,
        max_context_tokens: window,
        // Every turn may fill the window; the turn limit is the real ceiling.
        max_total_tokens: window.saturating_mul(max_turns).max(200_000),
        max_seconds: 300,
        max_depth: 2,
        stall_after: 3,
    };
    ctx.domain = bundle.domain.clone();
    ctx.benchmark = "local_coding_v1".into();
    ctx.verifiers = Vec::new();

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
        Some(config) => Box::new(ModelPolicy::new(config)),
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
    let report = run_loop(prompt, &mut ctx, policy.as_mut());
    save_session(root, &session_id, &report)?;
    let sim_path = record_session_turn(
        root,
        &session_id,
        &report,
        prompt,
        &bundle.domain,
        &digest,
        &label,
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
        duration_ms: report.duration_ms,
        blocked: report.blocked,
        approvals_required: report.approvals_required,
        trace_path: report.trace_path.display().to_string(),
        sim_path: sim_path.display().to_string(),
    })
}

/// The session ledger uses the SIM record shape for work history: one problem
/// per session, one attempt per turn. It is intentionally separate from the
/// harness-editing SIM rounds; this domain is `interactive`.
fn record_session_turn(
    root: &Path,
    session_id: &str,
    report: &RunReport,
    prompt: &str,
    bundle_domain: &str,
    digest: &harness_schema::HarnessDigest,
    label: &PolicyRef,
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
        files: Vec::new(),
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

fn load_session(
    root: &Path,
    requested: Option<&str>,
) -> Result<(String, Vec<LoggedEvent>), ChatError> {
    let Some(id) = requested.filter(|id| !id.trim().is_empty()) else {
        return Ok((new_session_id(), Vec::new()));
    };
    if id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ChatError::BadRequest("invalid session id".into()));
    }
    let path = session_path(root, id);
    if !path.exists() {
        return Ok((id.to_string(), Vec::new()));
    }
    let text = std::fs::read_to_string(&path)?;
    let session: ChatSession = serde_json::from_str(&text)
        .map_err(|error| ChatError::Internal(format!("{}: {error}", path.display())))?;
    Ok((session.id, session.events))
}

fn save_session(root: &Path, id: &str, report: &RunReport) -> Result<(), ChatError> {
    let dir = root.join(".sim_harn").join("sessions");
    std::fs::create_dir_all(&dir)?;
    let session = ChatSession {
        id: id.to_string(),
        updated_at: now_ms(),
        events: report.transcript.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&session)
        .map_err(|error| ChatError::Internal(error.to_string()))?;
    let path = session_path(root, id);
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
