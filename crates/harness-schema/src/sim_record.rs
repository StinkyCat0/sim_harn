//! The SIM ledger. Problems hold numbered attempts; `aliases` records a
//! re-proposed name that was merged into an existing problem instead of
//! minting a second one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::{AttemptId, CaseId, ProblemId, RunId};
use crate::provenance::Provenance;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CarriedFrom {
    pub arm: RunId,
    pub domain: String,
    pub into: RunId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attempt {
    pub attempt_id: AttemptId,
    pub round: u32,
    pub sample: u32,
    pub accepted: bool,
    pub backfilled: bool,
    pub what: String,
    pub files: Vec<String>,
    pub predicted: Vec<CaseId>,
    pub fixed: Vec<CaseId>,
    pub missed: Vec<CaseId>,
    pub passed: u32,
    pub total: u32,
    pub domain: String,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Problem {
    pub id: ProblemId,
    pub name: String,
    pub opened_round: u32,
    pub attempts: Vec<Attempt>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SimRecord {
    pub v: u32,
    pub next_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<CarriedFrom>,
    pub aliases: BTreeMap<ProblemId, ProblemId>,
    pub problems: Vec<Problem>,
}

impl SimRecord {
    pub fn empty() -> Self {
        Self {
            v: 1,
            next_id: 1,
            carried_from: None,
            aliases: BTreeMap::new(),
            problems: Vec::new(),
        }
    }
}
