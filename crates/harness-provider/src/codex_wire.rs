//! ChatGPT subscription wire: the Codex Responses endpoint
//! (`chatgpt.com/backend-api/codex/responses`). It only streams, so the
//! transport hands back the decoded SSE events; the reply is assembled from
//! `response.output_item.done` items, falling back to the terminal
//! `response.completed` payload.

use harness_schema::ToolDescriptor;
use serde_json::{json, Value};

use crate::model_reply::{tokens, ModelReply};
use crate::provider_config::ProviderConfig;

/// The endpoint requires non-empty instructions; the task itself is the user
/// message, exactly as on the other wires.
pub const INSTRUCTIONS: &str =
    "You are a coding agent. Follow the user's instructions and call the provided tools when they help.";

pub fn tool(descriptor: &ToolDescriptor) -> Value {
    json!({
        "type": "function",
        "name": descriptor.name,
        "description": descriptor.description,
        "parameters": descriptor.input_schema,
        "strict": false,
    })
}

/// No token ceiling: the endpoint rejects `max_output_tokens`.
pub fn request_body(config: &ProviderConfig, prompt: &str, tools: &[ToolDescriptor]) -> Value {
    json!({
        "model": config.model,
        "instructions": INSTRUCTIONS,
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": prompt }],
        }],
        "tools": tools.iter().map(tool).collect::<Vec<_>>(),
        "tool_choice": "auto",
        "store": false,
        "stream": true,
    })
}

/// `body` is the SSE event array from the transport, or a plain response
/// object.
pub fn parse_reply(body: &Value) -> Result<ModelReply, String> {
    let (items, response) = match body {
        Value::Array(events) => collect_events(events)?,
        response => (Vec::new(), response.clone()),
    };
    let items = if items.is_empty() {
        response
            .get("output")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    } else {
        items
    };

    let mut text = String::new();
    let mut calls = Vec::new();
    for item in &items {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                for part in item
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if part.get("type").and_then(Value::as_str) == Some("output_text") {
                        text.push_str(part.get("text").and_then(Value::as_str).unwrap_or(""));
                    }
                }
            }
            Some("function_call") => {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or("function_call item is missing name")?;
                let args = match item.get("arguments") {
                    Some(Value::String(raw)) if raw.trim().is_empty() => json!({}),
                    Some(Value::String(raw)) => serde_json::from_str(raw)
                        .map_err(|error| format!("arguments for `{name}`: {error}"))?,
                    Some(other) => other.clone(),
                    None => json!({}),
                };
                calls.push((name.to_string(), args));
            }
            _ => {}
        }
    }
    Ok(ModelReply {
        text: text.trim().to_string(),
        tool_calls: calls,
        finish_reason: match response
            .pointer("/incomplete_details/reason")
            .and_then(Value::as_str)
        {
            Some("max_output_tokens") => Some("length".into()),
            _ => response
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        tokens_in: tokens(response.pointer("/usage/input_tokens")),
        tokens_out: tokens(response.pointer("/usage/output_tokens")),
    })
}

/// Completed output items in stream order, plus the terminal response.
fn collect_events(events: &[Value]) -> Result<(Vec<Value>, Value), String> {
    let mut items = Vec::new();
    for event in events {
        match event.get("type").and_then(Value::as_str) {
            Some("response.output_item.done") => {
                if let Some(item) = event.get("item") {
                    items.push(item.clone());
                }
            }
            Some("response.completed" | "response.done" | "response.incomplete") => {
                let response = event.get("response").cloned().unwrap_or(Value::Null);
                return Ok((items, response));
            }
            Some("response.failed") => {
                return Err(failure(event.pointer("/response/error"), "response failed"));
            }
            Some("error") => return Err(failure(Some(event), "stream error")),
            _ => {}
        }
    }
    Err("stream ended before response.completed".into())
}

fn failure(error: Option<&Value>, fallback: &str) -> String {
    let message = error
        .and_then(|error| {
            error
                .get("message")
                .or_else(|| error.pointer("/error/message"))
        })
        .and_then(Value::as_str)
        .unwrap_or(fallback);
    format!("codex: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_a_streamed_stateless_responses_call() {
        let config = ProviderConfig::from_preset("chatgpt-subscription").unwrap();
        let descriptor = ToolDescriptor {
            name: "read_file".into(),
            title: "Read file".into(),
            description: "Read a file".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            side_effects: harness_schema::SideEffect::Read,
            sandbox: harness_schema::SandboxClass::Optional,
            approval: harness_schema::ApprovalClass::Never,
            timeout_ms: 1000,
            version: "1".into(),
        };
        let body = request_body(&config, "hello", &[descriptor]);
        assert_eq!(body["model"], config.model);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert!(!body["instructions"].as_str().unwrap().is_empty());
        assert_eq!(body["input"][0]["content"][0]["text"], "hello");
        assert_eq!(body["tools"][0]["name"], "read_file");
        assert!(body["tools"][0].get("parameters").is_some());
        assert!(body.get("max_output_tokens").is_none());
    }

    #[test]
    fn parses_streamed_items_and_usage() {
        let events = json!([
            { "type": "response.created", "response": {} },
            { "type": "response.output_item.done", "item": {
                "type": "message",
                "content": [{ "type": "output_text", "text": "reading it" }]
            }},
            { "type": "response.output_item.done", "item": {
                "type": "function_call",
                "name": "read_file",
                "arguments": "{\"path\":\"a.txt\"}"
            }},
            { "type": "response.completed", "response": {
                "output": [],
                "usage": { "input_tokens": 12, "output_tokens": 5 }
            }}
        ]);
        let reply = parse_reply(&events).unwrap();
        assert_eq!(reply.text, "reading it");
        assert_eq!(
            reply.tool_calls,
            vec![("read_file".to_string(), json!({ "path": "a.txt" }))]
        );
        assert_eq!(reply.tokens_in, 12);
        assert_eq!(reply.tokens_out, 5);
    }

    #[test]
    fn falls_back_to_the_completed_output() {
        let events = json!([{ "type": "response.completed", "response": {
            "output": [{ "type": "message", "content": [{ "type": "output_text", "text": "ok" }] }],
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        }}]);
        assert_eq!(parse_reply(&events).unwrap().text, "ok");
    }

    #[test]
    fn an_incomplete_response_reports_truncation() {
        let events = json!([{ "type": "response.incomplete", "response": {
            "status": "incomplete",
            "incomplete_details": { "reason": "max_output_tokens" },
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        }}]);
        assert!(parse_reply(&events).unwrap().is_truncated());
    }

    #[test]
    fn surfaces_failures_and_truncated_streams() {
        let failed = json!([{ "type": "response.failed", "response": {
            "error": { "message": "model not supported" }
        }}]);
        assert!(parse_reply(&failed)
            .unwrap_err()
            .contains("model not supported"));
        let truncated = json!([{ "type": "response.created", "response": {} }]);
        assert!(parse_reply(&truncated).is_err());
    }
}
