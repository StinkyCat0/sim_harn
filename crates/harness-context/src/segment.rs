//! One segment of the assembled prompt, plus the fate of the source event.
//! `text` stays in memory and is deliberately absent from the serialized plan:
//! the wire object records budget decisions, not prompt bytes.

use harness_core::Seq;
use harness_schema::{Fate, Priority, Source};

#[derive(Clone, Debug)]
pub struct Segment {
    pub id: String,
    pub seq: Option<Seq>,
    pub source: Source,
    pub label: String,
    pub text: String,
    pub tokens: u32,
    /// Tokens before head/tail truncation, for "6104 → 1200" display.
    pub original_tokens: u32,
    pub priority: Priority,
    pub fate: Fate,
}

impl Segment {
    pub fn new(
        id: impl Into<String>,
        source: Source,
        label: impl Into<String>,
        text: &str,
        priority: Priority,
    ) -> Self {
        let tokens = crate::token_estimate::count(text);
        Self {
            id: id.into(),
            seq: None,
            source,
            label: label.into(),
            text: text.to_string(),
            tokens,
            original_tokens: tokens,
            priority,
            fate: Fate::Included,
        }
    }

    pub fn included(&self) -> bool {
        self.fate.included()
    }

    pub fn wire(&self) -> harness_schema::Segment {
        harness_schema::Segment {
            id: self.id.clone(),
            seq: self.seq,
            source: self.source,
            label: self.label.clone(),
            priority: self.priority,
            tokens: self.tokens,
            original_tokens: self.original_tokens,
            fate: self.fate.clone(),
        }
    }
}

pub fn source_label(source: Source) -> &'static str {
    match source {
        Source::System => "system",
        Source::Rules => "rules",
        Source::Task => "task",
        Source::Memo => "memory",
        Source::Scratchpad => "scratchpad",
        Source::User => "user",
        Source::Assistant => "assistant",
        Source::ToolCall => "tool call",
        Source::ToolResult => "tool result",
        Source::Summary => "compacted",
    }
}
