//! The one reply shape all three wires normalize into.

use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelReply {
    pub text: String,
    /// Tool calls in the order the model emitted them. Arguments are decoded
    /// JSON, never the raw string a wire happened to carry.
    pub tool_calls: Vec<(String, Value)>,
    pub tokens_in: u32,
    pub tokens_out: u32,
}

/// Best-effort token count from a usage field; absence is zero, not an error.
pub(crate) fn tokens(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .map(|count| count.min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}
