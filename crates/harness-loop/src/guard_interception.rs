//! Guard interception: the loop asks before dispatch, and a denial is a
//! recorded step plus an error tool result — not a silent skip and not a stop.

use harness_guard::{check, ApprovalLedger, Decision, GuardRules, Verdict};
use harness_schema::{ApprovalClass, StepId, ToolDescriptor};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Interception {
    Allow,
    ApprovalRequired { detail: String },
    Denied { detail: String },
}

pub fn intercept(
    descriptor: &ToolDescriptor,
    arguments: &Value,
    rules: &GuardRules,
    ledger: Option<&ApprovalLedger>,
    step_id: &StepId,
) -> Interception {
    let granted = matches!(
        ledger.and_then(|ledger| ledger.lookup(step_id)),
        Some(Decision::Granted)
    ) || rules
        .approved
        .iter()
        .any(|entry| entry.trim() == "*" || entry.trim() == descriptor.name);
    match check(descriptor, arguments, rules) {
        Verdict::Deny { rule } => Interception::Denied {
            detail: format!("blocked: {rule}"),
        },
        Verdict::RequireApproval => {
            if granted {
                Interception::Allow
            } else {
                Interception::ApprovalRequired {
                    detail: format!(
                        "approval required: `{}` needs an explicit grant",
                        descriptor.name
                    ),
                }
            }
        }
        Verdict::Allow => {
            if descriptor.approval == ApprovalClass::Always && !granted {
                Interception::ApprovalRequired {
                    detail: format!(
                        "approval required: `{}` is declared approval-always",
                        descriptor.name
                    ),
                }
            } else {
                Interception::Allow
            }
        }
    }
}
