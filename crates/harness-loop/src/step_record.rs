//! One line of the run report. `step` is global to the run, so step ids are
//! unique and monotone even when turns reset their own counters.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub turn: u32,
    pub step: u32,
    pub kind: String,
    pub label: String,
    pub detail: String,
    pub ok: bool,
    pub tokens: u32,
    pub duration_ms: u64,
}
