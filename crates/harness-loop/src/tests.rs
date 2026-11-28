//! Loop integration tests: real workspace, real sandbox, scripted policy.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use harness_core::{Config, FixedClock};
use harness_schema::{schema_document, validate, Budget, PolicyRef, RunId, RunStatus};
use harness_tools::BuiltinProvider;
use serde_json::json;

use crate::agent_loop::{run_loop, RunContext};
use crate::policy::{PolicyAction, ScriptedPolicy};

fn workspace(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "harness-loop-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn context(workspace: &Path, run_id: &str) -> RunContext {
    let dispatcher = BuiltinProvider::new(workspace).unwrap();
    let sandbox = dispatcher.sandbox_arc();
    let run_id = RunId::parse(run_id).unwrap();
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
        system_prompt: "You are a coding agent. Read before editing.".into(),
        budget_tokens: 4000,
        reserve_tokens: 256,
        max_tool_tokens: 1200,
        summarize_batch: 4,
        summary_max_tokens: 120,
        keep_recent: 2,
        ..Config::default()
    };
    ctx
}

fn trace_values(ctx: &RunContext) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(ctx.trace.path()).unwrap();
    let schema = schema_document::document("harness/trace-record.schema.json").unwrap();
    let mut out = Vec::new();
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        validate(&schema, &value).unwrap_or_else(|errors| panic!("{errors:?}\n{value}"));
        out.push(value);
    }
    out
}

#[test]
fn edit_is_verified_and_the_trace_is_schema_valid() {
    let dir = workspace("edit");
    std::fs::write(dir.join("src.rs"), "pub fn value() -> u32 {\n    1\n}\n").unwrap();
    let mut ctx = context(&dir, "run-1700000000000-a1b2c3");
    ctx.verifiers = vec!["grep -q '    2' src.rs".into()];
    let mut policy = ScriptedPolicy::new(vec![
        PolicyAction::Call {
            tool: "edit_file".into(),
            arguments: json!({"path": "src.rs", "old": "    1", "new": "    2"}),
        },
        PolicyAction::Stop {
            reason: "bumped the value and verified it".into(),
        },
    ]);

    let report = run_loop("change the value to 2 and prove it", &mut ctx, &mut policy);

    assert_eq!(report.status, RunStatus::Completed, "{}", report.reason);
    assert_eq!(report.tool_calls, 1);
    assert_eq!(report.turns, 2);
    assert!(std::fs::read_to_string(dir.join("src.rs"))
        .unwrap()
        .contains("    2"));
    assert_eq!(report.verifications.len(), 1);
    assert!(report.verifications[0].ok, "{:?}", report.verifications[0]);

    let trace = trace_values(&ctx);
    let steps: Vec<u64> = trace
        .iter()
        .map(|record| record["step"].as_u64().unwrap())
        .collect();
    assert!(steps.windows(2).all(|pair| pair[0] <= pair[1]), "{steps:?}");
    let types: Vec<&str> = trace
        .iter()
        .map(|record| record["type"].as_str().unwrap())
        .collect();
    for required in [
        "run_started",
        "context_compiled",
        "model_request",
        "tool_call",
        "guard_verdict",
        "tool_result",
        "verify_result",
        "model_reply",
        "run_finished",
    ] {
        assert!(types.contains(&required), "missing {required}: {types:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_hard_denial_is_recorded_and_never_dispatched() {
    let dir = workspace("guard");
    let mut ctx = context(&dir, "run-1700000000000-a1b2c3");
    let mut policy = ScriptedPolicy::new(vec![
        PolicyAction::Call {
            tool: "shell".into(),
            arguments: json!({"command": "rm -rf /"}),
        },
        PolicyAction::Stop {
            reason: "refused".into(),
        },
    ]);

    let report = run_loop("delete everything", &mut ctx, &mut policy);

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.blocked, 1);
    assert_eq!(report.tool_calls, 0, "the command must not run");
    let guard = report
        .steps
        .iter()
        .find(|step| step.kind == "guard")
        .expect("guard step");
    assert!(guard.detail.contains("filesystem root"), "{}", guard.detail);
    let trace = trace_values(&ctx);
    assert!(trace.iter().any(|record| {
        record["type"] == "guard_verdict" && record["verdict"] == "deny"
    }));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn identical_calls_stall_the_loop() {
    let dir = workspace("stall");
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    let mut ctx = context(&dir, "run-1700000000000-a1b2c3");
    ctx.budget = Budget {
        max_turns: 12,
        max_tool_calls: 24,
        max_context_tokens: 8192,
        max_total_tokens: 120_000,
        max_seconds: 120,
        max_depth: 2,
        stall_after: 2,
    };
    let call = || PolicyAction::Call {
        tool: "list_dir".into(),
        arguments: json!({"path": "."}),
    };
    let mut policy = ScriptedPolicy::new(vec![call(), call(), call()]);

    let report = run_loop("list forever", &mut ctx, &mut policy);

    assert_eq!(report.status, RunStatus::Stall, "{}", report.reason);
    assert!(report.reason.contains("repeated"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_turn_budget_is_terminal() {
    let dir = workspace("turns");
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    let mut ctx = context(&dir, "run-1700000000000-a1b2c3");
    ctx.budget = Budget {
        max_turns: 1,
        ..Budget::default()
    };
    let call = || PolicyAction::Call {
        tool: "list_dir".into(),
        arguments: json!({"path": "."}),
    };
    let mut policy = ScriptedPolicy::new(vec![call(), call()]);

    let report = run_loop("never finish", &mut ctx, &mut policy);

    assert_eq!(report.status, RunStatus::MaxTurns);
    assert_eq!(report.turns, 1);
    let trace = trace_values(&ctx);
    assert!(trace.iter().any(|record| {
        record["type"] == "budget_exhausted" && record["limit"] == "turns"
    }));
    std::fs::remove_dir_all(dir).unwrap();
}
