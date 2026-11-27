//! Local daemon: owns one session, recompiles the plan on every mutation, and
//! serves the inspector. The plan is the API — anything the model would see is
//! available to the UI before the call happens.

use std::net::SocketAddr;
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
use harness_guard::Guardrails;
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

/// The tool workspace: `HARNESS_ROOT`, else the daemon's cwd. Shell can be
/// disabled with `HARNESS_ALLOW_SHELL=0`.
fn workspace_router() -> ToolRouter {
    let root = std::env::var_os("HARNESS_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().expect("current dir"));
    let allow_shell = std::env::var("HARNESS_ALLOW_SHELL")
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
                            "path": "target/harness-demo.txt",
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
        note: "scripted policies: no model provider is wired yet".into(),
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
}

async fn run_loop(
    State(app): Shared,
    Json(request): Json<RunRequest>,
) -> Result<Json<RunReport>, (StatusCode, String)> {
    let router = app.lock().await.router.clone();
    let report = tokio::task::spawn_blocking(move || {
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
        let mut runner = Runner::new(router)
            .limits(limits)
            .guards(Guardrails {
                approved: request.approved.unwrap_or_default(),
                allow_destructive: false,
            })
            .verifiers(verifiers);
        for agent in demo_agents() {
            runner = runner.agent(agent);
        }
        let task = request.task.unwrap_or_else(|| {
            "Survey the workspace and report what the tool layer does.".into()
        });
        runner.run("lead", &task)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(report))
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

#[tokio::main]
async fn main() {
    let app = Arc::new(Mutex::new(Inner::seeded()));
    let router = Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/api/state", get(state))
        .route("/api/events", post(add_event))
        .route("/api/config", patch(patch_config))
        .route("/api/pin", post(pin))
        .route("/api/simulate/{kind}", post(simulate))
        .route("/api/reset", post(reset))
        .route("/api/route", post(route_calls))
        .route("/api/loop", get(loop_info))
        .route("/api/run", post(run_loop))
        .route("/api/sandbox", get(sandbox_state))
        .route("/api/sandbox/exec", post(sandbox_exec))
        .route("/api/sandbox/snapshot", post(sandbox_snapshot))
        .route("/api/sandbox/restore", post(sandbox_restore))
        .route("/api/sandbox/drop", post(sandbox_drop))
        .route("/api/sandbox/cleanup", post(sandbox_cleanup))
        .with_state(app);

    let port: u16 = std::env::var("HARNESS_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(7411);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    println!("harnessd listening on http://{addr}");
    axum::serve(listener, router).await.expect("serve");
}
