//! Model-backed proposer: the App. D.2 prompt plus the current harness files,
//! the full SIM, and the feedback.

use std::path::Path;

use harness_provider::ProviderConfig;

use crate::proposer::{Candidate, ProposeContext, Proposer, ProposerError};

pub const PROPOSER_PROMPT: &str = include_str!("../../../prompts/proposer.md");

pub struct ModelProposer {
    pub config: ProviderConfig,
}

impl Proposer for ModelProposer {
    fn propose(&self, context: &ProposeContext<'_>) -> Result<Vec<Candidate>, ProposerError> {
        let prompt = build_prompt(context)?;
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
                     (`newProblemName`, `rationale`, each `path` and `op`) must be a non-null \
                     string. `citedProblemId` and `newProblemId` are either an existing id such \
                     as \"P1\" or null; never a placeholder like \"none\".\n\n\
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

/// Assemble the proposer prompt: the contract, every editable harness file in
/// full, the SIM, the latest feedback, and earlier rounds.
pub fn build_prompt(context: &ProposeContext<'_>) -> Result<String, ProposerError> {
    let bundle = harness_artifact::load(context.harness).map_err(|error| {
        ProposerError::new(format!("load {}: {error}", context.harness.display()))
    })?;
    let mut prompt = String::with_capacity(PROPOSER_PROMPT.len() + 16384);
    prompt.push_str(PROPOSER_PROMPT);
    prompt.push_str("\n\n## Current harness\n");
    for path in &bundle.editable_surface {
        push_harness_file(&mut prompt, context.harness, path);
    }
    prompt.push_str("\n## Current SIM\n\n");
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
    Ok(prompt)
}

/// Append `### <path>` and the file's full content in a fence longer than any
/// backtick run inside it; an unreadable file is shown as `(missing)`.
fn push_harness_file(prompt: &mut String, root: &Path, path: &str) {
    prompt.push_str("\n### ");
    prompt.push_str(path);
    prompt.push_str("\n\n");
    let Ok(content) = std::fs::read_to_string(root.join(path)) else {
        prompt.push_str("(missing)\n");
        return;
    };
    let language = match Path::new(path).extension().and_then(|ext| ext.to_str()) {
        Some("json") => "json",
        Some("md") => "markdown",
        _ => "",
    };
    let longest_run = content
        .split(|c: char| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest_run.max(2) + 1);
    prompt.push_str(&fence);
    prompt.push_str(language);
    prompt.push('\n');
    prompt.push_str(&content);
    if !content.ends_with('\n') {
        prompt.push('\n');
    }
    prompt.push_str(&fence);
    prompt.push('\n');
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
        assert_eq!(
            candidates[0]
                .cited_problem_id
                .as_ref()
                .map(|id| id.as_str()),
            Some("P1")
        );
        assert!(candidates[0].new_problem_id.is_none());
    }

    #[test]
    fn a_new_problem_cites_nothing() {
        let text = r#"{"candidates":[{
  "citedProblemId":null,
  "newProblemName":"agent stops after one edit",
  "rationale":"remove the one-edit rule",
  "diffs":[{"path":"prompts/system.md","op":"update","content":"x"}],
  "predictedFixes":[],
  "expectedScoreDelta":0.0
}]}"#;
        assert!(parse_candidates(text).unwrap()[0]
            .cited_problem_id
            .is_none());
    }

    #[test]
    fn prompt_shows_every_editable_file_in_full() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let state = std::env::temp_dir().join(format!(
            "sim-proposer-prompt-{}-{nanos}",
            std::process::id()
        ));
        let root = harness_artifact::bundle_layout::init_bundle(
            &state,
            &harness_schema::BundleId::parse("t").unwrap(),
            "coding_source",
        )
        .unwrap();
        let system = std::fs::read_to_string(root.join("prompts/system.md")).unwrap();
        let sim = harness_schema::SimRecord::empty();
        let feedback = crate::proposer::Feedback {
            failing: Vec::new(),
            passed: Vec::new(),
            score: 0.0,
            notes: String::new(),
            failures: Vec::new(),
        };
        let context = ProposeContext {
            harness: &root,
            sim: &sim,
            feedback: &feedback,
            history: &[],
            k: 2,
        };
        let prompt = build_prompt(&context).unwrap();
        std::fs::remove_dir_all(&state).unwrap();

        let heading = prompt.find("### prompts/system.md").unwrap();
        let body = prompt[heading..].find(&system).unwrap();
        assert!(body > 0);
        assert!(prompt.contains("### harness.json"));
        assert!(prompt.contains("### prompts/task.md"));
        let harness_at = prompt.find("## Current harness").unwrap();
        assert!(harness_at < prompt.find("## Current SIM").unwrap());
    }
}
