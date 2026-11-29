//! Evaluation: cases with hidden checks, splits, scores, and reports.

pub mod case_runner;
pub mod check;
pub mod eval_case;
pub mod report_io;
pub mod score_aggregation;
pub mod split;
pub mod suite;
pub mod workspace_fixture;

pub use case_runner::{run_case, run_case_with_harness, CaseOutcome, CasePolicy, ScriptedCases};
pub use eval_case::load as load_case;
pub use score_aggregation::score;
pub use split::SplitName;
pub use suite::{
    run_model_split_observed, run_split, run_split_observed, run_split_with_harness, CaseEvent,
};

#[cfg(test)]
mod tests;
