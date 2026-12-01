//! Self-Improvement Memory: ledger, merge policy, proposer, selector, rounds,
//! and cross-run continuation.

pub mod attempt;
pub mod continue_run;
pub mod edit_manifest_io;
pub mod merge_policy;
pub mod model_proposer;
pub mod prediction_check;
pub mod problem_entry;
pub mod proposer;
pub mod record_io;
pub mod round;
pub mod scripted_proposer;
pub mod selector;

pub use continue_run::{continue_run, sim_path_for};
pub use merge_policy::{append_attempt, AttemptProposal, MergeError, MergeOutcome};
pub use model_proposer::ModelProposer;
pub use prediction_check::{check as check_prediction, Prediction};
pub use proposer::{
    Candidate, CaseFailure, FailedCheck, Feedback, ProposeContext, Proposer, ProposerError,
    RoundSummary,
};
pub use record_io::{load as load_record, save_atomic as save_record, RecordError};
pub use round::{
    default_selector, run_round, CandidateOutcome, EvalSuiteEvaluator, Evaluator, RoundConfig,
    RoundError, RoundEval, RoundOutcome, VerifyResult,
};
pub use scripted_proposer::ScriptedProposer;
pub use selector::{CandidateScore, ModelSelector, RuleSelector, SelectContext, Selector};

#[cfg(test)]
mod tests;
