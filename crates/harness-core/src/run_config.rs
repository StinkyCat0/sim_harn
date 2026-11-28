//! Everything that shapes context assembly. Content-addressed with the log:
//! changing any field is a different plan by construction.

use serde::{Deserialize, Serialize};

use crate::event::{NamedText, Seq};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub model: String,
    /// Ceiling handed to the model, including the reply.
    pub budget_tokens: u32,
    /// Headroom kept free for the reply and the next tool round.
    pub reserve_tokens: u32,
    /// Per tool result. Oversize results are head/tail truncated before any
    /// dropping happens.
    pub max_tool_tokens: u32,
    /// History segments collapsed into one summary per compaction step.
    pub summarize_batch: usize,
    pub summary_max_tokens: u32,
    /// Newest history segments that are never summarized or dropped.
    pub keep_recent: usize,
    pub system_prompt: String,
    pub task: String,
    pub rules: Vec<NamedText>,
    /// `Seq`s the user pinned: never truncated away or summarized.
    pub pins: Vec<Seq>,
}

impl Config {
    pub fn effective_budget(&self) -> u32 {
        self.budget_tokens.saturating_sub(self.reserve_tokens)
    }

    pub fn is_pinned(&self, seq: Seq) -> bool {
        self.pins.binary_search(&seq).is_ok()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: "claude-sonnet-4.5".into(),
            budget_tokens: 2560,
            reserve_tokens: 512,
            max_tool_tokens: 1200,
            summarize_batch: 6,
            summary_max_tokens: 220,
            keep_recent: 4,
            system_prompt: String::new(),
            task: String::new(),
            rules: Vec::new(),
            pins: Vec::new(),
        }
    }
}
