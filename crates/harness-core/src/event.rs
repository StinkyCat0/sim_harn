//! The append-only event log is the source of truth. Everything the model
//! sees is derived from it, so a run can be replayed and diffed.

use serde::{Deserialize, Serialize};

pub type Seq = u64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    ToolCall {
        name: String,
        input: String,
    },
    ToolResult {
        name: String,
        text: String,
    },
    /// Short-term working state. Only the newest scratchpad is live.
    Scratchpad {
        text: String,
    },
    /// Long-term memory. Retrieval is not implemented; entries assemble in
    /// order, verbatim.
    Memo {
        text: String,
        tags: Vec<String>,
    },
    /// A recorded compaction: `covers` is replaced by `summary` in the prompt.
    /// Append-only, so a later turn cannot silently un-summarize history.
    Compact {
        covers: Vec<Seq>,
        summary: String,
    },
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoggedEvent {
    pub seq: Seq,
    pub at: i64,
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedText {
    pub name: String,
    pub text: String,
}
