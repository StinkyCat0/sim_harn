//! The run manifest: one file that says exactly what was invoked.

use serde::{Deserialize, Serialize};

use crate::budget::Budget;
use crate::ids::{HarnessDigest, RunId};
use crate::provenance::PolicyRef;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Split {
    Evolve,
    HeldOut,
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunManifest {
    pub v: u32,
    pub run_id: RunId,
    pub created_at: i64,
    pub task: String,
    pub domain: String,
    pub benchmark: String,
    pub split: Split,
    pub policy: PolicyRef,
    pub harness_digest: HarnessDigest,
    pub budget: Budget,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sim_path: Option<String>,
}
