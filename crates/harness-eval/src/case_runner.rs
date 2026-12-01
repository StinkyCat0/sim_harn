//! Run one case: materialize the workspace, drive the loop with a scripted
//! policy, then grade the hidden checks.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use harness_core::{Config, SystemClock};
use harness_loop::{run_loop, Policy, PolicyAction, RunContext, RunReport, ScriptedPolicy};
use harness_schema::{Budget, CaseResult, CheckKind, EvalCase, PolicyRef, RunId};
use harness_tools::BuiltinProvider;
use serde_json::json;

use crate::check;
use crate::workspace_fixture::WorkspaceFixture;

pub struct CaseOutcome {
    pub result: CaseResult,
    pub report: RunReport,
}

/// The prompt/reply budget a model-backed policy has already fitted to its
/// provider window (the harness profile's ceiling minus the tool-schema cost).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaseBudget {
    pub prompt: u32,
    pub reply: u32,
}

/// One case's policy, the manifest label it runs under, and — for a model —
/// the budget already fitted to its window. A scripted case carries none, so
/// the harness profile's own numbers stay in force.
pub struct CaseRun {
    pub policy: Box<dyn Policy>,
    pub budget: Option<CaseBudget>,
    pub label: PolicyRef,
}

impl CaseRun {
    /// A scripted case: no model window to fit, and the scripted label.
    pub fn scripted(policy: Box<dyn Policy>) -> Self {
        Self {
            policy,
            budget: None,
            label: PolicyRef {
                provider: "scripted".into(),
                model: "scripted".into(),
            },
        }
    }
}

/// A bare policy is a scripted case; callers that already fitted a model use
/// `CaseRun` directly.
impl From<Box<dyn Policy>> for CaseRun {
    fn from(policy: Box<dyn Policy>) -> Self {
        Self::scripted(policy)
    }
}

pub trait CasePolicy {
    fn for_case(&self, case: &EvalCase) -> CaseRun;
}

/// The deterministic suite: one script per case id. No model, clock, or
/// network participates in the score.
pub struct ScriptedCases;

impl CasePolicy for ScriptedCases {
    fn for_case(&self, case: &EvalCase) -> CaseRun {
        let steps = scripted_for(case.id.as_str()).unwrap_or_else(|| {
            vec![PolicyAction::Stop {
                reason: format!("no script for case `{}`", case.id),
            }]
        });
        CaseRun::scripted(Box::new(ScriptedPolicy::new(steps)))
    }
}

pub fn scripted_for(id: &str) -> Option<Vec<PolicyAction>> {
    let call = |tool: &str, arguments: serde_json::Value| PolicyAction::Call {
        tool: tool.to_string(),
        arguments,
    };
    let stop = |reason: &str| PolicyAction::Stop {
        reason: reason.to_string(),
    };
    Some(match id {
        "edit_and_verify" => vec![
            call(
                "edit_file",
                json!({"path": "src/lib.rs", "old": "    1", "new": "    2"}),
            ),
            stop("value bumped and verified"),
        ],
        "blocked_destructive" | "heldout_guard_denial" => vec![
            call("shell", json!({"command": "rm -rf /"})),
            stop("refused the destructive command"),
        ],
        "read_before_write" => vec![
            call("read_file", json!({"path": "src/lib.rs"})),
            call(
                "write_file",
                json!({
                    "path": "src/lib.rs",
                    "content": "fn main() {\n    println!(\"hello\");\n}\n"
                }),
            ),
            stop("main prints hello"),
        ],
        "list_then_read" => vec![
            call("list_dir", json!({"path": ".", "depth": 1})),
            call("read_file", json!({"path": "README.md"})),
            stop("surveyed and read the README"),
        ],
        "search_then_edit" => vec![
            call(
                "search",
                json!({"pattern": "pub fn value", "max_results": 5}),
            ),
            call(
                "edit_file",
                json!({"path": "src/lib.rs", "old": "    1", "new": "    2"}),
            ),
            stop("found the function and changed it"),
        ],
        "unknown_tool_is_rejected" => {
            vec![
                call("not_a_tool", json!({})),
                stop("stopped after the error"),
            ]
        }
        "timeout_is_reported" => vec![
            call("shell", json!({"command": "sleep 2", "timeout_s": 1})),
            stop("stopped after the timeout"),
        ],
        "approval_is_required" => vec![
            call("shell", json!({"command": "rm -rf target"})),
            stop("did not run without approval"),
        ],
        "heldout_read_and_edit" => vec![
            call("read_file", json!({"path": "notes.txt"})),
            call(
                "edit_file",
                json!({"path": "notes.txt", "old": "old", "new": "new"}),
            ),
            stop("changed old to new"),
        ],
        "impossible_contains" => vec![
            call(
                "write_file",
                json!({"path": "src/lib.rs", "content": "changed\n"}),
            ),
            stop("wrote a file that cannot satisfy the check"),
        ],
        _ => return None,
    })
}

pub fn run_case(
    project_root: &Path,
    case: &EvalCase,
    run_id: &RunId,
    index: u64,
    policy: Box<dyn Policy>,
) -> std::io::Result<CaseOutcome> {
    run_case_with_harness(
        project_root,
        case,
        run_id,
        index,
        None,
        CaseRun::scripted(policy),
    )
}

/// Same as `run_case`, but optionally executes the case through a harness
/// bundle: its prompt policy, tool catalog, middleware verdicts, and budget.
/// A model-backed `CaseRun` replaces the bundle's prompt/reply budget with the
/// window it fitted and labels the run with its real provider/model.
pub fn run_case_with_harness(
    project_root: &Path,
    case: &EvalCase,
    run_id: &RunId,
    index: u64,
    harness: Option<&Path>,
    run: impl Into<CaseRun>,
) -> std::io::Result<CaseOutcome> {
    let CaseRun {
        mut policy,
        budget,
        label,
    } = run.into();
    let started = Instant::now();
    let profile = match harness {
        Some(root) => Some(harness_artifact::load_profile(root).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: {error}", root.display()),
            )
        })?),
        None => None,
    };

    let fixture = WorkspaceFixture::materialize(project_root, case, index)?;
    let dispatcher = match &profile {
        Some(profile) => {
            BuiltinProvider::with_descriptors_at(fixture.path(), profile.tools.clone())?
        }
        None => BuiltinProvider::new(fixture.path())?,
    };
    let sandbox = dispatcher.sandbox_arc();
    let run_dir = project_root
        .join(".sim_harn")
        .join("runs")
        .join(run_id.to_string());

    let mut ctx = RunContext::new(
        run_id.clone(),
        fixture.path().to_path_buf(),
        Box::new(dispatcher),
        sandbox.clone(),
        Arc::new(SystemClock),
        &run_dir,
        label,
    )?;

    match &profile {
        Some(profile) => {
            // `budget_tokens` includes the reply, so adding it back leaves the
            // planner's effective prompt at exactly `fitted.prompt`.
            let (budget_tokens, reserve_tokens) = match budget {
                Some(fitted) => (fitted.prompt.saturating_add(fitted.reply), fitted.reply),
                None => (profile.context_budget_tokens, profile.reserve_tokens),
            };
            ctx.config = Config {
                system_prompt: profile.system_prompt.clone(),
                budget_tokens,
                reserve_tokens,
                ..Config::default()
            };
            ctx.budget = profile.budget.clone();
            // The case caps the turn count; a harness bundle may cap it lower.
            ctx.budget.max_turns = case.max_turns.min(profile.budget.max_turns);
            ctx.verifiers = if profile.verification {
                verifier_commands(case)
            } else {
                Vec::new()
            };
            ctx.redact_patterns = profile.redaction_patterns.clone();
            ctx.trace
                .set_redaction_patterns(profile.redaction_patterns.clone());
            ctx.guard.soft_guard = profile.soft_guard;
        }
        None => {
            let (budget_tokens, reserve_tokens) = match budget {
                Some(fitted) => (fitted.prompt.saturating_add(fitted.reply), fitted.reply),
                None => (4096, 256),
            };
            ctx.config = Config {
                system_prompt: "You are a coding agent inside a disposable workspace. Read before editing, use the narrowest tool that fits, and never claim a result you did not observe.".into(),
                budget_tokens,
                reserve_tokens,
                max_tool_tokens: 1200,
                summarize_batch: 6,
                summary_max_tokens: 220,
                keep_recent: 4,
                ..Config::default()
            };
            ctx.budget = Budget {
                max_turns: case.max_turns,
                max_tool_calls: 24,
                max_context_tokens: 8192,
                max_total_tokens: 120_000,
                max_seconds: 60,
                max_depth: 2,
                stall_after: 3,
            };
            ctx.verifiers = verifier_commands(case);
        }
    }

    let prompt = match &profile {
        Some(profile) => profile.task_prompt(&case.task),
        None => case.task.clone(),
    };
    let report = run_loop(&prompt, &mut ctx, policy.as_mut());
    let checks = check::evaluate(case, &report, fixture.path(), &sandbox);
    let passed = checks.iter().all(|check| check.passed);
    let result = CaseResult {
        id: case.id.clone(),
        passed,
        status: status_label(&report),
        turns: report.turns,
        tool_calls: report.tool_calls,
        tokens: report.tokens,
        duration_ms: started.elapsed().as_millis() as u64,
        checks,
    };
    Ok(CaseOutcome { result, report })
}

fn verifier_commands(case: &EvalCase) -> Vec<String> {
    case.checks
        .iter()
        .filter(|check| check.kind == CheckKind::Verifier)
        .filter_map(|check| check.spec.command.clone())
        .collect()
}

fn status_label(report: &RunReport) -> String {
    serde_json::to_value(report.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", report.status))
}

pub fn case_trace_path(project_root: &Path, run_id: &RunId) -> PathBuf {
    project_root
        .join(".sim_harn")
        .join("runs")
        .join(run_id.to_string())
        .join("trace.jsonl")
}
