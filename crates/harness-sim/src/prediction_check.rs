//! Attempt recording: predicted fixes are written before evaluation and
//! compared with the observed pass set afterward.

use harness_schema::{Attempt, CaseId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prediction {
    pub fixed: Vec<CaseId>,
    pub missed: Vec<CaseId>,
}

/// `fixed = predicted ∩ passed`, `missed = predicted \ passed`. Order follows
/// the prediction, so the record reads as the proposer wrote it.
pub fn check(predicted: &[CaseId], passed: &[CaseId]) -> Prediction {
    let mut fixed = Vec::new();
    let mut missed = Vec::new();
    for case in predicted {
        if passed.contains(case) {
            fixed.push(case.clone());
        } else {
            missed.push(case.clone());
        }
    }
    Prediction { fixed, missed }
}

pub fn attempt_id(
    problem: &harness_schema::ProblemId,
    existing: usize,
) -> harness_schema::AttemptId {
    harness_schema::AttemptId::parse(&format!("{problem}:a{}", existing + 1))
        .expect("attempt id is well formed")
}

pub fn attempts_of<'a>(attempts: &'a [Attempt]) -> &'a [Attempt] {
    attempts
}
