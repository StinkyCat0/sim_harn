//! Harness bundles: the mutable artifact SIM proposes edits against.

use serde::{Deserialize, Serialize};

use crate::budget::Budget;
use crate::ids::BundleId;
use crate::tool_descriptor::ToolDescriptor;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptPolicy {
    pub system_file: String,
    pub task_template: String,
    pub stop_rule: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareKind {
    Context,
    Guard,
    Verification,
    Redaction,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MiddlewareConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Middleware {
    pub id: String,
    pub kind: MiddlewareKind,
    pub config: MiddlewareConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarnessBundle {
    pub v: u32,
    pub id: BundleId,
    pub domain: String,
    pub prompt_policy: PromptPolicy,
    pub tool_catalog: Vec<ToolDescriptor>,
    pub middleware: Vec<Middleware>,
    pub budget: Budget,
    pub editable_surface: Vec<String>,
}
