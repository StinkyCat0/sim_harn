//! HMP wire objects. The frame enum is untagged because the four JSON-RPC
//! shapes are distinguished by which fields are present, exactly as the schema
//! says; each variant is closed against unknown fields.

use std::fmt;

use serde::de::{self, Deserialize, Deserializer};
use serde::ser::{Serialize, Serializer};
use serde::{Deserialize as DeserializeDerive, Serialize as SerializeDerive};
use serde_json::Value;

use crate::content_block::ContentBlock;
use crate::error_object::ErrorObject;
use crate::ids::{RunId, StepId};
use crate::tool_descriptor::{SideEffect, ToolDescriptor};

/// The literal `"2.0"`. Rejecting anything else here keeps a bad client from
/// producing a frame that the schema would reject.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RpcVersion;

impl Serialize for RpcVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("2.0")
    }
}

impl<'de> Deserialize<'de> for RpcVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if raw == "2.0" {
            Ok(RpcVersion)
        } else {
            Err(de::Error::custom(format!(
                "jsonrpc must be \"2.0\", got `{raw}`"
            )))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(untagged)]
pub enum RequestId {
    Num(i64),
    Str(String),
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RequestId::Num(n) => write!(f, "{n}"),
            RequestId::Str(s) => f.write_str(s),
        }
    }
}

impl From<i64> for RequestId {
    fn from(value: i64) -> Self {
        RequestId::Num(value)
    }
}

impl From<String> for RequestId {
    fn from(value: String) -> Self {
        RequestId::Str(value)
    }
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(deny_unknown_fields)]
pub struct RequestFrame {
    pub jsonrpc: RpcVersion,
    pub id: RequestId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(deny_unknown_fields)]
pub struct NotificationFrame {
    pub jsonrpc: RpcVersion,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(deny_unknown_fields)]
pub struct ResponseFrame {
    pub jsonrpc: RpcVersion,
    pub id: RequestId,
    pub result: Value,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(deny_unknown_fields)]
pub struct ErrorFrame {
    pub jsonrpc: RpcVersion,
    pub id: RequestId,
    pub error: ErrorObject,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(untagged)]
pub enum HmpFrame {
    Request(RequestFrame),
    Notification(NotificationFrame),
    Response(ResponseFrame),
    Error(ErrorFrame),
}

impl HmpFrame {
    pub fn is_notification(&self) -> bool {
        matches!(self, HmpFrame::Notification(_))
    }

    pub fn id(&self) -> Option<&RequestId> {
        match self {
            HmpFrame::Request(frame) => Some(&frame.id),
            HmpFrame::Response(frame) => Some(&frame.id),
            HmpFrame::Error(frame) => Some(&frame.id),
            HmpFrame::Notification(_) => None,
        }
    }
}

/// Empty capabilities object: the schema requires `tools: {}` on a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, SerializeDerive, DeserializeDerive)]
#[serde(deny_unknown_fields)]
pub struct ClientToolsCapability {}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientCapabilities {
    pub tools: ClientToolsCapability,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Implementation {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InitializeRequest {
    pub protocol_version: String,
    pub capabilities: ClientCapabilities,
    pub client_info: Implementation,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolsCapabilities {
    pub list_changed: bool,
    pub cancel: bool,
    pub progress: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerCapabilities {
    pub tools: ToolsCapabilities,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InitializeResult {
    pub protocol_version: String,
    pub capabilities: ServerCapabilities,
    pub server_info: Implementation,
    pub side_effects: Vec<SideEffect>,
    pub extension: String,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolsListResult {
    pub tools: Vec<ToolDescriptor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMeta {
    None,
    Granted,
    Denied,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarnessCallMeta {
    pub run_id: RunId,
    pub turn: u32,
    pub step_id: StepId,
    pub deadline_ms: u64,
    pub approval: ApprovalMeta,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCallMeta {
    pub harness: HarnessCallMeta,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCallParams {
    pub name: String,
    pub arguments: Value,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<ToolCallMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarnessResultMeta {
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub sandboxed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolResultMeta {
    pub harness: HarnessResultMeta,
}

#[derive(Clone, Debug, PartialEq, SerializeDerive, DeserializeDerive)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCallResult {
    pub content: Vec<ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    pub is_error: bool,
    #[serde(rename = "_meta")]
    pub meta: ToolResultMeta,
}
