//! Local daemon: a read-mostly view over `.sim_harn/` plus provider settings.
//! It owns no state that cannot be reconstructed from files the CLI writes.

use std::collections::HashMap;
use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use harness_loop::StepRecord;
use harness_provider::{load, presets, resolve, save, ProviderConfig, ProviderKind, ProviderView};
use harness_sandbox::{Config as SandboxConfig, Sandbox};
use harness_schema::{EvalReport, RunManifest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub mod chat;
mod lock;

pub use chat::{
    approve_session, chat_once, chat_once_with, list_sessions, undo_session, ChatError,
    ChatOptions, ChatOutcome, SessionSummary,
};

static JOB_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum JobStatus {
    Running,
    Done,
    Error,
    Interrupted,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Done => "done",
            JobStatus::Error => "error",
            JobStatus::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobRecord {
    status: JobStatus,
    steps: Vec<StepRecord>,
    outcome: Option<ChatOutcome>,
    error: Option<String>,
    created_at: i64,
    updated_at: i64,
}

struct Job {
    status: JobStatus,
    steps: Vec<StepRecord>,
    outcome: Option<ChatOutcome>,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
    created_at: i64,
    updated_at: i64,
}

impl Job {
    fn record(&self) -> JobRecord {
        JobRecord {
            status: self.status,
            steps: self.steps.clone(),
            outcome: self.outcome.clone(),
            error: self.error.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

fn jobs_dir(root: &Path) -> PathBuf {
    root.join(".sim_harn").join("jobs")
}

fn job_path(root: &Path, id: &str) -> PathBuf {
    jobs_dir(root).join(format!("{id}.json"))
}

fn persist_job(root: &Path, id: &str, job: &Job) {
    let dir = jobs_dir(root);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = job_path(root, id);
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let Ok(bytes) = serde_json::to_vec_pretty(&job.record()) else {
        return;
    };
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn load_jobs(root: &Path) -> HashMap<String, Job> {
    let mut jobs = HashMap::new();
    let Ok(entries) = std::fs::read_dir(jobs_dir(root)) else {
        return jobs;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(mut record) = serde_json::from_str::<JobRecord>(&text) else {
            continue;
        };
        if record.status == JobStatus::Running {
            record.status = JobStatus::Interrupted;
            record.error =
                Some("daemon restarted before this turn finished; rerun the prompt".to_string());
            record.updated_at = now_ms();
            let job = Job {
                status: record.status,
                steps: record.steps,
                outcome: record.outcome,
                error: record.error,
                cancel: Arc::new(AtomicBool::new(false)),
                created_at: record.created_at,
                updated_at: record.updated_at,
            };
            persist_job(root, id, &job);
            jobs.insert(id.to_string(), job);
        } else {
            jobs.insert(
                id.to_string(),
                Job {
                    status: record.status,
                    steps: record.steps,
                    outcome: record.outcome,
                    error: record.error,
                    cancel: Arc::new(AtomicBool::new(false)),
                    created_at: record.created_at,
                    updated_at: record.updated_at,
                },
            );
        }
    }
    jobs
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
struct AppState {
    root: Arc<PathBuf>,
    jobs: Arc<Mutex<HashMap<String, Job>>>,
    token: Arc<String>,
}

fn new_token() -> String {
    let mut bytes = [0u8; 24];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok()
    {
        return bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{nanos:032x}{:08x}", std::process::id())
}

pub fn router(root: PathBuf) -> Router {
    let loaded = load_jobs(&root);
    let state = AppState {
        root: Arc::new(root),
        jobs: Arc::new(Mutex::new(loaded)),
        token: Arc::new(new_token()),
    };
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/icon.svg", get(icon))
        .route("/api/health", get(health))
        .route("/api/token", get(api_token))
        .route("/api/provider", get(provider_get).post(provider_set))
        .route("/api/provider/test", post(provider_test))
        .route("/api/tools", get(tools))
        .route("/api/harnesses", get(harnesses))
        .route("/api/chat", post(chat_turn))
        .route("/api/chat/jobs", post(chat_job_start))
        .route("/api/chat/jobs/{id}", get(chat_job_get))
        .route("/api/chat/jobs/{id}/cancel", post(chat_job_cancel))
        .route("/api/sessions", get(sessions))
        .route("/api/sessions/{id}/approve", post(session_approve))
        .route("/api/sessions/{id}/undo", post(session_undo))
        .route("/api/runs", get(runs))
        .route("/api/runs/{id}", get(run))
        .route("/api/runs/{id}/trace", get(run_trace))
        .route("/api/evals", get(evals))
        .route("/api/evals/{id}", get(eval))
        .route("/api/sim/summary", get(sim_summary))
        .route("/api/sim/{run}", get(sim))
        .route("/api/sandbox", get(sandbox))
        .route("/api/sandbox/exec", post(sandbox_exec))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_post_token,
        ))
        .with_state(state)
}

async fn api_token(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "token": *state.token }))
}

async fn require_post_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if request.method() == Method::POST && request.uri().path().starts_with("/api/") {
        let supplied = request
            .headers()
            .get("x-sim-harn-token")
            .and_then(|value| value.to_str().ok());
        if supplied != Some(state.token.as_str()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }
    Ok(next.run(request).await)
}

async fn index() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("../../../ui/index.html"),
    )
}

async fn app_js() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("../../../ui/app.js"),
    )
}

async fn style_css() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("../../../ui/style.css"),
    )
}

async fn icon() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("../../../ui/icon.svg"),
    )
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "name": "sim_harn", "version": env!("CARGO_PKG_VERSION") }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderState {
    configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<ProviderView>,
    source: Option<String>,
    presets: Vec<harness_provider::Preset>,
    /// Login state per subscription; tokens never leave `auth.json`.
    subscriptions: Vec<harness_provider::SubscriptionStatus>,
}

fn provider_state() -> ProviderState {
    let subscriptions = harness_provider::Subscription::ALL
        .into_iter()
        .map(harness_provider::subscription::status)
        .collect();
    match resolve() {
        Some(resolved) => ProviderState {
            configured: true,
            provider: Some(resolved.config.view()),
            source: Some(
                match resolved.source {
                    harness_provider::KeySource::File => "file",
                    harness_provider::KeySource::Env => "environment",
                    harness_provider::KeySource::ProviderEnv => "provider environment",
                }
                .to_string(),
            ),
            presets: presets(),
            subscriptions,
        },
        None => ProviderState {
            configured: false,
            provider: None,
            source: None,
            presets: presets(),
            subscriptions,
        },
    }
}

async fn provider_get() -> Json<ProviderState> {
    Json(provider_state())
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

async fn provider_set(
    Json(input): Json<ProviderInput>,
) -> Result<Json<ProviderState>, (StatusCode, String)> {
    let existing = load();
    let mut config = input
        .preset
        .as_deref()
        .and_then(ProviderConfig::from_preset)
        .or_else(|| existing.clone())
        .unwrap_or_else(|| ProviderConfig::defaults(ProviderKind::OpenAi));
    if let Some(kind) = input.kind {
        config.kind = kind;
    }
    if let Some(base) = input.base_url.filter(|value| !value.trim().is_empty()) {
        config.base_url = base.trim().to_string();
    }
    if let Some(model) = input.model.filter(|value| !value.trim().is_empty()) {
        config.model = model.trim().to_string();
    }
    if let Some(key) = input.api_key.filter(|value| !value.trim().is_empty()) {
        config.api_key = key.trim().to_string();
    } else if let Some(existing) = existing {
        config.api_key = existing.api_key;
    }
    if let Some(max) = input.max_tokens {
        config.max_tokens = max.max(64).min(config.context_window);
    }
    config
        .validate()
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    save(&config).map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    Ok(Json(provider_state()))
}

async fn provider_test() -> Result<Json<Value>, (StatusCode, String)> {
    let config = resolve().map(|resolved| resolved.config).ok_or((
        StatusCode::BAD_REQUEST,
        "configure a provider first".to_string(),
    ))?;
    let result = tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        harness_provider::complete(&config, "Reply with the single word: ok", &[])
            .map(|reply| (reply.text, started.elapsed().as_millis() as u64))
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    Ok(Json(match result {
        Ok((text, latency_ms)) => json!({ "ok": true, "latencyMs": latency_ms, "text": text }),
        Err(error) => json!({ "ok": false, "error": error.to_string() }),
    }))
}

async fn tools() -> Json<Value> {
    Json(json!(harness_tools::catalog()))
}

async fn harnesses(State(state): State<AppState>) -> Json<Value> {
    Json(json!(chat::list_harnesses(&state.root)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatRequest {
    prompt: String,
    session: Option<String>,
    harness: Option<String>,
    policy: Option<String>,
}

async fn chat_turn(
    State(state): State<AppState>,
    Json(request): Json<ChatRequest>,
) -> Result<Json<ChatOutcome>, (StatusCode, String)> {
    let root = (*state.root).clone();
    let model = request.policy.as_deref() != Some("scripted");
    let outcome = tokio::task::spawn_blocking(move || {
        chat::chat_once(
            &root,
            &request.prompt,
            request.session.as_deref(),
            request.harness.as_deref(),
            model,
        )
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    match outcome {
        Ok(outcome) => Ok(Json(outcome)),
        Err(error @ (ChatError::NoProvider | ChatError::BadRequest(_))) => {
            Err((StatusCode::BAD_REQUEST, error.to_string()))
        }
        Err(error @ ChatError::Busy(_)) => Err((StatusCode::CONFLICT, error.to_string())),
        Err(error) => Err((StatusCode::INTERNAL_SERVER_ERROR, error.to_string())),
    }
}

fn chat_error_response(error: ChatError) -> (StatusCode, String) {
    match error {
        ChatError::NoProvider | ChatError::BadRequest(_) => {
            (StatusCode::BAD_REQUEST, error.to_string())
        }
        ChatError::Busy(_) => (StatusCode::CONFLICT, error.to_string()),
        ChatError::Io(_) | ChatError::Internal(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        }
    }
}

fn next_job_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let counter = JOB_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
    format!("job-{millis:013}-{counter:06x}")
}

/// Start the turn in a blocking worker so the HTTP request returns at once.
/// Steps stream into the job record; status is `running` until the worker
/// finishes or panics.
async fn chat_job_start(
    State(state): State<AppState>,
    Json(request): Json<ChatRequest>,
) -> Json<Value> {
    let job_id = next_job_id();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let now = now_ms();
        let mut jobs = state.jobs.lock().expect("job lock");
        let job = Job {
            status: JobStatus::Running,
            steps: Vec::new(),
            outcome: None,
            error: None,
            cancel: Arc::clone(&cancel),
            created_at: now,
            updated_at: now,
        };
        persist_job(&state.root, &job_id, &job);
        jobs.insert(job_id.clone(), job);
    }

    let root = (*state.root).clone();
    let jobs = Arc::clone(&state.jobs);
    let steps_jobs = Arc::clone(&jobs);
    let steps_root = root.clone();
    let steps_id = job_id.clone();
    let final_id = job_id.clone();
    let final_root = root.clone();
    let model = request.policy.as_deref() != Some("scripted");
    let prompt = request.prompt;
    let session = request.session;
    let harness = request.harness;
    let options = ChatOptions {
        model,
        approved: Vec::new(),
        cancel: Some(cancel),
        on_step: Some(Arc::new(move |step: &StepRecord| {
            if let Ok(mut jobs) = steps_jobs.lock() {
                if let Some(job) = jobs.get_mut(&steps_id) {
                    job.steps.push(step.clone());
                    job.updated_at = now_ms();
                    persist_job(&steps_root, &steps_id, job);
                }
            }
        })),
    };

    tokio::task::spawn_blocking(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            chat_once_with(
                &root,
                &prompt,
                session.as_deref(),
                harness.as_deref(),
                options,
            )
        }));
        let mut jobs = jobs.lock().expect("job lock");
        let Some(job) = jobs.get_mut(&final_id) else {
            return;
        };
        match result {
            Ok(Ok(outcome)) => {
                job.status = JobStatus::Done;
                job.outcome = Some(outcome);
            }
            Ok(Err(error)) => {
                job.status = JobStatus::Error;
                job.error = Some(error.to_string());
            }
            Err(_) => {
                job.status = JobStatus::Error;
                job.error = Some("chat worker panicked".to_string());
            }
        }
        job.updated_at = now_ms();
        persist_job(&final_root, &final_id, job);
    });

    Json(json!({ "jobId": job_id }))
}

async fn chat_job_get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let jobs = state.jobs.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job lock poisoned".to_string(),
        )
    })?;
    let job = jobs
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, format!("job {id}")))?;
    Ok(Json(json!({
        "jobId": id,
        "status": job.status.as_str(),
        "steps": job.steps,
        "outcome": job.outcome,
        "error": job.error,
    })))
}

async fn chat_job_cancel(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let jobs = state.jobs.lock().map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "job lock poisoned".to_string(),
        )
    })?;
    let job = jobs
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, format!("job {id}")))?;
    job.cancel.store(true, Ordering::SeqCst);
    if let Some(job) = jobs.get(&id) {
        persist_job(&state.root, &id, job);
    }
    Ok(Json(json!({ "cancelled": true })))
}

async fn sessions(State(state): State<AppState>) -> Json<Vec<SessionSummary>> {
    Json(list_sessions(&state.root))
}

#[derive(Deserialize)]
struct ApproveRequest {
    prefix: String,
}

async fn session_approve(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<ApproveRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let root = (*state.root).clone();
    let session = id.clone();
    let grants =
        tokio::task::spawn_blocking(move || approve_session(&root, &session, &request.prefix))
            .await
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
            .map_err(chat_error_response)?;
    Ok(Json(json!({ "sessionId": id, "grants": grants })))
}

async fn session_undo(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let root = (*state.root).clone();
    let session = id.clone();
    let restored = tokio::task::spawn_blocking(move || undo_session(&root, &session))
        .await
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .map_err(chat_error_response)?;
    Ok(Json(json!({ "sessionId": id, "restored": restored })))
}

async fn runs(State(state): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let root = state.root.join(".sim_harn").join("runs");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let manifest = entry.path().join("manifest.json");
            let Ok(text) = std::fs::read_to_string(&manifest) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<RunManifest>(&text) else {
                continue;
            };
            let trace = entry.path().join("trace.jsonl");
            out.push(json!({
                "runId": manifest.run_id,
                "task": manifest.task,
                "domain": manifest.domain,
                "split": manifest.split,
                "createdAt": manifest.created_at,
                "traceBytes": std::fs::metadata(&trace).map(|m| m.len()).unwrap_or(0),
            }));
        }
    }
    out.sort_by(|a, b| b["createdAt"].as_i64().cmp(&a["createdAt"].as_i64()));
    Ok(Json(json!(out)))
}

fn run_dir(root: &Path, id: &str) -> PathBuf {
    root.join(".sim_harn").join("runs").join(id)
}

async fn run(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let dir = run_dir(&state.root, &id);
    let text = std::fs::read_to_string(dir.join("manifest.json"))
        .map_err(|_| (StatusCode::NOT_FOUND, format!("run {id}")))?;
    let manifest: RunManifest = serde_json::from_str(&text)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    let trace = std::fs::read_to_string(dir.join("trace.jsonl")).unwrap_or_default();
    let records = trace.lines().count();
    Ok(Json(
        json!({ "manifest": manifest, "traceRecords": records }),
    ))
}

async fn run_trace(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let path = run_dir(&state.root, &id).join("trace.jsonl");
    let text = std::fs::read_to_string(&path)
        .map_err(|_| (StatusCode::NOT_FOUND, format!("trace {id}")))?;
    let capped: String = text.chars().take(1024 * 1024).collect();
    Ok(Json(json!({ "id": id, "text": capped })))
}

async fn evals(State(state): State<AppState>) -> Json<Value> {
    let dir = state.root.join(".sim_harn").join("evals").join("reports");
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(report) = serde_json::from_str::<EvalReport>(&text) else {
                continue;
            };
            out.push(json!({
                "runId": report.run_id,
                "split": report.split,
                "passed": report.passed,
                "total": report.total,
                "score": report.score,
                "createdAt": report.created_at,
            }));
        }
    }
    out.sort_by(|a, b| b["createdAt"].as_i64().cmp(&a["createdAt"].as_i64()));
    Json(json!(out))
}

async fn eval(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<EvalReport>, (StatusCode, String)> {
    let path = state
        .root
        .join(".sim_harn")
        .join("evals")
        .join("reports")
        .join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|_| (StatusCode::NOT_FOUND, format!("eval {id}")))?;
    serde_json::from_str(&text)
        .map(Json)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
}

async fn sim_summary(State(state): State<AppState>) -> Json<Value> {
    let dir = state.root.join(".sim_harn").join("sim");
    let mut records = 0u32;
    let mut problems = 0u32;
    let mut attempts = 0u32;
    let mut accepted = 0u32;
    let mut fixed = 0u32;
    let mut missed = 0u32;
    let mut passed = 0u64;
    let mut total = 0u64;
    let mut latest = 0u64;
    let mut domains = std::collections::BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(record) = serde_json::from_str::<harness_schema::SimRecord>(&text) else {
                continue;
            };
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    latest = latest.max(
                        modified
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|duration| duration.as_millis() as u64)
                            .unwrap_or(0),
                    );
                }
            }
            records += 1;
            problems += record.problems.len() as u32;
            for problem in &record.problems {
                for attempt in &problem.attempts {
                    attempts += 1;
                    fixed += attempt.fixed.len() as u32;
                    missed += attempt.missed.len() as u32;
                    if attempt.accepted {
                        accepted += 1;
                        passed += u64::from(attempt.passed);
                        total += u64::from(attempt.total);
                    }
                    if !attempt.domain.is_empty() {
                        domains.insert(attempt.domain.clone());
                    }
                }
            }
        }
    }
    let accepted_pass_rate = if total == 0 {
        0.0
    } else {
        100.0 * passed as f64 / total as f64
    };
    Json(json!({
        "records": records,
        "problems": problems,
        "attempts": attempts,
        "accepted": accepted,
        "fixed": fixed,
        "missed": missed,
        "acceptedPassRate": accepted_pass_rate,
        "domains": domains,
        "latestMs": latest,
    }))
}

async fn sim(
    State(state): State<AppState>,
    AxumPath(run): AxumPath<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let path = state
        .root
        .join(".sim_harn")
        .join("sim")
        .join(format!("{run}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|_| (StatusCode::NOT_FOUND, format!("sim for {run}")))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    Ok(Json(value))
}

async fn sandbox(State(state): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let root = (*state.root).clone();
    tokio::task::spawn_blocking(move || {
        let sandbox = Sandbox::new(SandboxConfig::new(&root))
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
        Ok(json!({
            "capabilities": sandbox.capabilities(),
            "usageBytes": sandbox.usage_bytes(),
            "snapshots": sandbox.snapshots(),
        }))
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map(Json)
}

#[derive(Deserialize)]
struct ExecRequest {
    command: String,
}

async fn sandbox_exec(
    State(state): State<AppState>,
    Json(request): Json<ExecRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let root = (*state.root).clone();
    let command = request.command;
    tokio::task::spawn_blocking(move || {
        let sandbox = Sandbox::new(SandboxConfig::new(&root))
            .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
        Ok(json!(sandbox.run(&command)))
    })
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map(Json)
}

pub async fn serve(port: u16) -> std::io::Result<()> {
    let root = std::env::current_dir()?;
    let _daemon_lock = lock::daemon_lock(&root)?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await?;
    let addr = listener.local_addr()?;
    println!("sim_harn listening on http://{addr}");
    axum::serve(listener, router(root)).await
}

pub fn serve_blocking(port: u16) -> std::io::Result<()> {
    runtime()?.block_on(serve(port))
}

pub fn desktop_blocking() -> std::io::Result<()> {
    runtime()?.block_on(desktop())
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

async fn desktop() -> std::io::Result<()> {
    let root = std::env::current_dir()?;
    let _daemon_lock = lock::daemon_lock(&root)?;
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}");
    println!("sim_harn desktop: {url}");

    let launched = open_browser(&url);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router(root)).await;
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

enum Launched {
    Tracked(std::process::Child),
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

fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_schema::{schema_document, validate};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("daemon-chat-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn chat_job_records_steps_and_outcome() {
        let root = temp_root("job");
        chat::seed_harness(&root).unwrap();
        let state = AppState {
            root: Arc::new(root.clone()),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            token: Arc::new("test-token".into()),
        };
        let Json(started) = chat_job_start(
            State(state.clone()),
            Json(ChatRequest {
                prompt: "survey the workspace".into(),
                session: None,
                harness: None,
                policy: Some("scripted".into()),
            }),
        )
        .await;
        let job_id = started["jobId"].as_str().unwrap().to_string();
        assert!(job_id.starts_with("job-"));

        let mut last = String::new();
        for _ in 0..500 {
            let Json(view) = chat_job_get(State(state.clone()), AxumPath(job_id.clone()))
                .await
                .unwrap();
            last = view["status"].as_str().unwrap().to_string();
            if last != "running" {
                assert_eq!(last, "done", "{view}");
                assert!(!view["steps"].as_array().unwrap().is_empty(), "{view}");
                assert_eq!(view["outcome"]["status"], "completed", "{view}");
                assert!(view["outcome"]["snapshot"].is_string(), "{view}");
                assert!(view["error"].is_null());
                std::fs::remove_dir_all(root).unwrap();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("job did not finish, last status {last}");
    }

    #[tokio::test]
    async fn unknown_job_cancel_is_not_found() {
        let root = temp_root("job-missing");
        let state = AppState {
            root: Arc::new(root),
            jobs: Arc::new(Mutex::new(HashMap::new())),
            token: Arc::new("test-token".into()),
        };
        let error = chat_job_cancel(State(state), AxumPath("job-missing".into()))
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::NOT_FOUND);
    }

    #[test]
    fn scripted_chat_persists_sessions_and_traces() {
        let root = temp_root("session");
        chat::seed_harness(&root).unwrap();
        let first = chat::chat_scripted(&root, "survey the workspace", None).unwrap();
        assert_eq!(first.status, "completed", "{}", first.reason);
        assert_eq!(first.text.as_deref(), Some("scripted chat turn complete"));
        assert!(first.tool_calls >= 1);
        let session_path = root
            .join(".sim_harn/sessions")
            .join(format!("{}.json", first.session_id));
        assert!(session_path.is_file());

        let second =
            chat::chat_scripted(&root, "survey it again", Some(&first.session_id)).unwrap();
        assert_eq!(second.session_id, first.session_id);
        assert_ne!(second.run_id, first.run_id);

        let sim = harness_sim::load_record(std::path::Path::new(&second.sim_path)).unwrap();
        assert_eq!(sim.problems.len(), 1);
        assert_eq!(sim.problems[0].attempts.len(), 2);
        assert_eq!(sim.problems[0].attempts[0].domain, "interactive");
        assert!(sim.problems[0].attempts[0].total >= 1);

        let session: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&session_path).unwrap()).unwrap();
        let users = session["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["event"]["type"] == "user")
            .count();
        assert_eq!(users, 2, "session must keep both prompts: {session}");

        let schema = schema_document::document("harness/trace-record.schema.json").unwrap();
        let trace = std::fs::read_to_string(
            root.join(".sim_harn/runs")
                .join(second.run_id.as_str())
                .join("trace.jsonl"),
        )
        .unwrap();
        for line in trace.lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            validate(&schema, &value).unwrap_or_else(|errors| panic!("{errors:?}"));
        }
        assert!(root
            .join(".sim_harn/runs")
            .join(first.run_id.as_str())
            .join("manifest.json")
            .is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn running_jobs_are_recovered_as_interrupted() {
        let root = temp_root("job-recover");
        let jobs = root.join(".sim_harn").join("jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        let record = JobRecord {
            status: JobStatus::Running,
            steps: Vec::new(),
            outcome: None,
            error: None,
            created_at: 1,
            updated_at: 1,
        };
        std::fs::write(
            jobs.join("job-1.json"),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        let loaded = load_jobs(&root);
        let job = loaded.get("job-1").expect("job loaded");
        assert_eq!(job.status, JobStatus::Interrupted);
        assert!(job.error.as_deref().unwrap_or("").contains("restarted"));
        let persisted: JobRecord =
            serde_json::from_str(&std::fs::read_to_string(jobs.join("job-1.json")).unwrap())
                .unwrap();
        assert_eq!(persisted.status, JobStatus::Interrupted);
        std::fs::remove_dir_all(root).unwrap();
    }
}
