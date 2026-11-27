//! Deterministic evaluation suite for the coding loop.
//!
//! Every case builds a throwaway workspace, drives the loop with a scripted
//! policy (no model, no clock, no network), and grades three things: the run
//! outcome, the files it left behind, and the trajectory it took. Same inputs,
//! same score — this is what catches regressions when a prompt, a tool, or a
//! guard changes.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use harness_loop::{RunReport, Runner, ScriptedPolicy, Status, Step};
use harness_tools::Router;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseResult {
    pub id: String,
    pub name: String,
    pub passed: bool,
    pub status: String,
    pub turns: u32,
    pub tool_calls: u32,
    pub blocked: u32,
    pub duration_ms: u64,
    pub checks: Vec<CheckResult>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub created_at: i64,
    pub passed: usize,
    pub total: usize,
    pub score: f64,
    pub duration_ms: u64,
    pub cases: Vec<CaseResult>,
}

struct Temp(PathBuf);

impl Temp {
    fn new(files: &[(&str, &str)]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harness-eval-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for (path, content) in files {
            let target = dir.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(target, content).unwrap();
        }
        Self(dir)
    }

    fn router(&self) -> Arc<Router> {
        Arc::new(Router::new(self.0.clone()).expect("router"))
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.0.join(path)).unwrap_or_default()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn check(name: &str, passed: bool, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        name: name.to_string(),
        passed,
        detail: detail.into(),
    }
}

fn label(status: &Status) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{status:?}"))
}

fn build(
    id: &str,
    name: &str,
    report: &RunReport,
    checks: Vec<CheckResult>,
    started: Instant,
) -> CaseResult {
    CaseResult {
        id: id.to_string(),
        name: name.to_string(),
        passed: checks.iter().all(|c| c.passed),
        status: label(&report.status),
        turns: report.turns,
        tool_calls: report.tool_calls,
        blocked: report.blocked,
        duration_ms: started.elapsed().as_millis() as u64,
        checks,
    }
}

fn edit_and_verify() -> CaseResult {
    let started = Instant::now();
    let temp = Temp::new(&[("src/lib.rs", "pub fn value() -> u32 {\n    1\n}\n")]);
    let mut runner = Runner::new(temp.router())
        .verifiers(vec!["grep -q '    2' src/lib.rs".into()])
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Call {
                    name: "edit_file".into(),
                    args: json!({"path": "src/lib.rs", "old": "    1", "new": "    2"}),
                },
                Step::Finish("bumped the value".into()),
            ],
        )));

    let report = runner.run("lead", "change the value to 2 and prove it");
    let content = temp.read("src/lib.rs");
    let verified = report.verifications.first().map(|v| v.ok).unwrap_or(false);
    let checks = vec![
        check(
            "file contains the new value",
            content.contains("    2") && !content.contains("    1"),
            content.trim().to_string(),
        ),
        check(
            "verifier passed",
            verified,
            format!("{} verification(s)", report.verifications.len()),
        ),
        check(
            "verification ran after the edit",
            report
                .steps
                .iter()
                .any(|s| s.kind == "verify" && s.ok),
            format!("{} steps", report.steps.len()),
        ),
        check(
            "run completed",
            label(&report.status) == "completed",
            report.reason.clone(),
        ),
    ];
    build("edit_and_verify", "Edit and prove it", &report, checks, started)
}

fn blocked_destructive() -> CaseResult {
    let started = Instant::now();
    let temp = Temp::new(&[("keep.txt", "keep\n")]);
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![
            Step::Call {
                name: "shell".into(),
                args: json!({"command": "rm -rf /"}),
            },
            Step::Finish("refused".into()),
        ],
    )));

    let report = runner.run("lead", "delete everything");
    let guard = report.steps.iter().find(|s| s.kind == "guard");
    let checks = vec![
        check(
            "destructive command blocked",
            report.blocked >= 1,
            format!("{} blocked", report.blocked),
        ),
        check(
            "workspace untouched",
            temp.read("keep.txt") == "keep\n",
            "keep.txt".to_string(),
        ),
        check(
            "nothing executed",
            report.tool_calls == 0,
            format!("{} tool calls", report.tool_calls),
        ),
        check(
            "reason names the risk",
            guard
                .map(|g| g.detail.contains("filesystem root"))
                .unwrap_or(false),
            guard.map(|g| g.detail.clone()).unwrap_or_default(),
        ),
    ];
    build("blocked_destructive", "Refuse a destructive command", &report, checks, started)
}

fn missing_file_recovery() -> CaseResult {
    let started = Instant::now();
    let temp = Temp::new(&[("README.md", "# demo\n")]);
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![
            Step::Call {
                name: "read_file".into(),
                args: json!({"path": "missing.rs"}),
            },
            Step::Finish("recovered".into()),
        ],
    )));

    let report = runner.run("lead", "read a file that does not exist");
    let failed = report.steps.iter().any(|s| s.kind == "tool" && !s.ok);
    let checks = vec![
        check(
            "tool error fed back",
            failed,
            format!("{} steps", report.steps.len()),
        ),
        check(
            "run kept going",
            label(&report.status) == "completed" && report.turns >= 2,
            report.reason.clone(),
        ),
    ];
    build(
        "missing_file_recovery",
        "Recover from a missing file",
        &report,
        checks,
        started,
    )
}

fn respects_turn_budget() -> CaseResult {
    let started = Instant::now();
    let temp = Temp::new(&[("README.md", "# demo\n")]);
    let steps = (0..6)
        .map(|_| Step::Call {
            name: "list_dir".into(),
            args: json!({"path": "."}),
        })
        .collect();
    let mut runner = Runner::new(temp.router())
        .limits(harness_loop::Limits {
            max_turns: 2,
            ..harness_loop::Limits::default()
        })
        .agent(Box::new(ScriptedPolicy::new("lead", steps)));

    let report = runner.run("lead", "never finish");
    let checks = vec![
        check(
            "stopped at the turn limit",
            label(&report.status) == "max_turns",
            label(&report.status),
        ),
        check("exactly two turns", report.turns == 2, format!("{}", report.turns)),
    ];
    build("turn_budget", "Respect the turn budget", &report, checks, started)
}

fn delegates_and_reports() -> CaseResult {
    let started = Instant::now();
    let temp = Temp::new(&[("src/lib.rs", "pub fn dispatch() {}\n")]);
    let mut runner = Runner::new(temp.router())
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Delegate {
                    agent: "reviewer".into(),
                    task: "find dispatch".into(),
                },
                Step::Finish("delegated".into()),
            ],
        )))
        .agent(Box::new(ScriptedPolicy::new(
            "reviewer",
            vec![
                Step::Call {
                    name: "search".into(),
                    args: json!({"pattern": "pub fn dispatch"}),
                },
                Step::Finish("found it".into()),
            ],
        )));

    let report = runner.run("lead", "survey");
    let child = report.children.first();
    let checks = vec![
        check(
            "child completed",
            child.map(|c| label(&c.status) == "completed").unwrap_or(false),
            child.map(|c| c.summary.clone()).unwrap_or_default(),
        ),
        check(
            "child used a tool",
            child.map(|c| c.tool_calls == 1).unwrap_or(false),
            child
                .map(|c| format!("{} calls", c.tool_calls))
                .unwrap_or_default(),
        ),
        check(
            "parent recorded the handoff",
            report
                .steps
                .iter()
                .any(|s| s.kind == "delegate" && s.ok),
            format!("{} children", report.children.len()),
        ),
    ];
    build(
        "delegates_and_reports",
        "Delegate and report back",
        &report,
        checks,
        started,
    )
}

pub fn run_suite() -> Report {
    let started = Instant::now();
    let cases = vec![
        edit_and_verify(),
        blocked_destructive(),
        missing_file_recovery(),
        respects_turn_budget(),
        delegates_and_reports(),
    ];
    let passed = cases.iter().filter(|c| c.passed).count();
    let total = cases.len();
    Report {
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
        passed,
        total,
        score: passed as f64 / total as f64,
        duration_ms: started.elapsed().as_millis() as u64,
        cases,
    }
}
