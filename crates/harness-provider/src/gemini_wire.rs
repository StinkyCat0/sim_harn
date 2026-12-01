//! Gemini generateContent wire: parts out, `functionCall` parts back.

use harness_schema::ToolDescriptor;
use serde_json::{json, Value};

use crate::model_reply::{tokens, ModelReply};
use crate::provider_config::ProviderConfig;

pub fn tool(descriptor: &ToolDescriptor) -> Value {
    json!({
        "name": descriptor.name,
        "description": descriptor.description,
        "parameters": descriptor.input_schema,
    })
}

pub fn request_body(config: &ProviderConfig, prompt: &str, tools: &[ToolDescriptor]) -> Value {
    json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "tools": [{ "functionDeclarations": tools.iter().map(tool).collect::<Vec<_>>() }],
        "generationConfig": { "maxOutputTokens": config.max_tokens },
    })
}

pub fn parse_reply(body: &Value) -> Result<ModelReply, String> {
    let parts = body
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .ok_or("reply has no candidates[0].content.parts")?;
    let mut text = String::new();
    let mut calls = Vec::new();
    for part in parts {
        if let Some(chunk) = part.get("text").and_then(Value::as_str) {
            text.push_str(chunk);
        }
        if let Some(call) = part.get("functionCall") {
            let name = call
                .get("name")
                .and_then(Value::as_str)
                .ok_or("functionCall is missing name")?;
            calls.push((
                name.to_string(),
                call.get("args").cloned().unwrap_or_else(|| json!({})),
            ));
        }
    }
    Ok(ModelReply {
        text: text.trim().to_string(),
        tool_calls: calls,
        finish_reason: body
            .pointer("/candidates/0/finishReason")
            .and_then(Value::as_str)
            .map(str::to_string),
        tokens_in: tokens(body.pointer("/usageMetadata/promptTokenCount")),
        tokens_out: tokens(body.pointer("/usageMetadata/candidatesTokenCount")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_function_declarations() {
        let config = ProviderConfig::from_preset("gemini").unwrap();
        let descriptor = ToolDescriptor {
            name: "search".into(),
            title: "Search".into(),
            description: "Search files".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            side_effects: harness_schema::SideEffect::Read,
            sandbox: harness_schema::SandboxClass::Optional,
            approval: harness_schema::ApprovalClass::Never,
            timeout_ms: 1000,
            version: "1".into(),
        };
        let body = request_body(&config, "find it", &[descriptor]);
        assert_eq!(body["contents"][0]["parts"][0]["text"], "find it");
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["name"],
            "search"
        );
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 8192);
    }

    #[test]
    fn parses_function_call_and_usage() {
        let body = json!({
            "candidates": [{
                "finishReason": "MAX_TOKENS",
                "content": {
                    "parts": [
                        { "text": "looking" },
                        { "functionCall": { "name": "read_file", "args": { "path": "a" } } }
                    ]
                }
            }],
            "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 13 }
        });
        let reply = parse_reply(&body).unwrap();
        assert!(reply.is_truncated());
        assert_eq!(reply.text, "looking");
        assert_eq!(
            reply.tool_calls,
            vec![("read_file".to_string(), json!({ "path": "a" }))]
        );
        assert_eq!(reply.tokens_in, 5);
        assert_eq!(reply.tokens_out, 13);
    }
}
