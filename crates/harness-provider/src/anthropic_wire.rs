//! Anthropic Messages wire: content blocks out, `tool_use` blocks back.
//!
//! A Claude Pro/Max token is accepted only for requests that identify as
//! Claude Code, so subscription requests open the system prompt with that
//! identity line (and carry the matching headers, see `crate::headers`).

use harness_schema::ToolDescriptor;
use serde_json::{json, Value};

use crate::model_reply::{tokens, ModelReply};
use crate::provider_config::{AuthMode, ProviderConfig};

pub const CLAUDE_CODE_IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

pub fn tool(descriptor: &ToolDescriptor) -> Value {
    json!({
        "name": descriptor.name,
        "description": descriptor.description,
        "input_schema": descriptor.input_schema,
    })
}

pub fn request_body(config: &ProviderConfig, prompt: &str, tools: &[ToolDescriptor]) -> Value {
    let mut body = json!({
        "model": config.model,
        "max_tokens": config.max_tokens,
        "messages": [{ "role": "user", "content": prompt }],
        "tools": tools.iter().map(tool).collect::<Vec<_>>(),
    });
    if config.auth == AuthMode::Subscription {
        body["system"] = json!([{ "type": "text", "text": CLAUDE_CODE_IDENTITY }]);
    }
    body
}

pub fn parse_reply(body: &Value) -> Result<ModelReply, String> {
    let blocks = body
        .get("content")
        .and_then(Value::as_array)
        .ok_or("reply has no content blocks")?;
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => text.push_str(block.get("text").and_then(Value::as_str).unwrap_or("")),
            Some("tool_use") => {
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("tool_use block is missing name")?;
                calls.push((
                    name.to_string(),
                    block.get("input").cloned().unwrap_or_else(|| json!({})),
                ));
            }
            _ => {}
        }
    }
    Ok(ModelReply {
        text: text.trim().to_string(),
        tool_calls: calls,
        finish_reason: body
            .pointer("/stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        tokens_in: tokens(body.pointer("/usage/input_tokens")),
        tokens_out: tokens(body.pointer("/usage/output_tokens")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_input_schema_and_max_tokens() {
        let config = ProviderConfig::from_preset("anthropic").unwrap();
        let descriptor = ToolDescriptor {
            name: "shell".into(),
            title: "Shell".into(),
            description: "Run a command".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            side_effects: harness_schema::SideEffect::Exec,
            sandbox: harness_schema::SandboxClass::Required,
            approval: harness_schema::ApprovalClass::Policy,
            timeout_ms: 5000,
            version: "1".into(),
        };
        let body = request_body(&config, "do it", &[descriptor]);
        assert_eq!(body["model"], config.model);
        assert_eq!(body["max_tokens"], config.max_tokens);
        assert_eq!(body["messages"][0]["content"], "do it");
        assert_eq!(body["tools"][0]["name"], "shell");
        assert!(body["tools"][0].get("input_schema").is_some());
        assert!(body["tools"][0].get("parameters").is_none());
        assert!(body.get("system").is_none());

        let subscription = ProviderConfig::from_preset("claude-subscription").unwrap();
        let body = request_body(&subscription, "do it", &[]);
        assert_eq!(body["system"][0]["text"], CLAUDE_CODE_IDENTITY);
        assert_eq!(body["messages"][0]["content"], "do it");
    }

    #[test]
    fn parses_text_tool_use_and_usage() {
        let body = json!({
            "stop_reason": "max_tokens",
            "content": [
                { "type": "text", "text": "I will look. " },
                { "type": "tool_use", "id": "t1", "name": "read_file", "input": { "path": "x" } },
                { "type": "text", "text": "Done." }
            ],
            "usage": { "input_tokens": 21, "output_tokens": 9 }
        });
        let reply = parse_reply(&body).unwrap();
        assert!(reply.is_truncated());
        assert_eq!(reply.text, "I will look. Done.");
        assert_eq!(
            reply.tool_calls,
            vec![("read_file".to_string(), json!({ "path": "x" }))]
        );
        assert_eq!(reply.tokens_in, 21);
        assert_eq!(reply.tokens_out, 9);
    }
}
