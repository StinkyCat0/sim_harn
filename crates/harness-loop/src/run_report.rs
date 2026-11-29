//! The run report: the loop's observable result, plus the trace path.

use std::path::PathBuf;

use harness_core::LoggedEvent;
use harness_guard::{redact, redact_patterns};
use harness_schema::{RunId, RunStatus};
use serde::{Deserialize, Serialize};

use crate::step_record::StepRecord;
use crate::verification::Verification;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubRun {
    pub agent: String,
    pub task: String,
    pub status: RunStatus,
    pub turns: u32,
    pub tool_calls: u32,
    pub tokens: u32,
    pub summary: String,
    pub duration_ms: u64,
    pub steps: Vec<StepRecord>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub tool: String,
    pub arguments: serde_json::Value,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReport {
    pub run_id: RunId,
    pub status: RunStatus,
    pub reason: String,
    pub turns: u32,
    pub tool_calls: u32,
    /// Context tokens in the final assembled plan.
    pub tokens: u32,
    /// Estimated tokens of everything appended to the transcript.
    pub total_tokens: u32,
    /// Provider-reported input tokens, summed over model calls.
    pub tokens_in: u32,
    /// Provider-reported output tokens, summed over model calls.
    pub tokens_out: u32,
    pub duration_ms: u64,
    pub final_text: Option<String>,
    pub steps: Vec<StepRecord>,
    pub children: Vec<SubRun>,
    pub blocked: u32,
    pub approvals_required: u32,
    #[serde(default)]
    pub pending_approvals: Vec<PendingApproval>,
    pub redactions: u32,
    pub verifications: Vec<Verification>,
    pub trace_path: PathBuf,
    /// Full event log, including seeded session history. Not serialized; the
    /// daemon uses it to persist a chat session.
    #[serde(skip)]
    pub transcript: Vec<LoggedEvent>,
}

impl RunReport {
    /// Scrub text that leaves the loop through the report API or report.json.
    /// Trace and session writers already redact their own copies.
    pub fn redact_secrets(&mut self, patterns: &[String]) {
        let scrub = |text: &mut String| {
            let (clean, _) = redact(text);
            let (clean, _) = redact_patterns(&clean, patterns);
            *text = clean;
        };
        scrub(&mut self.reason);
        if let Some(text) = &mut self.final_text {
            scrub(text);
        }
        for step in &mut self.steps {
            scrub(&mut step.label);
            scrub(&mut step.detail);
        }
        for approval in &mut self.pending_approvals {
            scrub(&mut approval.reason);
        }
        for verification in &mut self.verifications {
            scrub(&mut verification.command);
            scrub(&mut verification.output);
        }
        for child in &mut self.children {
            scrub(&mut child.summary);
            scrub(&mut child.task);
            for step in &mut child.steps {
                scrub(&mut step.label);
                scrub(&mut step.detail);
            }
        }
    }
}
