//! The scripted suite must be deterministic: 8/8 on evolve, and a case with an
//! impossible hidden check must score below 100 and name the failing check.

use std::path::{Path, PathBuf};

use harness_schema::{schema_document, validate, BundleId, EvalReport, RunId};

use crate::case_runner::run_case_with_harness;
use crate::split::{self, SplitName};
use crate::suite::{new_run_id, run_split, run_split_with_harness};
use crate::{eval_case, CasePolicy, ScriptedCases};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn temp_project(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("harness-eval-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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

#[test]
fn scripted_evolve_split_scores_eight_of_eight() {
    let project = temp_project("evolve");
    copy_tree(&repo_root().join("evals"), &project.join("evals"));

    let report = run_split(&project, SplitName::Evolve, &ScriptedCases).unwrap();

    assert_eq!(report.total, 8, "{report:?}");
    assert_eq!(report.passed, 8, "{:?}", report.cases);
    assert_eq!(report.score, 100.0);
    for case in &report.cases {
        assert!(case.passed, "{case:?}");
    }

    let encoded = serde_json::to_value(&report).unwrap();
    let schema = schema_document::document("harness/eval-report.schema.json").unwrap();
    validate(&schema, &encoded).unwrap_or_else(|errors| panic!("{errors:?}"));

    let path = project
        .join(".sim_harn")
        .join("evals")
        .join("reports")
        .join(format!("{}.json", report.run_id));
    let stored: EvalReport =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored.passed, 8);
    std::fs::remove_dir_all(project).unwrap();
}

fn seed_harness(project: &Path) -> PathBuf {
    let id = BundleId::parse("scripted-eval").unwrap();
    harness_artifact::bundle_layout::init_bundle(project, &id, "coding_source").unwrap()
}

#[test]
fn scripted_evolve_split_with_a_bundle_scores_eight_of_eight() {
    let project = temp_project("bundle-evolve");
    copy_tree(&repo_root().join("evals"), &project.join("evals"));
    let harness = seed_harness(&project);

    let report =
        run_split_with_harness(&project, SplitName::Evolve, Some(&harness), &ScriptedCases)
            .unwrap();
    assert_eq!(report.total, 8, "{report:?}");
    assert_eq!(report.passed, 8, "{:?}", report.cases);
    assert_eq!(report.score, 100.0);

    let baseline =
        run_split_with_harness(&project, SplitName::Evolve, None, &ScriptedCases).unwrap();
    assert_eq!(baseline.passed, 8, "{:?}", baseline.cases);
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn bundle_budget_max_turns_one_stops_a_non_finishing_case() {
    let project = temp_project("bundle-budget");
    let harness = seed_harness(&project);
    let bundle_path = harness.join("harness.json");
    let mut bundle: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&bundle_path).unwrap()).unwrap();
    bundle["budget"]["maxTurns"] = serde_json::json!(1);
    std::fs::write(&bundle_path, serde_json::to_vec_pretty(&bundle).unwrap()).unwrap();

    let case = eval_case::load(&repo_root().join("evals/cases/edit_and_verify.json")).unwrap();
    let policy = ScriptedCases.for_case(&case);
    let outcome =
        run_case_with_harness(&project, &case, &new_run_id(), 0, Some(&harness), policy).unwrap();
    assert_eq!(
        outcome.result.turns, 1,
        "bundle cap must stop the scripted case after one turn: {:?}",
        outcome.result
    );
    assert!(!outcome.result.passed, "{:?}", outcome.result);

    let policy = ScriptedCases.for_case(&case);
    let baseline = run_case_with_harness(&project, &case, &new_run_id(), 1, None, policy).unwrap();
    assert!(
        baseline.result.turns > 1,
        "without the bundle the same script runs past one turn: {:?}",
        baseline.result
    );
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn an_impossible_check_fails_and_names_itself() {
    let project = temp_project("impossible");
    let cases = project.join("evals").join("cases");
    let splits = project.join("evals").join("splits");
    std::fs::create_dir_all(&cases).unwrap();
    std::fs::create_dir_all(&splits).unwrap();

    let case = serde_json::json!({
        "v": 1,
        "id": "impossible_contains",
        "name": "Impossible check",
        "tags": ["evolve", "test"],
        "workspace": { "files": [{ "path": "src/lib.rs", "content": "original\n" }] },
        "task": "Write anything you like into src/lib.rs and stop.",
        "checks": [
            {
                "id": "never_matches",
                "kind": "fileContains",
                "spec": { "path": "src/lib.rs", "needle": "never-present" }
            },
            { "id": "completed", "kind": "status", "spec": { "status": "completed" } }
        ],
        "maxTurns": 4
    });
    std::fs::write(
        cases.join("impossible_contains.json"),
        serde_json::to_vec_pretty(&case).unwrap(),
    )
    .unwrap();
    std::fs::write(
        splits.join("evolve.json"),
        br#"{ "v": 1, "cases": ["impossible_contains"] }"#,
    )
    .unwrap();

    let report = run_split(&project, SplitName::Evolve, &ScriptedCases).unwrap();
    assert_eq!(report.total, 1);
    assert_eq!(report.passed, 0);
    assert_eq!(report.score, 0.0);
    assert!(!report.cases[0].passed);
    let failed: Vec<&str> = report.cases[0]
        .checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| check.id.as_str())
        .collect();
    assert_eq!(failed, vec!["never_matches"]);
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn splits_are_disjoint_and_every_case_loads() {
    let root = repo_root();
    let evolve = split::load(&root, SplitName::Evolve).unwrap();
    let heldout = split::load(&root, SplitName::HeldOut).unwrap();
    assert_eq!(evolve.len(), 8);
    assert_eq!(heldout.len(), 2);
    for id in &heldout {
        assert!(!evolve.contains(id), "{id} is in both splits");
    }
    for id in evolve.iter().chain(heldout.iter()) {
        let path = root.join("evals").join("cases").join(format!("{id}.json"));
        let case = crate::eval_case::load(&path).unwrap();
        assert_eq!(case.id, *id);
        assert!(!case.checks.is_empty());
    }
    let _ = RunId::parse("run-1700000000000-a1b2c3").unwrap();
}
