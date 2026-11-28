//! The context plan: what the model sees, and the fate of everything else.

use serde::{Deserialize, Serialize};

use crate::ids::{HarnessDigest, RunId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    System,
    Rules,
    Task,
    Memo,
    Scratchpad,
    User,
    Assistant,
    ToolCall,
    ToolResult,
    Summary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Pinned,
    Recent,
    Normal,
    Low,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Fate {
    Included,
    Truncated { dropped: u32 },
    Dropped { reason: String },
    Summarized { into: String },
}

impl Fate {
    pub fn included(&self) -> bool {
        matches!(self, Fate::Included | Fate::Truncated { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Segment {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub source: Source,
    pub label: String,
    pub priority: Priority,
    pub tokens: u32,
    pub original_tokens: u32,
    pub fate: Fate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanStats {
    pub events: u32,
    pub included: u32,
    pub dropped: u32,
    pub truncated: u32,
    pub compacted: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextPlan {
    pub v: u32,
    pub run_id: RunId,
    pub turn: u32,
    pub budget_tokens: u32,
    pub reserve_tokens: u32,
    pub effective_tokens: u32,
    pub used_tokens: u32,
    pub prompt_digest: HarnessDigest,
    pub segments: Vec<Segment>,
    pub stats: PlanStats,
    pub compile_micros: u64,
}
