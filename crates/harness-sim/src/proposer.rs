//! The proposer seam. A proposer sees the harness, the full SIM, the latest
//! feedback, and earlier round summaries — never the held-out split.

use std::path::Path;

use harness_schema::{CaseId, FileEdit, PolicyRef, ProblemId, SimRecord};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Feedback {
    pub failing: Vec<CaseId>,
    pub passed: Vec<CaseId>,
    pub score: f64,
    pub notes: String,
    /// Each failing case with its task and the checks it failed.
    #[serde(default)]
    pub failures: Vec<CaseFailure>,
}

/// A failing eval case as the proposer sees it: the task the agent was given,
/// the run status, and every check that did not pass.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaseFailure {
    pub id: CaseId,
    pub status: String,
    pub task: String,
    pub failed_checks: Vec<FailedCheck>,
}

/// One failed check of a failing case.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FailedCheck {
    pub id: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoundSummary {
    pub round: u32,
    pub score: f64,
    pub accepted: bool,
    pub problem: Option<ProblemId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Candidate {
    /// The SIM problem this edit revisits; `None` when no entry explains the
    /// failure (always so on an empty SIM) and the edit opens a new problem.
    #[serde(default)]
    pub cited_problem_id: Option<ProblemId>,
    /// Only set when deliberately reusing an id that SIM may alias.
    #[serde(default)]
    pub new_problem_id: Option<ProblemId>,
    pub new_problem_name: String,
    pub rationale: String,
    pub diffs: Vec<FileEdit>,
    pub predicted_fixes: Vec<CaseId>,
    pub expected_score_delta: f64,
}

pub struct ProposeContext<'a> {
    pub harness: &'a Path,
    pub sim: &'a SimRecord,
    pub feedback: &'a Feedback,
    pub history: &'a [RoundSummary],
    pub k: usize,
    /// The provider/model this round runs on, so SIM entries from another model
    /// can be weighed as prior evidence rather than this model's result.
    pub policy: &'a PolicyRef,
    /// The benchmark this round evaluates, alongside `policy`.
    pub benchmark: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposerError {
    pub message: String,
}

impl ProposerError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ProposerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProposerError {}

pub trait Proposer {
    fn propose(&self, context: &ProposeContext<'_>) -> Result<Vec<Candidate>, ProposerError>;
}
