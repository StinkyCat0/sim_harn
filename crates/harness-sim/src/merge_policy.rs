//! Merge policy: name matching is trimmed; explicit ids that collide become
//! aliases; otherwise the ledger mints `P<nextId>` and bumps it.

use harness_schema::{Attempt, CaseId, Problem, ProblemId, Provenance, SimRecord};

use crate::prediction_check::attempt_id;
use crate::problem_entry;

#[derive(Clone, Debug, PartialEq)]
pub struct AttemptProposal {
    pub problem_id: Option<ProblemId>,
    pub problem_name: String,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    pub problem_id: ProblemId,
    pub attempt_id: harness_schema::AttemptId,
    pub created_problem: bool,
    pub alias: Option<(ProblemId, ProblemId)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeError {
    EmptyName,
}

impl std::fmt::Display for MergeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MergeError::EmptyName => f.write_str("problem name must not be blank"),
        }
    }
}

impl std::error::Error for MergeError {}

pub fn append_attempt(
    record: &mut SimRecord,
    proposal: &AttemptProposal,
) -> Result<MergeOutcome, MergeError> {
    let trimmed = proposal.problem_name.trim();
    if trimmed.is_empty() {
        return Err(MergeError::EmptyName);
    }

    let by_name = problem_entry::find_by_trimmed_name(record, trimmed);
    let by_id = proposal
        .problem_id
        .as_ref()
        .and_then(|id| problem_entry::find_by_id(record, id));

    let mut created_problem = false;
    let mut alias = None;

    let target_index = match (by_name, by_id, proposal.problem_id.clone()) {
        (Some(index), _, Some(explicit)) => {
            let existing = record.problems[index].id.clone();
            if explicit != existing {
                record.aliases.insert(explicit.clone(), existing.clone());
                problem_entry::bump_next_id(record, &explicit);
                alias = Some((explicit, existing));
            }
            index
        }
        (Some(index), _, None) => index,
        (None, Some(index), _) => index,
        (None, None, Some(explicit)) => {
            record.problems.push(Problem {
                id: explicit.clone(),
                name: trimmed.to_string(),
                opened_round: proposal.round,
                attempts: Vec::new(),
            });
            problem_entry::bump_next_id(record, &explicit);
            created_problem = true;
            record.problems.len() - 1
        }
        (None, None, None) => {
            let minted = problem_entry::mint_next(record);
            record.problems.push(Problem {
                id: minted,
                name: trimmed.to_string(),
                opened_round: proposal.round,
                attempts: Vec::new(),
            });
            created_problem = true;
            record.problems.len() - 1
        }
    };

    let problem = &mut record.problems[target_index];
    let attempt = attempt_id(&problem.id, problem.attempts.len());
    problem.attempts.push(Attempt {
        attempt_id: attempt.clone(),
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
    });

    Ok(MergeOutcome {
        problem_id: record.problems[target_index].id.clone(),
        attempt_id: attempt,
        created_problem,
        alias,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_schema::{HarnessDigest, PolicyRef, RunId};

    fn proposal(name: &str, id: Option<&str>) -> AttemptProposal {
        AttemptProposal {
            problem_id: id.map(|id| ProblemId::parse(id).unwrap()),
            problem_name: name.into(),
            round: 1,
            sample: 0,
            accepted: true,
            backfilled: false,
            what: "edit".into(),
            files: vec!["prompts/system.md".into()],
            predicted: vec![CaseId::parse("edit_and_verify").unwrap()],
            fixed: vec![CaseId::parse("edit_and_verify").unwrap()],
            missed: Vec::new(),
            passed: 1,
            total: 1,
            domain: "coding_source".into(),
            provenance: Provenance {
                run_id: RunId::parse("run-1700000000000-a1b2c3").unwrap(),
                domain: "coding_source".into(),
                benchmark: "local".into(),
                policy: PolicyRef {
                    provider: "scripted".into(),
                    model: "scripted".into(),
                },
                harness_digest: HarnessDigest::parse(&format!("sha256:{}", "a".repeat(64)))
                    .unwrap(),
                round: 1,
            },
        }
    }

    #[test]
    fn creates_appends_trims_and_aliases() {
        let mut record = SimRecord::empty();
        let first = append_attempt(&mut record, &proposal("premature completion", None)).unwrap();
        assert_eq!(first.problem_id.as_str(), "P1");
        assert!(first.created_problem);
        assert_eq!(record.next_id, 2);

        let second =
            append_attempt(&mut record, &proposal("  premature completion ", None)).unwrap();
        assert_eq!(second.problem_id.as_str(), "P1");
        assert!(!second.created_problem);
        assert_eq!(second.attempt_id.as_str(), "P1:a2");
        assert!(record.aliases.is_empty());

        let explicit =
            append_attempt(&mut record, &proposal("premature completion", Some("P7"))).unwrap();
        assert_eq!(explicit.problem_id.as_str(), "P1");
        assert_eq!(
            record
                .aliases
                .get(&ProblemId::parse("P7").unwrap())
                .unwrap()
                .as_str(),
            "P1"
        );
        assert_eq!(record.problems.len(), 1);
        assert_eq!(record.next_id, 8);

        let fresh = append_attempt(&mut record, &proposal("a new problem", None)).unwrap();
        assert_eq!(fresh.problem_id.as_str(), "P8");
        assert_eq!(record.next_id, 9);
    }
}
