//! Event log and session configuration.
//!
//! The log is append-only and the source of truth. Everything the model sees is
//! derived from it by `harness-context`, so assembly can be replayed and diffed.

use serde::{Deserialize, Serialize};

pub type Seq = u64;

/// One entry in the append-only session log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    User { text: String },
    Assistant { text: String },
    ToolCall { name: String, input: String },
    ToolResult { name: String, text: String },
    /// Short-term working state. Only the newest scratchpad is live.
    Scratchpad { text: String },
    /// A long-term memory write. Retrieval is not implemented yet; entries are
    /// assembled verbatim and in order.
    Memo { text: String, tags: Vec<String> },
    /// A recorded compaction: `covers` is replaced by `summary` in the prompt.
    /// Append-only, so a later turn cannot silently un-summarize old history.
    Compact { covers: Vec<Seq>, summary: String },
}

impl Event {
    pub fn kind(&self) -> &'static str {
        match self {
            Event::User { .. } => "user",
            Event::Assistant { .. } => "assistant",
            Event::ToolCall { .. } => "tool_call",
            Event::ToolResult { .. } => "tool_result",
            Event::Scratchpad { .. } => "scratchpad",
            Event::Memo { .. } => "memo",
            Event::Compact { .. } => "compact",
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Event::User { text }
            | Event::Assistant { text }
            | Event::ToolResult { text, .. }
            | Event::Scratchpad { text }
            | Event::Memo { text, .. } => text,
            Event::ToolCall { input, .. } => input,
            Event::Compact { summary, .. } => summary,
        }
    }

    pub fn tool_name(&self) -> Option<&str> {
        match self {
            Event::ToolCall { name, .. } | Event::ToolResult { name, .. } => Some(name),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoggedEvent {
    pub seq: Seq,
    pub at: i64,
    pub event: Event,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedText {
    pub name: String,
    pub text: String,
}

/// Everything that shapes assembly. Content-addressed together with the log, so
/// changing any field is a different plan by construction.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub model: String,
    /// Ceiling handed to the model, including the reply.
    pub budget_tokens: u32,
    /// Headroom kept free for the reply and the next tool round.
    pub reserve_tokens: u32,
    /// Per tool result. Oversize results are head/tail truncated before any
    /// dropping happens, because they carry the most signal per token.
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
    /// Tokens available to assembled context.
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
