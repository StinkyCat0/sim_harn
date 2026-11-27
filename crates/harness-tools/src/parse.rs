//! Extract tool calls from raw model output.
//!
//! Three shapes cover the providers and the text fallback:
//! - OpenAI-style `tool_calls` with `function.name` and string-or-object `arguments`
//! - Anthropic-style `content` blocks with `type: "tool_use"` and `input`
//! - a fenced block the model can emit when it has no native tool channel:
//!   ```tool read_file
//!   {"path": "src/lib.rs"}
//!   ```
//! A bare `{"name": ..., "arguments": ...}` object is accepted too.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::ToolError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    OpenAi,
    Anthropic,
    Fenced,
    Inline,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::OpenAi => "openai",
            Format::Anthropic => "anthropic",
            Format::Fenced => "fenced",
            Format::Inline => "inline",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ParsedCall {
    pub id: Option<String>,
    pub name: String,
    pub args: Value,
    pub format: Format,
}

pub fn parse_calls(text: &str) -> Result<Vec<ParsedCall>, ToolError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ToolError::Parse {
            message: "empty model output".into(),
        });
    }

    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        let calls = from_json(&value)?;
        if !calls.is_empty() {
            return Ok(calls);
        }
    }

    let calls = from_fences(trimmed)?;
    if !calls.is_empty() {
        return Ok(calls);
    }

    Err(ToolError::Parse {
        message:
            "no tool calls found; expected JSON `tool_calls`/`content` blocks or a ```tool <name> fence"
                .into(),
    })
}

fn from_json(value: &Value) -> Result<Vec<ParsedCall>, ToolError> {
    match value {
        Value::Object(obj) => {
            if let Some(calls) = obj.get("tool_calls") {
                let arr = calls.as_array().ok_or_else(|| ToolError::Parse {
                    message: "`tool_calls` must be an array".into(),
                })?;
                return arr.iter().map(openai_call).collect();
            }
            if let Some(blocks) = obj.get("content").and_then(Value::as_array) {
                let calls = anthropic_calls(blocks)?;
                if !calls.is_empty() {
                    return Ok(calls);
                }
            }
            if obj.contains_key("name") && (obj.contains_key("arguments") || obj.contains_key("input"))
            {
                return Ok(vec![inline_call(obj)?]);
            }
            Ok(Vec::new())
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let obj = item.as_object().ok_or_else(|| ToolError::Parse {
                    message: "array entries must be objects".into(),
                })?;
                out.push(inline_call(obj)?);
            }
            Ok(out)
        }
        _ => Ok(Vec::new()),
    }
}

fn openai_call(item: &Value) -> Result<ParsedCall, ToolError> {
    let obj = item.as_object().ok_or_else(|| ToolError::Parse {
        message: "`tool_calls` entries must be objects".into(),
    })?;
    let func = obj
        .get("function")
        .and_then(Value::as_object)
        .unwrap_or(obj);
    let name = func
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::Parse {
            message: "tool call is missing `function.name`".into(),
        })?;
    Ok(ParsedCall {
        id: obj.get("id").and_then(Value::as_str).map(str::to_string),
        name: name.to_string(),
        args: args_value(func.get("arguments"))?,
        format: Format::OpenAi,
    })
}

fn anthropic_calls(blocks: &[Value]) -> Result<Vec<ParsedCall>, ToolError> {
    let mut out = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let name = block
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::Parse {
                message: "`tool_use` block is missing `name`".into(),
            })?;
        out.push(ParsedCall {
            id: block.get("id").and_then(Value::as_str).map(str::to_string),
            name: name.to_string(),
            args: args_value(block.get("input"))?,
            format: Format::Anthropic,
        });
    }
    Ok(out)
}

fn inline_call(obj: &Map<String, Value>) -> Result<ParsedCall, ToolError> {
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::Parse {
            message: "tool call is missing `name`".into(),
        })?;
    Ok(ParsedCall {
        id: obj.get("id").and_then(Value::as_str).map(str::to_string),
        name: name.to_string(),
        args: args_value(obj.get("arguments").or_else(|| obj.get("input")))?,
        format: Format::Inline,
    })
}

/// Arguments arrive as a JSON object, a JSON-encoded string (OpenAI), or `null`.
fn args_value(value: Option<&Value>) -> Result<Value, ToolError> {
    match value {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(Value::String(raw)) if raw.trim().is_empty() => Ok(Value::Object(Map::new())),
        Some(Value::String(raw)) => serde_json::from_str(raw).map_err(|e| ToolError::Parse {
            message: format!("tool arguments are not valid JSON: {e}"),
        }),
        Some(other) => Ok(other.clone()),
    }
}

fn from_fences(text: &str) -> Result<Vec<ParsedCall>, ToolError> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let Some(rest) = line.trim().strip_prefix("```tool") else {
            continue;
        };
        let name = rest.trim();
        if name.is_empty() {
            return Err(ToolError::Parse {
                message: "a ```tool fence needs a tool name".into(),
            });
        }
        let mut body = String::new();
        let mut closed = false;
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                closed = true;
                break;
            }
            body.push_str(inner);
            body.push('\n');
        }
        if !closed {
            return Err(ToolError::Parse {
                message: format!("unterminated ```tool {name} fence"),
            });
        }
        let body = body.trim();
        let args = if body.is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(body).map_err(|e| ToolError::Parse {
                message: format!("invalid JSON arguments for `{name}`: {e}"),
            })?
        };
        out.push(ParsedCall {
            id: None,
            name: name.to_string(),
            args,
            format: Format::Fenced,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_openai_tool_calls_with_string_arguments() {
        let raw = r#"{
            "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}},
                {"id": "call_2", "type": "function", "function": {"name": "search", "arguments": {"pattern": "budget"}}}
            ]
        }"#;
        let calls = parse_calls(raw).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].args["path"], "a.rs");
        assert_eq!(calls[0].id.as_deref(), Some("call_1"));
        assert_eq!(calls[0].format, Format::OpenAi);
        assert_eq!(calls[1].args["pattern"], "budget");
    }

    #[test]
    fn parses_anthropic_content_blocks_and_skips_text() {
        let raw = r#"{
            "content": [
                {"type": "text", "text": "I'll look."},
                {"type": "tool_use", "id": "toolu_1", "name": "list_dir", "input": {"path": ".", "depth": 2}}
            ]
        }"#;
        let calls = parse_calls(raw).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "list_dir");
        assert_eq!(calls[0].args["depth"], 2);
        assert_eq!(calls[0].format, Format::Anthropic);
    }

    #[test]
    fn parses_fenced_calls() {
        let raw = "Reading first.\n```tool read_file\n{\"path\": \"crates/harness-core/src/lib.rs\", \"limit\": 40}\n```\n```tool search\n{\"pattern\": \"budget_tokens\"}\n```\n";
        let calls = parse_calls(raw).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].format, Format::Fenced);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[1].args["pattern"], "budget_tokens");
    }

    #[test]
    fn parses_inline_and_array_shapes() {
        let one = parse_calls(r#"{"name":"list_dir","arguments":{"path":"."}}"#).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].format, Format::Inline);

        let many = parse_calls(r#"[{"name":"a","arguments":{}},{"name":"b","input":{}}]"#).unwrap();
        assert_eq!(many.len(), 2);
        assert_eq!(many[1].name, "b");
    }

    #[test]
    fn rejects_unterminated_fence() {
        let err = parse_calls("```tool read_file\n{\"path\":\"a\"}\n").unwrap_err();
        assert!(matches!(err, ToolError::Parse { message } if message.contains("unterminated")));
    }

    #[test]
    fn rejects_bad_arguments_json() {
        let err = parse_calls("```tool read_file\n{not json}\n```").unwrap_err();
        assert!(matches!(err, ToolError::Parse { message } if message.contains("invalid JSON")));
    }

    #[test]
    fn rejects_output_without_calls() {
        let err = parse_calls("just a normal reply").unwrap_err();
        assert!(matches!(err, ToolError::Parse { .. }));
    }

    #[test]
    fn empty_arguments_become_an_empty_object() {
        let calls = parse_calls(r#"{"name":"list_dir"}"#).unwrap_err();
        assert!(matches!(calls, ToolError::Parse { .. }));

        let calls = parse_calls("```tool list_dir\n```").unwrap();
        assert!(calls[0].args.as_object().unwrap().is_empty());
    }
}
