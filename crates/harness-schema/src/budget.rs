//! Hard ceilings, shared by the run manifest, trace records, and bundles.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Budget {
    pub max_turns: u32,
    pub max_tool_calls: u32,
    pub max_context_tokens: u32,
    pub max_total_tokens: u32,
    pub max_seconds: u64,
    pub max_depth: u32,
    pub stall_after: u32,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_turns: 12,
            max_tool_calls: 24,
            max_context_tokens: 8192,
            max_total_tokens: 120_000,
            max_seconds: 120,
            max_depth: 2,
            stall_after: 3,
        }
    }
}
