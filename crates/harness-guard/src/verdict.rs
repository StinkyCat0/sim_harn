//! The guard's answer to "may this call run?".

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "camelCase")]
pub enum Verdict {
    /// The call may proceed.
    Allow,
    /// The call is risky but possible if the operator approves this run.
    RequireApproval,
    /// The call never proceeds, grants and the escape hatch included.
    Deny { rule: String },
}
