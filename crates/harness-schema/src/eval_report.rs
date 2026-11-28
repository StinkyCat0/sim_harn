//! Evaluation reports written under `.sim_harn/evals/`.

use serde::{Deserialize, Serialize};

use crate::ids::{CaseId, RunId};
use crate::run_manifest::Split;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckResult {
    pub id: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaseResult {
    pub id: CaseId,
    pub passed: bool,
    pub status: String,
    pub turns: u32,
    pub tool_calls: u32,
    pub tokens: u32,
    pub duration_ms: u64,
    pub checks: Vec<CheckResult>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalReport {
    pub v: u32,
    pub run_id: RunId,
    pub created_at: i64,
    pub split: Split,
    pub passed: u32,
    pub total: u32,
    pub score: f64,
    pub duration_ms: u64,
    pub cases: Vec<CaseResult>,
}
