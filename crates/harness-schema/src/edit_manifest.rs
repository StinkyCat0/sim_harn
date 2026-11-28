//! One candidate's diff, recorded before it is evaluated.

use serde::{Deserialize, Serialize};

use crate::ids::{CaseId, HarnessDigest, ProblemId, RunId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditOp {
    Create,
    Update,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileEdit {
    pub path: String,
    pub op: EditOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Diff {
    pub files: Vec<FileEdit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Predicted {
    pub fixes: Vec<CaseId>,
    pub expected_score_delta: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EditManifest {
    pub v: u32,
    pub run_id: RunId,
    pub round: u32,
    pub cited_problem_id: ProblemId,
    pub new_problem_name: String,
    pub candidate_index: u32,
    pub base_harness_digest: HarnessDigest,
    pub rationale: String,
    pub diff: Diff,
    pub predicted: Predicted,
    pub created_at: i64,
}
