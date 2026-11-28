//! JSON-RPC frames. Parsing validates against `hmp/frame.schema.json` first,
//! so an unknown field or a wrong id type never reaches the dispatcher.

use std::fmt;

use harness_schema::{schema_document, validate, RequestId};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i32) -> Self {
        Self {
            code,
            message: default_message(code).to_string(),
            data: Some(json!({ "kind": super::error_codes::kind(code) })),
        }
    }

    pub fn with_detail(code: i32, message: impl Into<String>, detail: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(json!({
                "kind": super::error_codes::kind(code),
                "detail": detail
            })),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("code".into(), json!(self.code));
        object.insert("message".into(), json!(self.message));
        if let Some(data) = &self.data {
            object.insert("data".into(), data.clone());
        }
        Value::Object(object)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Request {
        id: RequestId,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Response {
        id: RequestId,
        result: Value,
    },
    Error {
        id: RequestId,
        error: RpcError,
    },
}

impl Frame {
    pub fn response(id: RequestId, result: Value) -> Self {
        Frame::Response { id, result }
    }

    pub fn error(id: RequestId, error: RpcError) -> Self {
        Frame::Error { id, error }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    NotJson(String),
    Invalid(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::NotJson(message) => write!(f, "not JSON: {message}"),
            FrameError::Invalid(message) => write!(f, "invalid frame: {message}"),
        }
    }
}

/// Parse one line (without the trailing LF). The schema is the contract.
pub fn parse_line(line: &str) -> Result<Frame, FrameError> {
    let value: Value =
        serde_json::from_str(line).map_err(|error| FrameError::NotJson(error.to_string()))?;
    let frame_schema =
        schema_document::document("hmp/frame.schema.json").expect("frame schema is embedded");
    if let Err(errors) = validate(&frame_schema, &value) {
        let first = errors
            .first()
            .map(|error| format!("{} at {}: {}", error.keyword, error.pointer, error.message))
            .unwrap_or_else(|| "unknown validation failure".into());
        return Err(FrameError::Invalid(first));
    }

    let object = value.as_object().expect("schema required an object");
    let id = object
        .get("id")
        .and_then(|id| serde_json::from_value::<RequestId>(id.clone()).ok());
    let params = object.get("params").cloned();

    if let Some(method) = object.get("method").and_then(Value::as_str) {
        let method = method.to_string();
        return Ok(match id {
            Some(id) => Frame::Request { id, method, params },
            None => Frame::Notification { method, params },
        });
    }

    let id = id.ok_or_else(|| FrameError::Invalid("response without an id".into()))?;
    if let Some(error) = object.get("error") {
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .ok_or_else(|| FrameError::Invalid("error without a code".into()))?
            as i32;
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let data = error.get("data").cloned();
        return Ok(Frame::Error {
            id,
            error: RpcError {
                code,
                message,
                data,
            },
        });
    }
    if let Some(result) = object.get("result") {
        return Ok(Frame::Response {
            id,
            result: result.clone(),
        });
    }
    Err(FrameError::Invalid(
        "frame has no method, result, or error".into(),
    ))
}

/// One line, LF not included. The transport appends the terminator.
pub fn to_line(frame: &Frame) -> String {
    let value = match frame {
        Frame::Request { id, method, params } => {
            let mut object = serde_json::Map::new();
            object.insert("jsonrpc".into(), json!("2.0"));
            object.insert(
                "id".into(),
                serde_json::to_value(id).expect("id serializes"),
            );
            object.insert("method".into(), json!(method));
            if let Some(params) = params {
                object.insert("params".into(), params.clone());
            }
            Value::Object(object)
        }
        Frame::Notification { method, params } => {
            let mut object = serde_json::Map::new();
            object.insert("jsonrpc".into(), json!("2.0"));
            object.insert("method".into(), json!(method));
            if let Some(params) = params {
                object.insert("params".into(), params.clone());
            }
            Value::Object(object)
        }
        Frame::Response { id, result } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
        Frame::Error { id, error } => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": error.to_json(),
        }),
    };
    serde_json::to_string(&value).expect("frame serializes")
}

fn default_message(code: i32) -> &'static str {
    match code {
        super::error_codes::PARSE => "parse error",
        super::error_codes::INVALID_REQUEST => "invalid request",
        super::error_codes::METHOD_NOT_FOUND => "method not found",
        super::error_codes::INVALID_PARAMS => "invalid params",
        super::error_codes::INTERNAL => "internal error",
        super::error_codes::GUARD_DENIED => "guard denied the call",
        super::error_codes::APPROVAL_REQUIRED => "approval required",
        super::error_codes::TOOL_NOT_FOUND => "unknown tool",
        super::error_codes::INVALID_ARGUMENTS => "invalid arguments",
        super::error_codes::BUDGET_EXHAUSTED => "budget exhausted",
        super::error_codes::SANDBOX_UNAVAILABLE => "sandbox unavailable",
        super::error_codes::TIMEOUT => "timed out",
        super::error_codes::CANCELLED => "cancelled",
        super::error_codes::NOT_INITIALIZED => "call initialize first",
        _ => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_shapes_round_trip() {
        let frames = [
            Frame::Request {
                id: RequestId::Num(1),
                method: "tools/list".into(),
                params: None,
            },
            Frame::Notification {
                method: "notifications/cancelled".into(),
                params: Some(json!({"requestId": 1})),
            },
            Frame::Response {
                id: RequestId::Str("a".into()),
                result: json!({"tools": []}),
            },
            Frame::Error {
                id: RequestId::Num(2),
                error: RpcError::new(super::super::error_codes::TOOL_NOT_FOUND),
            },
        ];
        for frame in frames {
            let line = to_line(&frame);
            assert_eq!(parse_line(&line).unwrap(), frame);
        }
    }

    #[test]
    fn rejects_unknown_fields_and_bad_version() {
        assert!(parse_line(r#"{"jsonrpc":"2.0","id":1,"method":"ping","x":1}"#).is_err());
        assert!(parse_line(r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#).is_err());
        assert!(parse_line(r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#).is_err());
    }
}
