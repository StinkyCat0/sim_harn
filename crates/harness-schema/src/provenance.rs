//! Who produced an attempt, with what policy, on what harness bytes.

use serde::{Deserialize, Serialize};

use crate::ids::{HarnessDigest, RunId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyRef {
    pub provider: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provenance {
    pub run_id: RunId,
    pub domain: String,
    pub benchmark: String,
    pub policy: PolicyRef,
    pub harness_digest: HarnessDigest,
    pub round: u32,
}
