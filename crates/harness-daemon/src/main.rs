//! Local daemon: owns one session, recompiles the plan on every mutation, and
//! serves the inspector. The plan is the API — anything the model would see is
//! available to the UI before the call happens.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use harness_context::{compile, next_compaction, Plan};
use harness_core::{Config, Event, LoggedEvent};
use harness_sandbox::{Capabilities, CleanupReport, Exec, RestoreReport, SandboxError, SnapshotMeta};
use harness_eval::{run_suite, Report as EvalReport};
use harness_guard::Guardrails;
use harness_provider::{load as load_provider, presets as provider_presets, save as save_provider, test as test_provider, Kind as ProviderKind, Preset, ProviderConfig, ProviderPolicy, ProviderView};
use harness_loop::{Limits, Policy, RunReport, Runner, ScriptedPolicy, Step};
use harness_tools::{catalog, RouteReport, Router as ToolRouter, ToolSpec};
use serde_json::json;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

mod demo;

type Shared = State<Arc<Mutex<Inner>>>;

struct Inner {
    events: Vec<LoggedEvent>,
    config: Config,
    plan: Plan,
    previous: Option<Plan>,
    router: Arc<ToolRouter>,
    cancels: BTreeMap<String, Arc<AtomicBool>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    events: Vec<LoggedEvent>,
    config: Config,
    plan: Plan,
    previous: Option<Plan>,
    tools: &'static [ToolSpec],
    workspace: String,
}

impl Inner {
    fn seeded() -> Self {
        let (config, events) = demo::seed();
        let plan = compile(&events, &config);
        let mut inner = Self {
            events,
            config,
            plan,
            previous: None,
            router: Arc::new(workspace_router()),
            cancels: BTreeMap::new(),
        };
        inner.settle();
        inner
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            events: self.events.clone(),
            config: self.config.clone(),
            plan: self.plan.clone(),
            previous: self.previous.clone(),
            tools: catalog(),
            workspace: self.router.root().display().to_string(),
        }
    }

    fn push(&mut self, event: Event) {
        let seq = self.events.last().map(|e| e.seq + 1).unwrap_or(1);
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        self.events.push(LoggedEvent { seq, at, event });
    }

    /// Append compaction records until the plan fits. Records are events, so
    /// the effect is visible, inspectable, and stable across later turns.
    fn settle(&mut self) {
        for _ in 0..256 {
            if self.plan.used <= self.plan.effective {
                break;
            }
            let Some(event) = next_compaction(&self.events, &self.config) else {
                break;
            };
            self.push(event);
            self.plan = compile(&self.events, &self.config);
        }
    }

    /// The only path to a new plan: keep the old one for the diff view.
    fn recompile(&mut self) {
        let next = compile(&self.events, &self.config);
        self.previous = Some(std::mem::replace(&mut self.plan, next));
        self.settle();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigPatch {
    budget_tokens: Option<u32>,
    reserve_tokens: Option<u32>,
    max_tool_tokens: Option<u32>,
    keep_recent: Option<usize>,
    summarize_batch: Option<usize>,
    summary_max_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct PinRequest {
    seq: u64,
    pinned: bool,
}

fn set_pin(config: &mut Config, seq: u64, pinned: bool) {
    match config.pins.binary_search(&seq) {
        Ok(i) if !pinned => {
            config.pins.remove(i);
        }
        Err(i) if pinned => config.pins.insert(i, seq),
        _ => {}
    }
}

/// Debug builds serve `ui/` from disk so the inspector hot-reloads without a
/// Rust rebuild; release builds carry the files in the binary.
fn ui(name: &str, mime: &'static str) -> impl IntoResponse {
    #[cfg(debug_assertions)]
    {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui")
            .join(name);
        if let Ok(body) = std::fs::read_to_string(path) {
            return ([(header::CONTENT_TYPE, mime)], body);
        }
    }
    ([(header::CONTENT_TYPE, mime)], embedded(name).to_string())
}

fn embedded(name: &str) -> &'static str {
    match name {
        "app.js" => include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/app.js")),
        "icon.svg" => include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/icon.svg")),
        "style.css" => include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/style.css")),
        _ => include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/index.html")),
    }
}

async fn index() -> impl IntoResponse {
    ui("index.html", "text/html; charset=utf-8")
}

async fn app_js() -> impl IntoResponse {
    ui("app.js", "text/javascript; charset=utf-8")
}

async fn style_css() -> impl IntoResponse {
    ui("style.css", "text/css; charset=utf-8")
}

async fn icon() -> impl IntoResponse {
    ui("icon.svg", "image/svg+xml")
}

async fn state(State(app): Shared) -> Json<Snapshot> {
    Json(app.lock().await.snapshot())
}

async fn add_event(State(app): Shared, Json(event): Json<Event>) -> Json<Snapshot> {
    let mut inner = app.lock().await;
    inner.push(event);
    inner.recompile();
    Json(inner.snapshot())
}

async fn patch_config(State(app): Shared, Json(patch): Json<ConfigPatch>) -> Json<Snapshot> {
    let mut inner = app.lock().await;
    let cfg = &mut inner.config;
    if let Some(v) = patch.budget_tokens {
        cfg.budget_tokens = v.clamp(256, 262_144);
    }
    if let Some(v) = patch.reserve_tokens {
        cfg.reserve_tokens = v.min(cfg.budget_tokens);
    }
    if let Some(v) = patch.max_tool_tokens {
        cfg.max_tool_tokens = v.clamp(64, 65_536);
    }
    if let Some(v) = patch.keep_recent {
        cfg.keep_recent = v.min(64);
    }
    if let Some(v) = patch.summarize_batch {
        cfg.summarize_batch = v.clamp(2, 64);
    }
    if let Some(v) = patch.summary_max_tokens {
        cfg.summary_max_tokens = v.clamp(16, 8192);
    }
    inner.recompile();
    Json(inner.snapshot())
}

async fn pin(State(app): Shared, Json(req): Json<PinRequest>) -> Json<Snapshot> {
    let mut inner = app.lock().await;
    set_pin(&mut inner.config, req.seq, req.pinned);
    inner.recompile();
    Json(inner.snapshot())
}

async fn simulate(
    State(app): Shared,
    Path(kind): Path<String>,
) -> Result<Json<Snapshot>, (StatusCode, String)> {
    let mut inner = app.lock().await;
    match kind.as_str() {
        "tool" => {
            let n = inner.events.iter().filter(|e| e.event.kind() == "tool_result").count();
            inner.push(Event::ToolCall {
                name: "cargo test".into(),
                input: format!("cargo test -p gateway --test stream -- --nocapture  # run {}", n + 1),
            });
            inner.push(Event::ToolResult {
                name: "cargo test".into(),
                text: demo::test_log(n + 3, 460),
            });
        }
        "turn" => {
            let n = inner.events.iter().filter(|e| e.event.kind() == "user").count();
            inner.push(Event::User {
                text: format!(
                    "Iteration {n}: the failure still shows up under load. Check whether the writer drains before it signals done, and tell me what you ruled out."
                ),
            });
            inner.push(Event::Assistant {
                text: "Ruled out scheduler starvation: with 2 vCPU the timeout fires after the last poll, not before it. The drain is signalled inside the same select arm that returns, so a waiter can observe closed() while the buffered frame is still queued. I'm going to add a flush barrier before the close and re-run the 30x loop."
                    .into(),
            });
        }
        other => {
            return Err((
                StatusCode::NOT_FOUND,
                format!("unknown simulation: {other}"),
            ))
        }
    }
    inner.recompile();
    Ok(Json(inner.snapshot()))
}

/// The tool workspace: `SIM_HARN_ROOT`, else the daemon's cwd. Shell can be
/// disabled with `SIM_HARN_ALLOW_SHELL=0`.
fn workspace_router() -> ToolRouter {
    let root = std::env::var_os("SIM_HARN_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().expect("current dir"));
    let allow_shell = std::env::var("SIM_HARN_ALLOW_SHELL")
        .map(|v| v != "0")
        .unwrap_or(true);
    ToolRouter::new(&root)
        .unwrap_or_else(|e| panic!("workspace root {}: {e}", root.display()))
        .allow_shell(allow_shell)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SandboxView {
    capabilities: Capabilities,
    usage_bytes: u64,
    snapshots: Vec<SnapshotMeta>,
}

#[derive(Serialize)]
struct Ack {
    ok: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    id: String,
    updated_at: i64,
    events: Vec<LoggedEvent>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessageView {
    role: String,
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionView {
    id: String,
    updated_at: i64,
    messages: Vec<MessageView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunResponse {
    #[serde(flatten)]
    report: RunReport,
    session: String,
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn sessions_dir(root: &FsPath) -> PathBuf {
    root.join(".sim_harn").join("sessions")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn load_session(root: &FsPath, id: &str) -> Option<Session> {
    if !valid_id(id) {
        return None;
    }
    let text = std::fs::read_to_string(sessions_dir(root).join(format!("{id}.json"))).ok()?;
    let mut session: Session = serde_json::from_str(&text).ok()?;
    session.id = id.to_string();
    Some(session)
}

fn save_session(root: &FsPath, session: &Session) -> std::io::Result<()> {
    let dir = sessions_dir(root);
    std::fs::create_dir_all(&dir)?;
    let data = serde_json::to_vec_pretty(session)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(dir.join(format!("{}.json", session.id)), data)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderState {
    configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<ProviderView>,
    presets: Vec<Preset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderInput {
    preset: Option<String>,
    kind: Option<ProviderKind>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    max_tokens: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderTest {
    ok: bool,
    latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn provider_state() -> ProviderState {
    match load_provider() {
        Some(config) => ProviderState {
            configured: true,
            provider: Some(config.view()),
            presets: provider_presets(),
        },
        None => ProviderState {
            configured: false,
            provider: None,
            presets: provider_presets(),
        },
    }
}

async fn provider_get() -> Json<ProviderState> {
    Json(provider_state())
}

async fn provider_set(
    Json(input): Json<ProviderInput>,
) -> Result<Json<ProviderState>, (StatusCode, String)> {
    let kind = input.kind.unwrap_or(ProviderKind::OpenAi);
    let existing = load_provider();
    let requested_preset = input.preset.clone().unwrap_or_default();
    let same_preset = existing
        .as_ref()
        .map(|config| config.preset == requested_preset)
        .unwrap_or(false);
    let mut config = input
        .preset
        .as_deref()
        .and_then(ProviderConfig::from_preset)
        .or_else(|| existing.clone())
        .unwrap_or_else(|| ProviderConfig::defaults(kind));
    if same_preset {
        if let Some(previous) = &existing {
            if input.api_key.is_none() {
                config.api_key = previous.api_key.clone();
            }
        }
    }
    config.kind = kind;
    config.preset = requested_preset;
    if let Some(base) = input.base_url.filter(|value| !value.trim().is_empty()) {
        config.base_url = base.trim().to_string();
    }
    if let Some(model) = input.model.filter(|value| !value.trim().is_empty()) {
        config.model = model.trim().to_string();
    }
    if let Some(key) = input.api_key.filter(|value| !value.trim().is_empty()) {
        config.api_key = key.trim().to_string();
    }
    if let Some(max) = input.max_tokens {
        config.max_tokens = max.clamp(64, 32_000);
    }
    harness_provider::validate(&config)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    save_provider(&config).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(provider_state()))
}

async fn provider_test() -> Result<Json<ProviderTest>, (StatusCode, String)> {
    let config = load_provider().ok_or((
        StatusCode::BAD_REQUEST,
        "configure a provider first".to_string(),
    ))?;
    let result = tokio::task::spawn_blocking(move || test_provider(&config))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(match result {
        Ok((text, latency)) => ProviderTest {
            ok: true,
            latency_ms: latency as u64,
            text: Some(text),
            error: None,
        },
        Err(error) => ProviderTest {
            ok: false,
            latency_ms: 0,
            text: None,
            error: Some(error),
        },
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EvalSummary {
    created_at: i64,
    score: f64,
    passed: usize,
    total: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EvalState {
    last: Option<EvalReport>,
    previous: Option<EvalReport>,
    history: Vec<EvalSummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceInfo {
    id: String,
    bytes: u64,
    modified: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceBody {
    id: String,
    text: String,
}

fn eval_history_path(root: &std::path::Path) -> std::path::PathBuf {
    root.join(".sim_harn").join("evals").join("history.jsonl")
}

fn eval_reports(root: &std::path::Path) -> Vec<EvalReport> {
    let Ok(text) = std::fs::read_to_string(eval_history_path(root)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<EvalReport>(line).ok())
        .collect()
}

async fn eval_state(State(app): Shared) -> Result<Json<EvalState>, (StatusCode, String)> {
    let root = app.lock().await.router.root().to_path_buf();
    let reports = tokio::task::spawn_blocking(move || eval_reports(&root))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let history = reports
        .iter()
        .rev()
        .take(20)
        .map(|report| EvalSummary {
            created_at: report.created_at,
            score: report.score,
            passed: report.passed,
            total: report.total,
        })
        .collect();
    let last = reports.last().cloned();
    let previous = reports
        .len()
        .checked_sub(2)
        .map(|index| reports[index].clone());
    Ok(Json(EvalState {
        last,
        previous,
        history,
    }))
}

async fn eval_run(State(app): Shared) -> Result<Json<EvalReport>, (StatusCode, String)> {
    let root = app.lock().await.router.root().to_path_buf();
    let report = tokio::task::spawn_blocking(move || {
        let report = run_suite();
        let path = eval_history_path(&root);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            use std::io::Write;
            if let Ok(line) = serde_json::to_string(&report) {
                let _ = writeln!(file, "{line}");
            }
        }
        report
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(report))
}

async fn trace_list(State(app): Shared) -> Json<Vec<TraceInfo>> {
    let root = app.lock().await.router.root().to_path_buf();
    let dir = root.join(".sim_harn").join("traces");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let meta = entry.metadata().ok();
            out.push(TraceInfo {
                id: path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default()
                    .to_string(),
                bytes: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta
                    .and_then(|m| m.modified().ok())
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
            });
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    out.truncate(50);
    Json(out)
}

async fn trace_get(
    State(app): Shared,
    Path(id): Path<String>,
) -> Result<Json<TraceBody>, (StatusCode, String)> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err((StatusCode::BAD_REQUEST, "invalid trace id".into()));
    }
    let root = app.lock().await.router.root().to_path_buf();
    let path = root
        .join(".sim_harn")
        .join("traces")
        .join(format!("{id}.jsonl"));
    let text = std::fs::read_to_string(&path)
        .map_err(|_| (StatusCode::NOT_FOUND, format!("trace {id}")))?;
    let text: String = text.chars().take(512 * 1024).collect();
    Ok(Json(TraceBody { id, text }))
}

fn sandbox_error(error: SandboxError) -> (StatusCode, String) {
    let code = match error {
        SandboxError::NotFound { .. } => StatusCode::NOT_FOUND,
        SandboxError::Denied { .. } => StatusCode::FORBIDDEN,
        _ => StatusCode::BAD_REQUEST,
    };
    (code, error.message())
}

async fn sandbox_state(
    State(app): Shared,
) -> Result<Json<SandboxView>, (StatusCode, String)> {
    let sandbox = app.lock().await.router.sandbox_arc();
    tokio::task::spawn_blocking(move || SandboxView {
        capabilities: sandbox.capabilities(),
        usage_bytes: sandbox.usage_bytes(),
        snapshots: sandbox.snapshots(),
    })
    .await
    .map(Json)
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize)]
struct ExecRequest {
    command: String,
}

async fn sandbox_exec(
    State(app): Shared,
    Json(request): Json<ExecRequest>,
) -> Result<Json<Exec>, (StatusCode, String)> {
    let sandbox = app.lock().await.router.sandbox_arc();
    tokio::task::spawn_blocking(move || sandbox.run(&request.command))
        .await
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

#[derive(Deserialize)]
struct LabelRequest {
    label: String,
}

async fn sandbox_snapshot(
    State(app): Shared,
    Json(request): Json<LabelRequest>,
) -> Result<Json<SnapshotMeta>, (StatusCode, String)> {
    let sandbox = app.lock().await.router.sandbox_arc();
    tokio::task::spawn_blocking(move || sandbox.snapshot(&request.label))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(Json)
        .map_err(sandbox_error)
}

#[derive(Deserialize)]
struct IdRequest {
    id: String,
}

async fn sandbox_restore(
    State(app): Shared,
    Json(request): Json<IdRequest>,
) -> Result<Json<RestoreReport>, (StatusCode, String)> {
    let sandbox = app.lock().await.router.sandbox_arc();
    tokio::task::spawn_blocking(move || sandbox.restore(&request.id))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(Json)
        .map_err(sandbox_error)
}

async fn sandbox_drop(
    State(app): Shared,
    Json(request): Json<IdRequest>,
) -> Result<Json<Ack>, (StatusCode, String)> {
    let sandbox = app.lock().await.router.sandbox_arc();
    tokio::task::spawn_blocking(move || sandbox.drop_snapshot(&request.id))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(sandbox_error)?;
    Ok(Json(Ack { ok: true }))
}

async fn sandbox_cleanup(
    State(app): Shared,
) -> Result<Json<CleanupReport>, (StatusCode, String)> {
    let sandbox = app.lock().await.router.sandbox_arc();
    tokio::task::spawn_blocking(move || sandbox.cleanup())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(Json)
        .map_err(sandbox_error)
}

#[derive(Deserialize)]
struct RouteRequest {
    text: String,
}

async fn route_calls(
    State(app): Shared,
    Json(request): Json<RouteRequest>,
) -> Result<Json<RouteReport>, (StatusCode, String)> {
    let router = app.lock().await.router.clone();
    tokio::task::spawn_blocking(move || router.route(&request.text))
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("route task failed: {e}"),
            )
        })
}

/// Deterministic policies: the provider is not wired yet, so the demo shows the
/// loop, budgets, routing, and tool execution without pretending to reason.
fn demo_agents() -> Vec<Box<dyn Policy>> {
    vec![
        Box::new(
            ScriptedPolicy::new(
                "lead",
                vec![
                    Step::Call {
                        name: "list_dir".into(),
                        args: json!({"path": ".", "depth": 1}),
                    },
                    Step::Call {
                        name: "read_file".into(),
                        args: json!({"path": "crates/harness-tools/src/lib.rs", "limit": 14}),
                    },
                    Step::Call {
                        name: "shell".into(),
                        args: json!({"command": "rm -rf target"}),
                    },
                    Step::Call {
                        name: "write_file".into(),
                        args: json!({
                            "path": "target/sim_harn-demo.txt",
                            "content": "written by the demo agent; its verification ran right after\n"
                        }),
                    },
                    Step::Delegate {
                        agent: "reviewer".into(),
                        task: "Locate the dispatch entry point and report the file and symbol."
                            .into(),
                    },
                    Step::Finish(
                        "Surveyed the workspace, refused a destructive command, wrote a scratch file whose verification ran, and delegated the symbol lookup to reviewer."
                            .into(),
                    ),
                ],
            )
            .closing("lead: script exhausted"),
        ),
        Box::new(
            ScriptedPolicy::new(
                "reviewer",
                vec![
                    Step::Call {
                        name: "search".into(),
                        args: json!({"pattern": "pub fn dispatch", "max_results": 3}),
                    },
                    Step::Finish(
                        "dispatch is defined in crates/harness-tools/src/lib.rs; the search hit is in this run's transcript."
                            .into(),
                    ),
                ],
            )
            .closing("reviewer: script exhausted"),
        ),
    ]
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentInfo {
    name: String,
    role: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoopInfo {
    agents: Vec<AgentInfo>,
    limits: Limits,
    note: String,
}

async fn loop_info() -> Json<LoopInfo> {
    Json(LoopInfo {
        agents: vec![
            AgentInfo {
                name: "lead".into(),
                role: "surveys the workspace and decides when to delegate".into(),
            },
            AgentInfo {
                name: "reviewer".into(),
                role: "locates symbols and reports back to the lead".into(),
            },
        ],
        limits: Limits::default(),
        note: "scripted agents for the demo · connect a model above and tick model to run it".into(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunRequest {
    task: Option<String>,
    max_turns: Option<u32>,
    max_tool_calls: Option<u32>,
    max_total_tokens: Option<u32>,
    stall_after: Option<u32>,
    max_depth: Option<u32>,
    verify: Option<bool>,
    approved: Option<Vec<String>>,
    policy: Option<String>,
    session: Option<String>,
    run_id: Option<String>,
}

async fn run_loop(
    State(app): Shared,
    Json(request): Json<RunRequest>,
) -> Result<Json<RunResponse>, (StatusCode, String)> {
    let (router, cancel) = {
        let mut inner = app.lock().await;
        let router = inner.router.clone();
        let cancel = request.run_id.as_ref().map(|id| {
            let flag = Arc::new(AtomicBool::new(false));
            inner.cancels.insert(id.clone(), flag.clone());
            flag
        });
        (router, cancel)
    };
    let root = router.root().to_path_buf();
    let session_id = request
        .session
        .clone()
        .unwrap_or_else(|| format!("{}-{}", now_millis(), std::process::id()));
    let run_id = request.run_id.clone();

    let outcome = tokio::task::spawn_blocking(move || -> Result<(RunReport, String), String> {
        let mut limits = Limits::default();
        if let Some(v) = request.max_turns {
            limits.max_turns = v.clamp(1, 50);
        }
        if let Some(v) = request.max_tool_calls {
            limits.max_tool_calls = v.clamp(1, 100);
        }
        if let Some(v) = request.max_total_tokens {
            limits.max_total_tokens = v.clamp(100, 2_000_000);
        }
        if let Some(v) = request.stall_after {
            limits.stall_after = v.clamp(2, 20);
        }
        if let Some(v) = request.max_depth {
            limits.max_depth = v.clamp(0, 4);
        }

        let verifiers = if request.verify.unwrap_or(true) {
            vec!["cargo check --offline --quiet".to_string()]
        } else {
            Vec::new()
        };
        let history = if request.session.is_some() {
            load_session(&root, &session_id)
                .map(|session| session.events)
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let mut runner = Runner::new(router)
            .limits(limits)
            .guards(Guardrails {
                approved: request.approved.unwrap_or_default(),
                allow_destructive: false,
            })
            .verifiers(verifiers)
            .history(history);
        if let Some(flag) = cancel {
            runner = runner.cancel(flag);
        }

        let task = request.task.unwrap_or_else(|| {
            "Survey the workspace and report what the tool layer does.".into()
        });
        let report = if request.policy.as_deref() == Some("model") {
            let config = load_provider().ok_or_else(|| {
                "no model configured: save a provider in the model panel first".to_string()
            })?;
            runner
                .agent(Box::new(ProviderPolicy::new(config)))
                .run("agent", &task)
        } else {
            for agent in demo_agents() {
                runner = runner.agent(agent);
            }
            runner.run("lead", &task)
        };

        let session = Session {
            id: session_id.clone(),
            updated_at: now_millis(),
            events: report.transcript.clone(),
        };
        save_session(&root, &session).map_err(|error| format!("session: {error}"))?;
        Ok((report, session.id))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some(id) = &run_id {
        app.lock().await.cancels.remove(id);
    }
    let (report, session) =
        outcome.map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    Ok(Json(RunResponse { report, session }))
}

async fn session_get(
    State(app): Shared,
    Path(id): Path<String>,
) -> Result<Json<SessionView>, (StatusCode, String)> {
    let root = app.lock().await.router.root().to_path_buf();
    let session = load_session(&root, &id)
        .ok_or((StatusCode::NOT_FOUND, format!("session {id}")))?;
    let messages = session
        .events
        .iter()
        .filter_map(|logged| match &logged.event {
            Event::User { text } => Some(MessageView {
                role: "user".into(),
                text: text.clone(),
            }),
            Event::Assistant { text } => Some(MessageView {
                role: "assistant".into(),
                text: text.clone(),
            }),
            _ => None,
        })
        .collect();
    Ok(Json(SessionView {
        id: session.id,
        updated_at: session.updated_at,
        messages,
    }))
}

#[derive(Deserialize)]
struct CancelRequest {
    id: String,
}

async fn run_cancel(State(app): Shared, Json(request): Json<CancelRequest>) -> Json<Ack> {
    let inner = app.lock().await;
    if let Some(flag) = inner.cancels.get(&request.id) {
        flag.store(true, Ordering::Relaxed);
    }
    Json(Ack { ok: true })
}

async fn reset(State(app): Shared) -> Json<Snapshot> {
    let mut inner = app.lock().await;
    let previous = Some(inner.plan.clone());
    let (config, events) = demo::seed();
    inner.config = config;
    inner.events = events;
    inner.plan = compile(&inner.events, &inner.config);
    inner.settle();
    inner.previous = previous;
    Json(inner.snapshot())
}

fn app() -> Router {
    let app_state = Arc::new(Mutex::new(Inner::seeded()));
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/icon.svg", get(icon))
        .route("/api/state", get(state))
        .route("/api/events", post(add_event))
        .route("/api/config", patch(patch_config))
        .route("/api/pin", post(pin))
        .route("/api/simulate/{kind}", post(simulate))
        .route("/api/reset", post(reset))
        .route("/api/route", post(route_calls))
        .route("/api/loop", get(loop_info))
        .route("/api/provider", get(provider_get).post(provider_set))
        .route("/api/provider/test", post(provider_test))
        .route("/api/eval", get(eval_state))
        .route("/api/eval/run", post(eval_run))
        .route("/api/traces", get(trace_list))
        .route("/api/traces/{id}", get(trace_get))
        .route("/api/sandbox", get(sandbox_state))
        .route("/api/sandbox/exec", post(sandbox_exec))
        .route("/api/sandbox/snapshot", post(sandbox_snapshot))
        .route("/api/sandbox/restore", post(sandbox_restore))
        .route("/api/sandbox/drop", post(sandbox_drop))
        .route("/api/sandbox/cleanup", post(sandbox_cleanup))
        .route("/api/run", post(run_loop))
        .route("/api/run/cancel", post(run_cancel))
        .route("/api/session/{id}", get(session_get))
        .with_state(app_state)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str).unwrap_or("serve") {
        "serve" => {
            if let Err(error) = serve().await {
                eprintln!("sim_harn: {error}");
                std::process::exit(1);
            }
        }
        "desktop" => {
            if let Err(error) = desktop().await {
                eprintln!("sim_harn: {error}");
                std::process::exit(1);
            }
        }
        "-V" | "--version" => println!("sim_harn {}", env!("CARGO_PKG_VERSION")),
        "-h" | "--help" | "help" => help(),
        other => {
            eprintln!("unknown command `{other}`\n");
            help();
            std::process::exit(2);
        }
    }
}

async fn serve() -> std::io::Result<()> {
    let port: u16 = std::env::var("SIM_HARN_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(7411);
    let listener = bind(port).await?;
    let addr = listener.local_addr()?;
    println!("sim_harn listening on http://{addr}");
    axum::serve(listener, app()).await
}

/// Serve on an ephemeral port and put it in a window. With a Chromium-family
/// browser that means a real app window (own profile, `--app`); otherwise the
/// default browser opens and the server waits for Ctrl+C.
async fn desktop() -> std::io::Result<()> {
    let listener = bind(0).await?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}");
    println!("sim_harn desktop: {url}");

    let launched = open_browser(&url);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app()).await;
    });

    match launched {
        Launched::Tracked(mut child) => {
            let _ = tokio::task::spawn_blocking(move || child.wait()).await;
        }
        Launched::Opened | Launched::Failed => {
            println!("Ctrl+C stops the server.");
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    server.abort();
    Ok(())
}

async fn bind(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await
}

enum Launched {
    /// The browser process is the window; its exit ends the app.
    Tracked(std::process::Child),
    /// A launcher handed off to a browser we cannot track.
    Opened,
    Failed,
}

fn open_browser(url: &str) -> Launched {
    if let Ok(custom) = std::env::var("SIM_HARN_BROWSER") {
        if let Some(child) = try_spawn(&custom, &[url.to_string()]) {
            return Launched::Tracked(child);
        }
    }

    let profile = data_home().join("sim_harn").join("profile");
    let _ = std::fs::create_dir_all(&profile);
    for name in [
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
        "brave",
        "brave-browser",
        "microsoft-edge-stable",
        "vivaldi-stable",
    ] {
        if which(name).is_none() {
            continue;
        }
        let args = vec![
            format!("--app={url}"),
            "--class=sim_harn".to_string(),
            format!("--user-data-dir={}", profile.display()),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            "--window-size=1440,960".to_string(),
        ];
        if let Some(child) = try_spawn(name, &args) {
            return Launched::Tracked(child);
        }
    }

    for launcher in ["firefox", "xdg-open"] {
        if which(launcher).is_none() {
            continue;
        }
        if let Some(mut child) = try_spawn(launcher, &[url.to_string()]) {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Launched::Opened;
        }
    }
    Launched::Failed
}

fn try_spawn(program: &str, args: &[String]) -> Option<std::process::Child> {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()
}

fn which(program: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn data_home() -> std::path::PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
}

fn help() {
    println!(
        "sim_harn {} — coding-agent harness\n\nUSAGE\n  sim_harn [serve]      daemon on http://127.0.0.1:7411\n  sim_harn desktop      serve on an ephemeral port and open the app window\n  sim_harn --version\n\nENV\n  SIM_HARN_PORT         serve port (default 7411)\n  SIM_HARN_ROOT         tool workspace (default cwd)\n  SIM_HARN_BROWSER      browser command for desktop mode\n  SIM_HARN_SANDBOX_NET=1  allow network inside the sandbox\n  SIM_HARN_ALLOW_SHELL=0  disable the shell tool",
        env!("CARGO_PKG_VERSION")
    );
}
