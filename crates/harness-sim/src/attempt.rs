//! Attempt construction. Ids are derived from the problem and the current
//! attempt count, so a ledger can be audited without a hidden counter.

use harness_schema::{Attempt, AttemptId, ProblemId};

use crate::merge_policy::AttemptProposal;

pub fn attempt_id(problem: &ProblemId, existing: usize) -> AttemptId {
    AttemptId::parse(&format!("{problem}:a{}", existing + 1)).expect("attempt id is well formed")
}

pub fn build_attempt(problem: &ProblemId, existing: usize, proposal: &AttemptProposal) -> Attempt {
    Attempt {
        attempt_id: attempt_id(problem, existing),
        round: proposal.round,
        sample: proposal.sample,
        accepted: proposal.accepted,
        backfilled: proposal.backfilled,
        what: proposal.what.clone(),
        files: proposal.files.clone(),
        predicted: proposal.predicted.clone(),
        fixed: proposal.fixed.clone(),
        missed: proposal.missed.clone(),
        passed: proposal.passed,
        total: proposal.total,
        domain: proposal.domain.clone(),
        provenance: proposal.provenance.clone(),
    }
}
