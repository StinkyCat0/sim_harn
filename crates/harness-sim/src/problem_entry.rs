//! Problem lookups: trimmed-name matching is the merge rule, and ids are
//! monotone.

use harness_schema::{Problem, ProblemId, SimRecord};

pub fn find_by_trimmed_name(record: &SimRecord, name: &str) -> Option<usize> {
    let target = name.trim();
    record
        .problems
        .iter()
        .position(|problem| problem.name.trim() == target)
}

pub fn find_by_id(record: &SimRecord, id: &ProblemId) -> Option<usize> {
    record.problems.iter().position(|problem| &problem.id == id)
}

pub fn number(id: &ProblemId) -> u32 {
    id.as_str()
        .trim_start_matches('P')
        .parse()
        .unwrap_or(u32::MAX)
}

pub fn mint_next(record: &mut SimRecord) -> ProblemId {
    let id = ProblemId::parse(&format!("P{}", record.next_id)).expect("valid minted id");
    record.next_id = record.next_id.saturating_add(1);
    id
}

pub fn bump_next_id(record: &mut SimRecord, id: &ProblemId) {
    let next = number(id).saturating_add(1);
    if next > record.next_id {
        record.next_id = next;
    }
}

pub fn first_problem(record: &SimRecord) -> Option<&Problem> {
    record.problems.first()
}
