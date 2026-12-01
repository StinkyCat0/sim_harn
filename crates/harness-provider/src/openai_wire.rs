//! OpenAI chat-completions wire. Also serves every OpenAI-compatible preset
//! (OpenRouter, Groq, DeepSeek, Mistral, xAI, Together, Ollama).

use harness_schema::ToolDescriptor;
use serde_json::{json, Value};

use crate::model_reply::{tokens, ModelReply};
use crate::provider_config::ProviderConfig;

pub fn tool(descriptor: &ToolDescriptor) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": descriptor.name,
            "description": descriptor.description,
            "parameters": descriptor.input_schema,
        }
    })
}

pub fn request_body(config: &ProviderConfig, prompt: &str, tools: &[ToolDescriptor]) -> Value {
    json!({
        "model": config.model,
        "messages": [{ "role": "user", "content": prompt }],
        "tools": tools.iter().map(tool).collect::<Vec<_>>(),
        "tool_choice": "auto",
        "max_tokens": config.max_tokens,
        "stream": false,
    })
}

pub fn parse_reply(body: &Value) -> Result<ModelReply, String> {
    let message = body
        .pointer("/choices/0/message")
        .ok_or("reply has no choices[0].message")?;
    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut calls = Vec::new();
    if let Some(list) = message.get("tool_calls").and_then(Value::as_array) {
        for call in list {
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .ok_or("tool call is missing function.name")?;
            let args = match call.pointer("/function/arguments") {
                Some(Value::String(raw)) if raw.trim().is_empty() => json!({}),
                Some(Value::String(raw)) => serde_json::from_str(raw)
                    .map_err(|error| format!("arguments for `{name}`: {error}"))?,
                Some(other) => other.clone(),
                None => json!({}),
            };
            calls.push((name.to_string(), args));
        }
    }
    Ok(ModelReply {
        text,
        tool_calls: calls,
        finish_reason: body
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        tokens_in: tokens(body.pointer("/usage/prompt_tokens")),
        tokens_out: tokens(body.pointer("/usage/completion_tokens")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::preset;
    use crate::provider_config::ProviderKind;

    fn descriptor() -> ToolDescriptor {
        ToolDescriptor {
            name: "read_file".into(),
            title: "Read file".into(),
            description: "Read a file".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"],
                "additionalProperties": false,
            }),
            side_effects: harness_schema::SideEffect::Read,
            sandbox: harness_schema::SandboxClass::Optional,
            approval: harness_schema::ApprovalClass::Never,
            timeout_ms: 1000,
            version: "1".into(),
        }
    }

    #[test]
    fn deepseek_request_shape_is_openai_compatible() {
        let mut config = ProviderConfig::from_preset("deepseek").unwrap();
        config.api_key = "sk-deep".into();
        assert_eq!(config.kind, ProviderKind::OpenAi);
        assert_eq!(preset("deepseek").unwrap().base_url, config.base_url);

        let body = request_body(&config, "hello", &[descriptor()]);
        assert_eq!(body["model"], "deepseek-chat");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hello");
        assert_eq!(body["max_tokens"], 8192);
        let function = &body["tools"][0]["function"];
        assert_eq!(function["name"], "read_file");
        assert_eq!(function["parameters"]["required"][0], "path");
        assert!(body.get("tool_choice").is_some());
    }

    #[test]
    fn parses_openai_reply_with_tool_calls_and_usage() {
        let body = json!({
            "choices": [{
                "finish_reason": "length",
                "message": {
                    "content": "reading it",
                    "tool_calls": [{
                        "function": {
                            "name": "read_file",
                            "arguments": "{\"path\":\"a.txt\"}"
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 7 }
        });
        let reply = parse_reply(&body).unwrap();
        assert!(reply.is_truncated());
        assert_eq!(reply.text, "reading it");
        assert_eq!(
            reply.tool_calls,
            vec![("read_file".to_string(), json!({ "path": "a.txt" }))]
        );
        assert_eq!(reply.tokens_in, 11);
        assert_eq!(reply.tokens_out, 7);
    }

    #[test]
    fn rejects_a_reply_without_a_message() {
        assert!(parse_reply(&json!({})).is_err());
    }
}
