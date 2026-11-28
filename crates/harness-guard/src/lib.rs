//! Guardrails: what may reach the model, and what may run.
//!
//! Two hooks, both deliberately boring and inspectable:
//! - `side_effect_policy::check` runs before a tool executes and returns
//!   [`Verdict::Allow`], [`Verdict::RequireApproval`], or [`Verdict::Deny`].
//!   Hard denies never pass; soft patterns pass only with an explicit grant.
//! - [`redact`] rewrites text bound for the model so credentials in tool
//!   output or memory do not reach it.
//!
//! [`ApprovalLedger`] records the operator's answers; it never decides.

pub mod approval_ledger;
pub mod credential_redaction;
pub mod side_effect_policy;
pub mod verdict;

pub use approval_ledger::{ApprovalLedger, Decision};
pub use credential_redaction::{redact, redact_patterns};
pub use side_effect_policy::{check, GuardRules};
pub use verdict::Verdict;
