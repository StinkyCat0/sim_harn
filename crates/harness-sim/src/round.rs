//! One SIM round. Order is load-bearing: propose, apply every candidate, write
//! and fsync its edit manifest, *then* evaluate, then select at most one, then
//! append only that attempt to the ledger.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use harness_eval::ScriptedCases;
use harness_schema::{
    CaseId, EditManifest, EditOp, FileEdit, PolicyRef, Predicted, ProblemId, Provenance, RunId,
    SimRecord,
};

use crate::edit_manifest_io;
use crate::merge_policy::{self, AttemptProposal};
use crate::prediction_check;
use crate::problem_entry;
use crate::proposer::{Candidate, Feedback, ProposeContext, Proposer, RoundSummary};
use crate::record_io::{self, RecordError};
use crate::selector::{CandidateScore, RuleSelector, SelectContext, Selector};

#[derive(Clone, Debug)]
pub struct RoundConfig {
    pub project_root: PathBuf,
    pub run_id: RunId,
    pub round: u32,
    pub base_harness: PathBuf,
    pub sim_path: PathBuf,
    pub domain: String,
    pub benchmark: String,
    pub policy: PolicyRef,
    pub feedback: Feedback,
    pub baseline_score: f64,
    pub history: Vec<RoundSummary>,
    pub k: usize,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoundEval {
    pub score: f64,
    pub passed: u32,
    pub total: u32,
    pub report_path: PathBuf,
    pub created_at: i64,
    pub passed_cases: Vec<CaseId>,
    pub failed_cases: Vec<CaseId>,
}

/// A held-out verification of one selected candidate: the verifier's eval and
/// the previously passing cases it regressed. A non-empty `regressed` vetoes
/// the selection, so the ledger keeps no attempt for the candidate.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyResult {
    pub eval: RoundEval,
    pub regressed: Vec<CaseId>,
}

pub trait Evaluator {
    fn evaluate(&self, harness: &Path, config: &RoundConfig) -> Result<RoundEval, RoundError>;

    /// Optional held-out check of the selected candidate. The default keeps
    /// the old behavior: no verification.
    fn verify(
        &self,
        _harness: &Path,
        _config: &RoundConfig,
    ) -> Result<Option<VerifyResult>, RoundError> {
        Ok(None)
    }
}

/// The deterministic evaluator: it proves the round machinery, manifest
/// ordering, and ledger writes. It does not read the candidate harness, so it
/// cannot show that a prompt edit helped; the model path does that.
pub struct EvalSuiteEvaluator {
    pub split: harness_eval::SplitName,
}

impl Evaluator for EvalSuiteEvaluator {
    fn evaluate(&self, _harness: &Path, config: &RoundConfig) -> Result<RoundEval, RoundError> {
        let report = harness_eval::run_split(&config.project_root, self.split, &ScriptedCases)
            .map_err(|error| RoundError::Io(error.to_string()))?;
        let mut passed_cases = Vec::new();
        let mut failed_cases = Vec::new();
        for case in &report.cases {
            if case.passed {
                passed_cases.push(case.id.clone());
            } else {
                failed_cases.push(case.id.clone());
            }
        }
        let report_path = config
            .project_root
            .join(".sim_harn")
            .join("evals")
            .join("reports")
            .join(format!("{}.json", report.run_id));
        Ok(RoundEval {
            score: report.score,
            passed: report.passed,
            total: report.total,
            report_path,
            created_at: report.created_at,
            passed_cases,
            failed_cases,
        })
    }
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateOutcome {
    pub index: u32,
    pub manifest_path: String,
    pub harness_path: String,
    pub score: f64,
    pub passed: u32,
    pub total: u32,
    pub files_changed: u32,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoundOutcome {
    pub v: u32,
    pub run_id: RunId,
    pub round: u32,
    pub selected: Option<u32>,
    pub attempt: Option<harness_schema::AttemptId>,
    pub sim_changed: bool,
    pub candidates: Vec<CandidateOutcome>,
    pub eval_reports: Vec<String>,
    pub verify: Option<RoundEval>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoundError {
    Io(String),
    Artifact(String),
    Record(String),
    Proposer(String),
    Selector(String),
    Merge(String),
}

impl std::fmt::Display for RoundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RoundError::Io(message) => write!(f, "io: {message}"),
            RoundError::Artifact(message) => write!(f, "artifact: {message}"),
            RoundError::Record(message) => write!(f, "record: {message}"),
            RoundError::Proposer(message) => write!(f, "proposer: {message}"),
            RoundError::Selector(message) => write!(f, "selector: {message}"),
            RoundError::Merge(message) => write!(f, "merge: {message}"),
        }
    }
}

impl std::error::Error for RoundError {}

pub fn run_round(
    config: &RoundConfig,
    proposer: &dyn Proposer,
    selector: &dyn Selector,
    evaluator: &dyn Evaluator,
) -> Result<RoundOutcome, RoundError> {
    let run_dir = config
        .project_root
        .join(".sim_harn")
        .join("runs")
        .join(config.run_id.to_string());
    let round_dir = run_dir.join("rounds").join(config.round.to_string());
    let candidates_dir = round_dir.join("candidates");

    // Serialize the ledger read-modify-write before touching the candidates.
    let _ledger_lock = record_io::LedgerLock::acquire(&config.sim_path)
        .map_err(|error| RoundError::Record(error.to_string()))?;

    let mut sim = if config.sim_path.exists() {
        record_io::load(&config.sim_path).map_err(|error| RoundError::Record(error.to_string()))?
    } else {
        SimRecord::empty()
    };
    if sim
        .problems
        .iter()
        .flat_map(|problem| &problem.attempts)
        .any(|attempt| attempt.domain == "interactive")
    {
        return Err(RoundError::Record(
            "this is a chat session ledger (domain interactive); harness rounds need a coding ledger"
                .into(),
        ));
    }
    std::fs::create_dir_all(&candidates_dir).map_err(|error| RoundError::Io(error.to_string()))?;

    let propose_context = ProposeContext {
        harness: &config.base_harness,
        sim: &sim,
        feedback: &config.feedback,
        history: &config.history,
        k: config.k,
        policy: &config.policy,
        benchmark: &config.benchmark,
    };
    let candidates: Vec<Candidate> = proposer
        .propose(&propose_context)
        .map_err(|error| RoundError::Proposer(error.to_string()))?
        .into_iter()
        .take(config.k)
        .collect();

    if candidates.is_empty() {
        return write_outcome(
            config,
            &round_dir,
            RoundOutcome {
                v: 1,
                run_id: config.run_id.clone(),
                round: config.round,
                selected: None,
                attempt: None,
                sim_changed: false,
                candidates: Vec::new(),
                eval_reports: Vec::new(),
                verify: None,
            },
        );
    }

    let base_digest = harness_artifact::digest_bundle(&config.base_harness)
        .map_err(|error| RoundError::Artifact(error.to_string()))?;

    let mut outcomes = Vec::with_capacity(candidates.len());
    let mut scores = Vec::with_capacity(candidates.len());
    let mut evals: Vec<RoundEval> = Vec::with_capacity(candidates.len());

    for (index, candidate) in candidates.iter().enumerate() {
        let candidate_dir = candidates_dir.join(index.to_string());
        let harness_dir = candidate_dir.join("harness");
        harness_artifact::apply(&config.base_harness, &candidate.diffs, &harness_dir)
            .map_err(|error| RoundError::Artifact(error.to_string()))?;

        let manifest = EditManifest {
            v: 1,
            run_id: config.run_id.clone(),
            round: config.round,
            cited_problem_id: addressed_problem(&sim, candidate),
            new_problem_name: candidate.new_problem_name.clone(),
            candidate_index: index as u32,
            base_harness_digest: base_digest.clone(),
            rationale: candidate.rationale.clone(),
            diff: harness_schema::Diff {
                files: candidate.diffs.clone(),
            },
            predicted: Predicted {
                fixes: candidate.predicted_fixes.clone(),
                expected_score_delta: candidate.expected_score_delta,
            },
            created_at: now_ms(),
        };
        let manifest_path = candidate_dir.join("edit-manifest.json");
        edit_manifest_io::write(&manifest_path, &manifest)
            .map_err(|error| RoundError::Record(error.to_string()))?;

        // Manifest is durable before this call.
        let eval = evaluator.evaluate(&harness_dir, config)?;

        let files: BTreeSet<&str> = candidate
            .diffs
            .iter()
            .map(|edit: &FileEdit| edit.path.as_str())
            .collect();
        let regressions = eval
            .failed_cases
            .iter()
            .filter(|case| config.feedback.passed.contains(case))
            .count() as u32;

        outcomes.push(CandidateOutcome {
            index: index as u32,
            manifest_path: manifest_path.display().to_string(),
            harness_path: harness_dir.display().to_string(),
            score: eval.score,
            passed: eval.passed,
            total: eval.total,
            files_changed: files.len() as u32,
        });
        scores.push(CandidateScore {
            index,
            score: eval.score,
            files_changed: files.len() as u32,
            regressions,
        });
        evals.push(eval);
    }

    let picked = selector.select(&SelectContext {
        candidates: scores.clone(),
        baseline: config.baseline_score,
    });
    let mut selected = picked.filter(|index| keeps(&scores, *index, config.baseline_score));

    // The optional held-out verifier runs after every candidate's manifest is
    // durable and before any attempt is appended. A regression vetoes the
    // selection, but the verifier's eval is still recorded in the outcome.
    let mut verify: Option<RoundEval> = None;
    if let Some(index) = selected {
        if index < candidates.len() {
            let verify_harness = candidates_dir.join(index.to_string()).join("harness");
            if let Some(result) = evaluator.verify(&verify_harness, config)? {
                if !result.regressed.is_empty() {
                    selected = None;
                }
                verify = Some(result.eval);
            }
        }
    }

    let mut attempt = None;
    let mut sim_changed = false;
    if let Some(index) = selected {
        if index < candidates.len() {
            let candidate = &candidates[index];
            let eval = &evals[index];
            let prediction =
                prediction_check::check(&candidate.predicted_fixes, &eval.passed_cases);
            let harness_dir = candidates_dir.join(index.to_string()).join("harness");
            let digest = harness_artifact::digest_bundle(&harness_dir)
                .map_err(|error| RoundError::Artifact(error.to_string()))?;
            let proposal = AttemptProposal {
                problem_id: candidate.new_problem_id.clone(),
                problem_name: candidate.new_problem_name.clone(),
                round: config.round,
                sample: index as u32,
                accepted: true,
                backfilled: false,
                what: candidate.rationale.clone(),
                files: candidate
                    .diffs
                    .iter()
                    .map(|edit| edit.path.clone())
                    .collect(),
                predicted: candidate.predicted_fixes.clone(),
                fixed: prediction.fixed,
                missed: prediction.missed,
                passed: eval.passed,
                total: eval.total,
                domain: config.domain.clone(),
                provenance: Provenance {
                    run_id: config.run_id.clone(),
                    domain: config.domain.clone(),
                    benchmark: config.benchmark.clone(),
                    policy: config.policy.clone(),
                    harness_digest: digest,
                    round: config.round,
                },
            };
            let merged = merge_policy::append_attempt(&mut sim, &proposal)
                .map_err(|error| RoundError::Merge(error.to_string()))?;
            record_io::save_atomic(&config.sim_path, &sim)
                .map_err(|error| RoundError::Record(error.to_string()))?;
            attempt = Some(merged.attempt_id);
            sim_changed = true;
        }
    }

    write_outcome(
        config,
        &round_dir,
        RoundOutcome {
            v: 1,
            run_id: config.run_id.clone(),
            round: config.round,
            selected: selected.map(|index| index as u32),
            attempt,
            sim_changed,
            candidates: outcomes,
            eval_reports: evals
                .iter()
                .map(|eval| eval.report_path.display().to_string())
                .collect(),
            verify,
        },
    )
}

/// The keep gate, applied after any selector (rule or model): a pick is kept
/// only if it beats the baseline (`RuleSelector::utility > 0`) and regresses
/// no case that passed before. A pick that fails the gate keeps nothing, so
/// the SIM ledger is unchanged and the base harness stays as it was.
fn keeps(scores: &[CandidateScore], index: usize, baseline: f64) -> bool {
    scores
        .iter()
        .find(|score| score.index == index)
        .is_some_and(|score| score.regressions == 0 && RuleSelector::utility(score, baseline) > 0.0)
}

/// The problem an edit addresses, as its manifest records it. A candidate that
/// cites nothing addresses the problem the merge will file it under: the entry
/// with the same trimmed name, the id it deliberately reuses, or the id SIM
/// mints next.
fn addressed_problem(sim: &SimRecord, candidate: &Candidate) -> ProblemId {
    if let Some(cited) = &candidate.cited_problem_id {
        return cited.clone();
    }
    if let Some(index) = problem_entry::find_by_trimmed_name(sim, &candidate.new_problem_name) {
        return sim.problems[index].id.clone();
    }
    candidate.new_problem_id.clone().unwrap_or_else(|| {
        ProblemId::parse(&format!("P{}", sim.next_id)).expect("minted problem id")
    })
}

fn write_outcome(
    _config: &RoundConfig,
    round_dir: &Path,
    outcome: RoundOutcome,
) -> Result<RoundOutcome, RoundError> {
    let bytes = serde_json::to_vec_pretty(&outcome)
        .map_err(|error| RoundError::Record(error.to_string()))?;
    record_io::write_synced(&round_dir.join("outcome.json"), &bytes)
        .map_err(|error: RecordError| RoundError::Record(error.to_string()))?;
    Ok(outcome)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Helper for scripted candidates: a one-file update with a stable shape.
pub fn update_file(path: &str, content: &str) -> FileEdit {
    FileEdit {
        path: path.to_string(),
        op: EditOp::Update,
        content: Some(content.to_string()),
    }
}

/// Default rule selector, exposed so callers do not construct it twice.
pub fn default_selector() -> RuleSelector {
    RuleSelector
}

/// A problem id that is not yet in the ledger; useful for scripted candidates
/// that deliberately test alias merging.
pub fn unledgered(sim: &SimRecord) -> ProblemId {
    ProblemId::parse(&format!("P{}", sim.next_id)).expect("next id is valid")
}
