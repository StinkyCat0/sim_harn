//! SIM round tests with a fixed evaluator: ordering, merge, alias, carry-over.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use harness_schema::{
    Attempt, AttemptId, BundleId, CaseId, FileEdit, HarnessDigest, PolicyRef, Problem, ProblemId,
    Provenance, RunId, SimRecord,
};

use crate::continue_run::continue_run;
use crate::proposer::{Candidate, Feedback};
use crate::round::{
    now_ms, run_round, Evaluator, RoundConfig, RoundError, RoundEval, VerifyResult,
};
use crate::scripted_proposer::ScriptedProposer;
use crate::selector::RuleSelector;

struct FixedEvaluator {
    observed: Arc<AtomicI64>,
    passed: Vec<CaseId>,
}

impl Evaluator for FixedEvaluator {
    fn evaluate(&self, _harness: &Path, _config: &RoundConfig) -> Result<RoundEval, RoundError> {
        let created_at = now_ms();
        self.observed.store(created_at, Ordering::Relaxed);
        Ok(RoundEval {
            score: 100.0,
            passed: self.passed.len() as u32,
            total: self.passed.len() as u32,
            report_path: PathBuf::from("/tmp/fake-eval-report.json"),
            created_at,
            passed_cases: self.passed.clone(),
            failed_cases: Vec::new(),
        })
    }
}

fn temp_project(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sim-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn candidate(name: &str, id: Option<&str>) -> Candidate {
    Candidate {
        // Opens a new problem: the manifest resolves the id the merge mints.
        cited_problem_id: None,
        new_problem_id: id.map(|id| ProblemId::parse(id).unwrap()),
        new_problem_name: name.into(),
        rationale: "tighten the completion gate".into(),
        diffs: vec![FileEdit {
            path: "prompts/system.md".into(),
            op: harness_schema::EditOp::Update,
            content: Some(format!("system prompt for {name}\n")),
        }],
        predicted_fixes: vec![CaseId::parse("edit_and_verify").unwrap()],
        expected_score_delta: 1.0,
    }
}

fn config(project: &Path, sim_path: PathBuf, round: u32) -> RoundConfig {
    RoundConfig {
        project_root: project.to_path_buf(),
        run_id: RunId::parse("run-1700000000000-a1b2c3").unwrap(),
        round,
        base_harness: project.join("harness/coding-default"),
        sim_path,
        domain: "coding_source".into(),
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
fn round_writes_manifest_before_eval_and_appends_only_the_choice() {
    let project = temp_project("round");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let cfg = config(&project, sim_path.clone(), 1);
    let observed = Arc::new(AtomicI64::new(0));
    let evaluator = FixedEvaluator {
        observed: Arc::clone(&observed),
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    let proposer = ScriptedProposer::new(vec![candidate("premature completion", None)]);

    let outcome = run_round(&cfg, &proposer, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome.selected, Some(0));
    assert!(outcome.sim_changed);
    assert_eq!(outcome.attempt.as_ref().unwrap().as_str(), "P1:a1");

    let manifest_path = cfg
        .project_root
        .join(".sim_harn/runs/run-1700000000000-a1b2c3/rounds/1/candidates/0/edit-manifest.json");
    let manifest = crate::edit_manifest_io::read(&manifest_path).unwrap();
    assert!(manifest.created_at <= observed.load(Ordering::Relaxed));
    assert_eq!(manifest.cited_problem_id.as_str(), "P1");

    let sim = crate::record_io::load(&sim_path).unwrap();
    assert_eq!(sim.problems.len(), 1);
    assert_eq!(sim.problems[0].id.as_str(), "P1");
    assert_eq!(sim.problems[0].attempts.len(), 1);
    assert_eq!(
        sim.problems[0].attempts[0].fixed[0].as_str(),
        "edit_and_verify"
    );

    // A whitespace variant merges into P1 without an alias.
    let cfg2 = config(&project, sim_path.clone(), 2);
    let proposer2 = ScriptedProposer::new(vec![candidate("  premature completion ", None)]);
    let outcome2 = run_round(&cfg2, &proposer2, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome2.selected, Some(0));
    let sim = crate::record_io::load(&sim_path).unwrap();
    assert_eq!(sim.problems.len(), 1);
    assert_eq!(sim.problems[0].attempts.len(), 2);
    assert!(sim.aliases.is_empty());

    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn an_explicit_id_matching_an_existing_name_becomes_an_alias() {
    let project = temp_project("alias");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let observed = Arc::new(AtomicI64::new(0));
    let evaluator = FixedEvaluator {
        observed,
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };

    let cfg1 = config(&project, sim_path.clone(), 1);
    run_round(
        &cfg1,
        &ScriptedProposer::new(vec![candidate("premature completion", None)]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap();

    let cfg2 = config(&project, sim_path.clone(), 2);
    let outcome = run_round(
        &cfg2,
        &ScriptedProposer::new(vec![candidate("premature completion", Some("P7"))]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap();
    assert_eq!(outcome.attempt.as_ref().unwrap().as_str(), "P1:a2");
    let sim = crate::record_io::load(&sim_path).unwrap();
    assert_eq!(sim.problems.len(), 1, "P7 must not exist as a problem");
    assert_eq!(
        sim.aliases
            .get(&ProblemId::parse("P7").unwrap())
            .unwrap()
            .as_str(),
        "P1"
    );
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn continuation_preserves_attempts_and_records_the_handoff() {
    let project = temp_project("continue");
    let sim_path = project.join(".sim_harn/sim/source.json");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let observed = Arc::new(AtomicI64::new(0));
    let evaluator = FixedEvaluator {
        observed,
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    let cfg = config(&project, sim_path.clone(), 1);
    run_round(
        &cfg,
        &ScriptedProposer::new(vec![candidate("premature completion", None)]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap();

    let source_run = RunId::parse("run-1700000000000-a1b2c3").unwrap();
    let target_run = RunId::parse("run-1700000001000-d4e5f6").unwrap();
    let continued = continue_run(
        &sim_path,
        &source_run,
        "coding_source",
        &target_run,
        "coding_target",
    )
    .unwrap();

    assert_eq!(continued.problems[0].attempts.len(), 1);
    let carried = continued.carried_from.as_ref().unwrap();
    assert_eq!(carried.arm, source_run);
    assert_eq!(carried.into, target_run);
    assert_eq!(carried.domain, "coding_source");
    let _ = HarnessDigest::parse(&format!("sha256:{}", "a".repeat(64))).unwrap();
}

/// Reports a fixed score and fails the given cases.
struct RegressingEvaluator {
    score: f64,
    failed: Vec<CaseId>,
}

impl Evaluator for RegressingEvaluator {
    fn evaluate(&self, _harness: &Path, _config: &RoundConfig) -> Result<RoundEval, RoundError> {
        Ok(RoundEval {
            score: self.score,
            passed: 0,
            total: self.failed.len() as u32,
            report_path: PathBuf::from("/tmp/fake-eval-report.json"),
            created_at: now_ms(),
            passed_cases: Vec::new(),
            failed_cases: self.failed.clone(),
        })
    }
}

#[test]
fn a_candidate_that_does_not_beat_baseline_is_not_kept() {
    let project = temp_project("nogain");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let mut cfg = config(&project, sim_path.clone(), 1);
    cfg.baseline_score = 100.0;
    let evaluator = FixedEvaluator {
        observed: Arc::new(AtomicI64::new(0)),
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    let proposer = ScriptedProposer::new(vec![candidate("premature completion", None)]);

    let outcome = run_round(&cfg, &proposer, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome.selected, None);
    assert!(!outcome.sim_changed);
    assert!(outcome.attempt.is_none());
    assert!(!sim_path.exists(), "a rejected pick must not write the SIM");
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn a_candidate_that_regresses_a_passing_case_is_not_kept() {
    let project = temp_project("regress");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let mut cfg = config(&project, sim_path.clone(), 1);
    cfg.baseline_score = 10.0;
    let evaluator = RegressingEvaluator {
        score: 95.0,
        failed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    let proposer = ScriptedProposer::new(vec![candidate("premature completion", None)]);

    let outcome = run_round(&cfg, &proposer, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome.selected, None);
    assert!(!outcome.sim_changed);
    assert!(outcome.attempt.is_none());
    assert!(!sim_path.exists(), "a rejected pick must not write the SIM");
    std::fs::remove_dir_all(project).unwrap();
}

/// Delegates `evaluate` to a `FixedEvaluator` and returns a chosen held-out
/// verification result.
struct VerifyingEvaluator {
    inner: FixedEvaluator,
    verify: Option<VerifyResult>,
}

impl Evaluator for VerifyingEvaluator {
    fn evaluate(&self, harness: &Path, config: &RoundConfig) -> Result<RoundEval, RoundError> {
        self.inner.evaluate(harness, config)
    }

    fn verify(
        &self,
        _harness: &Path,
        _config: &RoundConfig,
    ) -> Result<Option<VerifyResult>, RoundError> {
        Ok(self.verify.clone())
    }
}

fn verify_result(passed: Vec<CaseId>, regressed: Vec<CaseId>) -> VerifyResult {
    VerifyResult {
        eval: RoundEval {
            score: 100.0,
            passed: passed.len() as u32,
            total: passed.len() as u32,
            report_path: PathBuf::from("/tmp/fake-verify-report.json"),
            created_at: now_ms(),
            passed_cases: passed,
            failed_cases: Vec::new(),
        },
        regressed,
    }
}

#[test]
fn a_verifier_regression_vetoes_the_selection_and_is_recorded() {
    let project = temp_project("verify-regress");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let cfg = config(&project, sim_path.clone(), 1);
    let passing = CaseId::parse("edit_and_verify").unwrap();
    let evaluator = VerifyingEvaluator {
        inner: FixedEvaluator {
            observed: Arc::new(AtomicI64::new(0)),
            passed: vec![passing.clone()],
        },
        verify: Some(verify_result(Vec::new(), vec![passing])),
    };
    let proposer = ScriptedProposer::new(vec![candidate("premature completion", None)]);

    let outcome = run_round(&cfg, &proposer, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome.selected, None);
    assert!(!outcome.sim_changed);
    assert!(outcome.attempt.is_none());
    let verify = outcome.verify.expect("the verifier eval is recorded");
    assert_eq!(verify.score, 100.0);
    assert_eq!(
        verify.report_path,
        PathBuf::from("/tmp/fake-verify-report.json")
    );
    assert!(!sim_path.exists(), "a vetoed pick must not write the SIM");
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn a_clean_verification_keeps_the_candidate_and_records_the_eval() {
    let project = temp_project("verify-clean");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let cfg = config(&project, sim_path.clone(), 1);
    let passing = CaseId::parse("edit_and_verify").unwrap();
    let evaluator = VerifyingEvaluator {
        inner: FixedEvaluator {
            observed: Arc::new(AtomicI64::new(0)),
            passed: vec![passing.clone()],
        },
        verify: Some(verify_result(vec![passing], Vec::new())),
    };
    let proposer = ScriptedProposer::new(vec![candidate("premature completion", None)]);

    let outcome = run_round(&cfg, &proposer, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome.selected, Some(0));
    assert!(outcome.sim_changed);
    assert_eq!(outcome.attempt.as_ref().unwrap().as_str(), "P1:a1");
    let verify = outcome.verify.expect("the verifier eval is recorded");
    assert_eq!(
        verify.report_path,
        PathBuf::from("/tmp/fake-verify-report.json")
    );
    let sim = crate::record_io::load(&sim_path).unwrap();
    assert_eq!(sim.problems[0].attempts.len(), 1);
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn the_default_verify_keeps_the_old_behavior() {
    let project = temp_project("verify-default");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let cfg = config(&project, sim_path.clone(), 1);
    let evaluator = FixedEvaluator {
        observed: Arc::new(AtomicI64::new(0)),
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    let proposer = ScriptedProposer::new(vec![candidate("premature completion", None)]);

    let outcome = run_round(&cfg, &proposer, &RuleSelector, &evaluator).unwrap();
    assert_eq!(outcome.selected, Some(0));
    assert!(outcome.sim_changed);
    assert!(outcome.attempt.is_some());
    assert_eq!(outcome.verify, None);
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn a_chat_session_ledger_is_refused_before_candidate_work() {
    let project = temp_project("chat-ledger");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let cfg = config(&project, sim_path.clone(), 1);

    let run_id = RunId::parse("run-1700000000000-a1b2c3").unwrap();
    let record = SimRecord {
        v: 1,
        next_id: 2,
        carried_from: None,
        aliases: Default::default(),
        problems: vec![Problem {
            id: ProblemId::parse("P1").unwrap(),
            name: "a chat turn".into(),
            opened_round: 1,
            attempts: vec![Attempt {
                attempt_id: AttemptId::parse("P1:a1").unwrap(),
                round: 1,
                sample: 0,
                accepted: true,
                backfilled: false,
                what: "answered in chat".into(),
                files: Vec::new(),
                predicted: Vec::new(),
                fixed: Vec::new(),
                missed: Vec::new(),
                passed: 1,
                total: 1,
                domain: "interactive".into(),
                provenance: Provenance {
                    run_id: run_id.clone(),
                    domain: "interactive".into(),
                    benchmark: "chat".into(),
                    policy: PolicyRef {
                        provider: "scripted".into(),
                        model: "scripted".into(),
                    },
                    harness_digest: HarnessDigest::parse(&format!("sha256:{}", "a".repeat(64)))
                        .unwrap(),
                    round: 1,
                },
            }],
        }],
    };
    crate::record_io::save_atomic(&sim_path, &record).unwrap();

    let evaluator = FixedEvaluator {
        observed: Arc::new(AtomicI64::new(0)),
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };
    let err = run_round(
        &cfg,
        &ScriptedProposer::new(vec![candidate("premature completion", None)]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap_err();
    assert!(matches!(err, RoundError::Record(message) if message.contains("chat session ledger")));

    let round_dir = project
        .join(".sim_harn/runs")
        .join(run_id.to_string())
        .join("rounds/1");
    assert!(
        !round_dir.exists(),
        "the chat ledger must be refused before candidate work"
    );
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn a_second_ledger_lock_on_the_same_path_is_refused_until_the_first_drops() {
    let project = temp_project("ledger-lock");
    let sim_path = project.join(".sim_harn/sim/sim.json");

    let first = crate::record_io::LedgerLock::acquire(&sim_path).unwrap();
    let err = crate::record_io::LedgerLock::acquire(&sim_path).unwrap_err();
    assert!(
        err.to_string().contains("busy"),
        "expected a busy ledger error, got {err}"
    );
    assert!(
        project.join(".sim_harn/sim/sim.lock").exists(),
        "the lock file is derived from the ledger path"
    );

    drop(first);
    let _second = crate::record_io::LedgerLock::acquire(&sim_path).unwrap();
    std::fs::remove_dir_all(project).unwrap();
}

#[test]
fn a_round_refuses_a_ledger_another_holder_locks() {
    let project = temp_project("round-lock");
    let id = BundleId::parse("coding-default").unwrap();
    harness_artifact::bundle_layout::init_bundle(&project, &id, "coding_source").unwrap();
    let sim_path = project.join(".sim_harn/sim/sim.json");
    let cfg = config(&project, sim_path.clone(), 1);
    let evaluator = FixedEvaluator {
        observed: Arc::new(AtomicI64::new(0)),
        passed: vec![CaseId::parse("edit_and_verify").unwrap()],
    };

    let held = crate::record_io::LedgerLock::acquire(&sim_path).unwrap();
    let err = run_round(
        &cfg,
        &ScriptedProposer::new(vec![candidate("premature completion", None)]),
        &RuleSelector,
        &evaluator,
    )
    .unwrap_err();
    assert!(
        matches!(&err, RoundError::Record(message) if message.contains("busy")),
        "expected a busy ledger error, got {err:?}"
    );

    let round_dir = project
        .join(".sim_harn/runs")
        .join(cfg.run_id.to_string())
        .join("rounds/1");
    assert!(
        !round_dir.exists(),
        "a refused round must not create candidate dirs"
    );

    drop(held);
    std::fs::remove_dir_all(project).unwrap();
}
