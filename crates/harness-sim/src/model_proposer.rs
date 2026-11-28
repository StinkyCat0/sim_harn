//! Model-backed proposer: the App. D.2 prompt plus the full SIM and feedback.

use harness_provider::ProviderConfig;

use crate::proposer::{Candidate, ProposeContext, Proposer, ProposerError};

pub const PROPOSER_PROMPT: &str = include_str!("../../../prompts/proposer.md");

pub struct ModelProposer {
    pub config: ProviderConfig,
}

impl Proposer for ModelProposer {
    fn propose(&self, context: &ProposeContext<'_>) -> Result<Vec<Candidate>, ProposerError> {
        let mut prompt = String::with_capacity(PROPOSER_PROMPT.len() + 4096);
        prompt.push_str(PROPOSER_PROMPT);
        prompt.push_str("\n\n## Current SIM\n\n");
        prompt.push_str(
            &serde_json::to_string_pretty(context.sim)
                .map_err(|error| ProposerError::new(error.to_string()))?,
        );
        prompt.push_str("\n\n## Latest feedback\n\n");
        prompt.push_str(
            &serde_json::to_string_pretty(context.feedback)
                .map_err(|error| ProposerError::new(error.to_string()))?,
        );
        prompt.push_str("\n\n## Earlier rounds\n\n");
        prompt.push_str(
            &serde_json::to_string_pretty(context.history)
                .map_err(|error| ProposerError::new(error.to_string()))?,
        );
        prompt.push_str(&format!("\n\nPropose at most {} candidates.\n", context.k));

        let reply = harness_provider::complete(&self.config, &prompt, &[])
            .map_err(|error| ProposerError::new(error.to_string()))?;
        match parse_candidates(&reply.text) {
            Ok(candidates) => Ok(candidates),
            Err(first) => {
                // Models sometimes emit `null` for a required string or wrap the
                // object in prose. One repair turn is cheaper than losing the
                // round; the retry sees the exact contract error.
                let repair = format!(
                    "{PROPOSER_PROMPT}\n\n## Repair\n\nYour previous reply was invalid: {first}\n\
                     Return only the JSON object in the output contract. Every required string \
                     (`citedProblemId`, `newProblemName`, `rationale`, each `path` and `op`) \
                     must be a non-null string; `newProblemId` alone may be null.\n\n\
                     Previous reply:\n{}",
                    reply.text
                );
                let repaired = harness_provider::complete(&self.config, &repair, &[])
                    .map_err(|error| ProposerError::new(error.to_string()))?;
                parse_candidates(&repaired.text)
                    .map_err(|second| ProposerError::new(format!("{first}; retry: {second}")))
            }
        }
    }
}

pub fn parse_candidates(text: &str) -> Result<Vec<Candidate>, ProposerError> {
    let trimmed = text.trim();
    let start = trimmed
        .find('{')
        .ok_or_else(|| ProposerError::new("model reply contains no JSON object"))?;
    let end = trimmed
        .rfind('}')
        .ok_or_else(|| ProposerError::new("model reply contains no closing brace"))?;
    let value: serde_json::Value = serde_json::from_str(&trimmed[start..=end])
        .map_err(|error| ProposerError::new(format!("candidate JSON: {error}")))?;
    let candidates = value
        .get("candidates")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| ProposerError::new("reply has no `candidates` array"))?;
    let mut out = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        out.push(
            serde_json::from_value(candidate.clone())
                .map_err(|error| ProposerError::new(format!("candidate: {error}")))?,
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_fenced_looking_reply_with_a_prefix() {
        let text = r#"Here are candidates:
{"candidates":[{
  "citedProblemId":"P1",
  "newProblemName":"premature completion",
  "rationale":"tighten the stop rule",
  "diffs":[{"path":"prompts/system.md","op":"update","content":"x"}],
  "predictedFixes":["edit_and_verify"],
  "expectedScoreDelta":1.5
}]}"#;
        let candidates = parse_candidates(text).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].cited_problem_id.as_str(), "P1");
        assert!(candidates[0].new_problem_id.is_none());
    }
}
