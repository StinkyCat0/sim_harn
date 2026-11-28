//! `_meta.harness`: the only place HMP differs from a plain JSON-RPC call.
//! Absent for an MCP client; strict when present.

use harness_schema::{ApprovalMeta, RunId, StepId};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    None,
    Granted,
    Denied,
}

impl From<ApprovalMeta> for Approval {
    fn from(value: ApprovalMeta) -> Self {
        match value {
            ApprovalMeta::None => Approval::None,
            ApprovalMeta::Granted => Approval::Granted,
            ApprovalMeta::Denied => Approval::Denied,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessMeta {
    pub run_id: RunId,
    pub turn: u32,
    pub step_id: StepId,
    pub deadline_ms: u64,
    pub approval: Approval,
}

/// `None` when `_meta.harness` is absent; `Some(None)`-like ambiguity is not
/// useful here, so a malformed extension is reported as absent.
pub fn from_params(params: &Value) -> Option<HarnessMeta> {
    let harness = params.get("_meta")?.get("harness")?;
    Some(HarnessMeta {
        run_id: RunId::parse(harness.get("runId")?.as_str()?).ok()?,
        turn: harness.get("turn")?.as_u64()? as u32,
        step_id: StepId::parse(harness.get("stepId")?.as_str()?).ok()?,
        deadline_ms: harness.get("deadlineMs")?.as_u64()?,
        approval: match harness.get("approval")?.as_str()? {
            "granted" => Approval::Granted,
            "denied" => Approval::Denied,
            _ => Approval::None,
        },
    })
}
