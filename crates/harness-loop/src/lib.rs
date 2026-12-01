//! The agent loop: policy decisions, traced steps, budgets, stalls, guards,
//! verification, and delegation.

pub mod agent_loop;
pub mod delegation;
pub mod guard_interception;
pub mod policy;
pub mod run_report;
pub mod stall_detector;
pub mod step_kind;
pub mod step_record;
pub mod tool_dispatch;
pub mod trace_writer;
pub mod turn_budget;
pub mod verification;

pub use agent_loop::{run_loop, RunContext, StepObserver};
pub use policy::{ModelPolicy, Policy, PolicyAction, PolicyView, ScriptedPolicy};
pub use run_report::{RunReport, SubRun};
pub use step_kind::StepKind;
pub use step_record::StepRecord;
pub use verification::Verification;

#[cfg(test)]
mod tests;
