//! End-to-end proof: the CLI and the library layers compose on a temp project.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use harness_protocol::ToolClient;
use harness_schema::{
    schema_document, validate, CaseId, EditOp, FileEdit, PolicyRef, ProblemId, RunId, SimRecord,
    TraceRecord,
};
use harness_sim::proposer::Feedback;
use harness_sim::{
    run_round, Candidate, EvalSuiteEvaluator, Evaluator, RoundConfig, RoundError, RoundEval,
    RuleSelector, ScriptedProposer,
};

fn temp_project(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("sim-harn-e2e-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn sim(path: &Path) -> SimRecord {
    harness_sim::load_record(path).expect("sim record loads")
}

fn assert_sim_schema(path: &Path) {
    let value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let schema = schema_document::document("harness/sim-record.schema.json").unwrap();
    validate(&schema, &value).unwrap_or_else(|errors| panic!("{errors:?}"));
}

fn assert_trace(path: &Path) {
    let text = std::fs::read_to_string(path).unwrap();
    let schema = schema_document::document("harness/trace-record.schema.json").unwrap();
    let mut steps = Vec::new();
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        validate(&schema, &value).unwrap_or_else(|errors| panic!("{errors:?}"));
        let record: TraceRecord = serde_json::from_value(value.clone()).unwrap();
        let encoded = serde_json::to_value(&record).unwrap();
        validate(&schema, &encoded).unwrap();
        steps.push(value["step"].as_u64().unwrap());
    }
    assert!(steps.windows(2).all(|pair| pair[0] <= pair[1]), "{steps:?}");
}

struct FixedEvaluator {
    passed: Vec<CaseId>,
}

impl Evaluator for FixedEvaluator {
    fn evaluate(&self, _harness: &Path, _config: &RoundConfig) -> Result<RoundEval, RoundError> {
        Ok(RoundEval {
            score: 100.0,
            passed: self.passed.len() as u32,
            total: self.passed.len() as u32,
            report_path: PathBuf::from("/tmp/e2e-fixed-report.json"),
            created_at: harness_sim::round::now_ms(),
            passed_cases: self.passed.clone(),
            failed_cases: Vec::new(),
        })
    }
}

fn candidate(name: &str, id: Option<&str>, cited: &str) -> Candidate {
    Candidate {
        cited_problem_id: Some(ProblemId::parse(cited).unwrap()),
        new_problem_id: id.map(|id| ProblemId::parse(id).unwrap()),
        new_problem_name: name.into(),
        rationale: format!("edit for {name}"),
        diffs: vec![FileEdit {
            path: "prompts/system.md".into(),
            op: EditOp::Update,
            content: Some(format!("system instructions for {name}\n")),
        }],
        predicted_fixes: vec![CaseId::parse("edit_and_verify").unwrap()],
        expected_score_delta: 1.0,
    }
}

fn round_config(
    project: &Path,
    run_id: &RunId,
    round: u32,
    sim_path: PathBuf,
    domain: &str,
) -> RoundConfig {
    RoundConfig {
        project_root: project.to_path_buf(),
        run_id: run_id.clone(),
        round,
        base_harness: project.join("harness/coding-default"),
        sim_path,
        domain: domain.into(),
        benchmark: "local_coding_v1".into(),
        policy: PolicyRef {
            provider: "scripted".into(),
            model: "scripted".into(),
        },
        feedback: Feedback {
            failing: Vec::new(),
            passed: vec![CaseId::parse("edit_and_verify").unwrap()],
            score: 90.0,
            notes: String::new(),
            failures: Vec::new(),
        },
        baseline_score: 90.0,
        history: Vec::new(),
        k: 1,
    }
}

#[test]
fn the_layers_compose_end_to_end() {
    let project = temp_project("main");
    copy_tree(&repo_root().join("evals"), &project.join("evals"));
    let bin = env!("CARGO_BIN_EXE_sim_harn");

    // 1. init
    let output = Command::new(bin)
        .current_dir(&project)
        .args([
            "init",
            "--id",
            "coding-default",
            "--domain",
            "coding_source",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let harness = project.join("harness/coding-default");
    for file in ["harness.json", "prompts/system.md", "prompts/task.md"] {
        assert!(harness.join(file).is_file(), "missing {file}");
    }
    let digest = harness_artifact::digest_bundle(&harness).unwrap();
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(printed.contains(digest.as_str()), "{printed}");

    // 1b. improve refuses to fit the verifier; no provider is needed.
    let output = Command::new(bin)
        .current_dir(&project)
        .args([
            "improve",
            "--harness",
            "harness/coding-default",
            "--split",
            "heldOut",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("heldOut is the verifier"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // 2. two scripted runs with schema-valid, monotone traces
    let mut run_ids = Vec::new();
    for _ in 0..2 {
        let output = Command::new(bin)
            .current_dir(&project)
            .args([
                "run",
                "--task",
                "survey the workspace",
                "--harness",
                "harness/coding-default",
                "--policy",
                "scripted",
                "--split",
                "none",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let run_id = stdout.split_whitespace().next().unwrap().to_string();
        assert!(stdout.contains("status=completed"), "{stdout}");
        assert_trace(
            &project
                .join(".sim_harn/runs")
                .join(&run_id)
                .join("trace.jsonl"),
        );
        run_ids.push(run_id);
    }
    assert_ne!(run_ids[0], run_ids[1]);

    // 3. eval evolve
    let output = Command::new(bin)
        .current_dir(&project)
        .args(["eval", "--split", "evolve"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("8/8  score 100.00"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    // 4. two real scripted rounds: ledger P1 with two attempts, manifest first
    let run_id = harness_eval::suite::new_run_id();
    let sim_path = harness_sim::sim_path_for(&project, &run_id);
    let evaluator = EvalSuiteEvaluator {
        split: harness_eval::SplitName::Evolve,
    };
    let first = run_round(
        &round_config(&project, &run_id, 1, sim_path.clone(), "coding_source"),
        &ScriptedProposer::new(vec![candidate("premature completion", None, "P1")]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap();
    assert_eq!(first.selected, Some(0));
    let manifest_path = project
        .join(".sim_harn/runs")
        .join(run_id.as_str())
        .join("rounds/1/candidates/0/edit-manifest.json");
    assert!(manifest_path.is_file());
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&first.eval_reports[0]).unwrap()).unwrap();
    assert!(
        manifest["createdAt"].as_i64().unwrap() <= report["createdAt"].as_i64().unwrap(),
        "manifest must precede evaluation"
    );

    let second = run_round(
        &round_config(&project, &run_id, 2, sim_path.clone(), "coding_source"),
        &ScriptedProposer::new(vec![candidate("premature completion", None, "P1")]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap();
    assert_eq!(second.selected, Some(0));
    let record = sim(&sim_path);
    assert_eq!(record.problems.len(), 1);
    assert_eq!(record.problems[0].id.as_str(), "P1");
    assert_eq!(record.problems[0].attempts.len(), 2);

    // 5. whitespace variant merges, a genuinely new name mints P2
    let fake = FixedEvaluator {
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    run_round(
        &round_config(&project, &run_id, 3, sim_path.clone(), "coding_source"),
        &ScriptedProposer::new(vec![candidate("  premature completion ", None, "P1")]),
        &RuleSelector,
        &fake,
    )
    .unwrap();
    let record = sim(&sim_path);
    assert_eq!(record.problems[0].attempts.len(), 3);
    assert!(record.aliases.is_empty());

    run_round(
        &round_config(&project, &run_id, 4, sim_path.clone(), "coding_source"),
        &ScriptedProposer::new(vec![candidate("late verification", None, "P1")]),
        &RuleSelector,
        &fake,
    )
    .unwrap();
    let record = sim(&sim_path);
    assert_eq!(record.problems.len(), 2);
    assert!(record.aliases.is_empty());
    assert_sim_schema(&sim_path);

    // 6. alias fixture: an explicit P7 with P1's text becomes an alias
    let alias_sim = project.join(".sim_harn/sim/alias.json");
    let alias_run = harness_eval::suite::new_run_id();
    run_round(
        &round_config(&project, &alias_run, 1, alias_sim.clone(), "coding_source"),
        &ScriptedProposer::new(vec![candidate("premature completion", None, "P1")]),
        &RuleSelector,
        &fake,
    )
    .unwrap();
    run_round(
        &round_config(&project, &alias_run, 2, alias_sim.clone(), "coding_source"),
        &ScriptedProposer::new(vec![candidate("premature completion", Some("P7"), "P1")]),
        &RuleSelector,
        &fake,
    )
    .unwrap();
    let record = sim(&alias_sim);
    assert_eq!(record.problems.len(), 1);
    assert!(record
        .problems
        .iter()
        .all(|problem| problem.id.as_str() != "P7"));
    assert_eq!(
        record
            .aliases
            .get(&ProblemId::parse("P7").unwrap())
            .unwrap()
            .as_str(),
        "P1"
    );

    // 7. continue from the source run, then append a target attempt to P1
    let source_run = RunId::parse(&run_id.to_string()).unwrap();
    let output = Command::new(bin)
        .current_dir(&project)
        .args([
            "sim",
            "continue",
            "--from",
            source_run.as_str(),
            "--harness",
            "harness/coding-default",
            "--domain",
            "coding_target",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let target_run = RunId::parse(stdout.split_whitespace().next().unwrap()).unwrap();
    let target_path = project
        .join(".sim_harn/sim")
        .join(format!("{target_run}.json"));
    let carried = sim(&target_path);
    let provenance = carried.carried_from.as_ref().expect("carriedFrom");
    assert_eq!(provenance.arm, source_run);
    assert_eq!(provenance.into, target_run);
    assert_eq!(
        carried
            .problems
            .iter()
            .find(|problem| problem.id.as_str() == "P1")
            .unwrap()
            .attempts
            .len(),
        3
    );

    run_round(
        &round_config(
            &project,
            &target_run,
            1,
            target_path.clone(),
            "coding_target",
        ),
        &ScriptedProposer::new(vec![candidate("premature completion", None, "P1")]),
        &RuleSelector,
        &fake,
    )
    .unwrap();
    let target = sim(&target_path);
    let p1 = target
        .problems
        .iter()
        .find(|problem| problem.id.as_str() == "P1")
        .unwrap();
    let appended = p1.attempts.last().unwrap();
    assert_eq!(p1.attempts.len(), 4);
    assert_eq!(appended.domain, "coding_target");
    assert_eq!(appended.provenance.domain, "coding_target");
    assert_sim_schema(&target_path);

    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn cli_tool_serve_speaks_hmp_on_stdio() {
    let mut client = ToolClient::spawn(
        env!("CARGO_BIN_EXE_sim_harn"),
        &[
            "tool-serve".to_string(),
            "--provider".to_string(),
            "echo".to_string(),
        ],
        &[],
    )
    .expect("spawn sim_harn tool-serve");
    let info = client.initialize().expect("initialize");
    assert_eq!(info.extension, "hmp/1.0");
    assert_eq!(client.list_tools().expect("list").tools.len(), 2);
    let result = client
        .call(
            "echo",
            serde_json::json!({ "text": "from the child" }),
            None,
            Duration::from_secs(5),
        )
        .expect("call");
    assert!(!result.is_error);
    assert!(matches!(
        &result.content[0],
        harness_schema::ContentBlock::Text { text } if text == "from the child"
    ));
}

#[test]
fn scripted_run_reports_completed() {
    // A second, narrower check keeps the status assertion honest if the e2e
    // above is filtered out.
    let project = temp_project("status");
    let bin = env!("CARGO_BIN_EXE_sim_harn");
    let output = Command::new(bin)
        .current_dir(&project)
        .args(["init"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = Command::new(bin)
        .current_dir(&project)
        .args([
            "run",
            "--task",
            "survey",
            "--harness",
            "harness/coding-default",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let run_id = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            project
                .join(".sim_harn/runs")
                .join(run_id)
                .join("report.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(report["status"], "completed");
    std::fs::remove_dir_all(project).unwrap();
}
