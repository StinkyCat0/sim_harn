//! The proposer seam. A proposer sees the harness, the full SIM, the latest
//! feedback, and earlier round summaries — never the held-out split.

use std::path::Path;

use harness_schema::{CaseId, FileEdit, ProblemId, SimRecord};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Feedback {
    pub failing: Vec<CaseId>,
    pub passed: Vec<CaseId>,
    pub score: f64,
    pub notes: String,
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
    pub cited_problem_id: ProblemId,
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
