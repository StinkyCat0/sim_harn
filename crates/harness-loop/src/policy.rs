//! The policy seam. `ScriptedPolicy` is deterministic and exists for tests and
//! demos; `ModelPolicy` sends the assembled prompt to a provider and turns the
//! reply into calls or a stop.

use std::collections::VecDeque;

use harness_provider::ProviderConfig;
use harness_schema::ToolDescriptor;
use serde_json::Value;

use crate::step_record::StepRecord;

pub struct PolicyView<'a> {
    pub prompt: &'a str,
    pub turn: u32,
    pub remaining_tokens: u32,
    pub history: &'a [StepRecord],
    pub tools: &'a [ToolDescriptor],
}

#[derive(Clone, Debug, PartialEq)]
pub enum PolicyAction {
    Reply { text: String },
    Call { tool: String, arguments: Value },
    Stop { reason: String },
}

pub trait Policy {
    fn next(&mut self, view: &PolicyView<'_>) -> PolicyAction;

    /// Token usage of the most recent provider reply, when the policy has one.
    /// The loop prefers this over its character heuristic for reply traces.
    fn last_usage(&self) -> Option<(u32, u32)> {
        None
    }
}

pub struct ScriptedPolicy {
    steps: VecDeque<PolicyAction>,
    closing: String,
}

impl ScriptedPolicy {
    pub fn new(steps: Vec<PolicyAction>) -> Self {
        Self {
            steps: steps.into(),
            closing: "script exhausted".into(),
        }
    }

    pub fn closing(mut self, text: &str) -> Self {
        self.closing = text.to_string();
        self
    }
}

impl Policy for ScriptedPolicy {
    fn next(&mut self, _view: &PolicyView<'_>) -> PolicyAction {
        self.steps
            .pop_front()
            .unwrap_or_else(|| PolicyAction::Stop {
                reason: self.closing.clone(),
            })
    }
}

pub struct ModelPolicy {
    config: ProviderConfig,
    pending: VecDeque<PolicyAction>,
    last_usage: Option<(u32, u32)>,
}

impl ModelPolicy {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            config,
            pending: VecDeque::new(),
            last_usage: None,
        }
    }
}

impl Policy for ModelPolicy {
    fn next(&mut self, view: &PolicyView<'_>) -> PolicyAction {
        self.last_usage = None;
        if let Some(action) = self.pending.pop_front() {
            return action;
        }
        match harness_provider::complete(&self.config, view.prompt, view.tools) {
            Ok(reply) => {
                self.last_usage = Some((reply.tokens_in, reply.tokens_out));
                let mut calls: VecDeque<PolicyAction> = reply
                    .tool_calls
                    .into_iter()
                    .map(|(tool, arguments)| PolicyAction::Call { tool, arguments })
                    .collect();
                if calls.is_empty() {
                    let text = reply.text.trim().to_string();
                    return PolicyAction::Stop {
                        reason: if text.is_empty() {
                            "(empty reply)".into()
                        } else {
                            text
                        },
                    };
                }
                let first = calls.pop_front().expect("non-empty");
                self.pending = calls;
                first
            }
            Err(error) => PolicyAction::Stop {
                reason: format!("provider error: {error}"),
            },
        }
    }

    fn last_usage(&self) -> Option<(u32, u32)> {
        self.last_usage
    }
}
