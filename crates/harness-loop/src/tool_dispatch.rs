//! Tool dispatch from the loop's side: one call, one normalized outcome. The
//! provider seam makes a built-in tool and an external HMP server identical.

use harness_protocol::tool_server::{Refusal, ToolProvider};
use harness_protocol::HarnessMeta;
use harness_schema::ContentBlock;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct DispatchResult {
    pub text: String,
    pub is_error: bool,
    pub exit_code: Option<i32>,
    pub sandboxed: bool,
    pub duration_ms: u64,
}

pub fn dispatch(
    provider: &mut dyn ToolProvider,
    name: &str,
    arguments: &Value,
    meta: Option<&HarnessMeta>,
) -> DispatchResult {
    let outcome = provider.call(name, arguments, meta);
    let text = join_content(&outcome.content);
    if let Some(refusal) = outcome.refusal {
        return DispatchResult {
            text: refusal_text(refusal),
            is_error: true,
            exit_code: None,
            sandboxed: outcome.sandboxed,
            duration_ms: outcome.duration_ms,
        };
    }
    DispatchResult {
        text,
        is_error: outcome.is_error,
        exit_code: outcome.exit_code,
        sandboxed: outcome.sandboxed,
        duration_ms: outcome.duration_ms,
    }
}

fn join_content(blocks: &[ContentBlock]) -> String {
    let mut parts = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            ContentBlock::Text { text } => parts.push(text.clone()),
            ContentBlock::Json { json } => {
                parts.push(serde_json::to_string(json).unwrap_or_default())
            }
        }
    }
    if parts.is_empty() {
        "(no output)".into()
    } else {
        parts.join("\n")
    }
}

fn refusal_text(refusal: Refusal) -> String {
    match refusal {
        Refusal::GuardDenied(detail) => format!("guard denied: {detail}"),
        Refusal::ApprovalRequired(detail) => format!("approval required: {detail}"),
        Refusal::SandboxUnavailable(detail) => format!("sandbox unavailable: {detail}"),
        Refusal::Mcp(detail) => format!("mcp tool failed: {detail}"),
    }
}
