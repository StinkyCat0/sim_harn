//! The one reply shape all three wires normalize into.

use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelReply {
    pub text: String,
    /// Tool calls in the order the model emitted them. Arguments are decoded
    /// JSON, never the raw string a wire happened to carry.
    pub tool_calls: Vec<(String, Value)>,
    /// The wire's stop reason (`finish_reason`, `stop_reason`, `finishReason`),
    /// normalized only as far as the protocol reports it.
    pub finish_reason: Option<String>,
    pub tokens_in: u32,
    pub tokens_out: u32,
}

impl ModelReply {
    /// True when the provider stopped because it hit the reply ceiling; the
    /// text is a prefix of what the model intended to say.
    pub fn is_truncated(&self) -> bool {
        matches!(
            self.finish_reason.as_deref(),
            Some("length" | "max_tokens" | "MAX_TOKENS" | "incomplete")
        )
    }
}

/// Best-effort token count from a usage field; absence is zero, not an error.
pub(crate) fn tokens(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .map(|count| count.min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(reason: Option<&str>) -> ModelReply {
        ModelReply {
            finish_reason: reason.map(str::to_string),
            ..ModelReply::default()
        }
    }

    #[test]
    fn recognizes_each_protocols_reply_ceiling() {
        assert!(reply(Some("length")).is_truncated());
        assert!(reply(Some("max_tokens")).is_truncated());
        assert!(reply(Some("MAX_TOKENS")).is_truncated());
        assert!(reply(Some("incomplete")).is_truncated());
    }

    #[test]
    fn a_normal_stop_is_not_truncation() {
        assert!(!reply(Some("stop")).is_truncated());
        assert!(!reply(Some("end_turn")).is_truncated());
        assert!(!reply(None).is_truncated());
    }
}
