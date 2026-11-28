//! A proposer that replays a fixed candidate list. Used by tests and scripted
//! rounds; it is the deterministic counterpart of the model proposer.

use crate::proposer::{Candidate, ProposeContext, Proposer, ProposerError};

pub struct ScriptedProposer {
    candidates: Vec<Candidate>,
}

impl ScriptedProposer {
    pub fn new(candidates: Vec<Candidate>) -> Self {
        Self { candidates }
    }
}

impl Proposer for ScriptedProposer {
    fn propose(&self, context: &ProposeContext<'_>) -> Result<Vec<Candidate>, ProposerError> {
        Ok(self
            .candidates
            .iter()
            .take(context.k)
            .cloned()
            .collect())
    }
}
