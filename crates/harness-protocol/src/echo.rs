//! A provider for the protocol tests and `sim_harn tool-serve --provider echo`.
//! Two tools: one succeeds, one reports failure without an RPC error.

use harness_schema::{ApprovalClass, ContentBlock, SandboxClass, SideEffect, ToolDescriptor};
use serde_json::{json, Value};

use crate::harness_extensions::HarnessMeta;
use crate::tool_server::{ToolCallOutcome, ToolProvider};

pub struct EchoProvider;

fn echo_descriptor() -> ToolDescriptor {
    ToolDescriptor {
        name: "echo".into(),
        title: "Echo".into(),
        description: "Return the supplied text unchanged.".into(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["text"],
            "properties": { "text": { "type": "string" } }
        }),
        side_effects: SideEffect::Read,
        sandbox: SandboxClass::Optional,
        approval: ApprovalClass::Never,
        timeout_ms: 5000,
        version: "1.0.0".into(),
    }
}

fn fail_descriptor() -> ToolDescriptor {
    ToolDescriptor {
        name: "fail".into(),
        title: "Fail".into(),
        description: "Always reports a tool-level failure.".into(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        }),
        side_effects: SideEffect::Exec,
        sandbox: SandboxClass::Forbidden,
        approval: ApprovalClass::Policy,
        timeout_ms: 5000,
        version: "1.0.0".into(),
    }
}

impl ToolProvider for EchoProvider {
    fn list_tools(&self) -> Vec<ToolDescriptor> {
        vec![echo_descriptor(), fail_descriptor()]
    }

    fn call(
        &mut self,
        name: &str,
        arguments: &Value,
        _meta: Option<&HarnessMeta>,
    ) -> ToolCallOutcome {
        match name {
            "echo" => {
                let text = arguments
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                ToolCallOutcome {
                    content: vec![ContentBlock::text(text)],
                    structured: Some(json!({ "echoed": true })),
                    is_error: false,
                    exit_code: None,
                    sandboxed: false,
                    duration_ms: 0,
                    refusal: None,
                }
            }
            other => ToolCallOutcome {
                content: vec![ContentBlock::text(format!(
                    "failure requested via `{other}`"
                ))],
                structured: Some(json!({ "failed": true })),
                is_error: true,
                exit_code: Some(1),
                sandboxed: false,
                duration_ms: 0,
                refusal: None,
            },
        }
    }
}
