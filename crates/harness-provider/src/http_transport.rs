//! One blocking HTTP POST with a 10 minute ceiling, long enough for a reply
//! at the largest `maxTokens` a preset allows.
//!
//! Failures are strings because that is the transport contract; retryability
//! is encoded in the prefix (`HTTP 429: ...`, `transport: ...`) and decided in
//! `retry_policy`, so a fake transport can exercise the same policy.
//!
//! A `text/event-stream` reply (the ChatGPT Codex endpoint only streams) is
//! read to the end and returned as the array of its decoded `data:` events.

use std::time::Duration;

use serde_json::Value;

pub trait Transport: Send {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: &Value,
    ) -> Result<Value, String>;
}

pub struct Http;

impl Http {
    fn attempt(url: &str, headers: &[(&str, String)], body: &Value) -> Result<Value, String> {
        let mut request = ureq::post(url).timeout(Duration::from_secs(600));
        for (name, value) in headers {
            request = request.set(name, value);
        }
        match request.send_json(body) {
            Ok(response) if response.content_type() == "text/event-stream" => response
                .into_string()
                .map(|text| sse_events(&text))
                .map_err(|error| format!("transport: reading event stream: {error}")),
            Ok(response) => response
                .into_json::<Value>()
                .map_err(|error| format!("invalid JSON from provider: {error}")),
            Err(ureq::Error::Status(code, response)) => {
                let detail: String = response
                    .into_string()
                    .unwrap_or_default()
                    .chars()
                    .take(400)
                    .collect();
                Err(format!("HTTP {code}: {detail}"))
            }
            Err(ureq::Error::Transport(error)) => Err(format!("transport: {error}")),
        }
    }
}

/// The JSON `data:` payloads of an SSE body, in order. Multi-line data joins
/// with newlines; `[DONE]` and non-JSON payloads are dropped.
pub fn sse_events(text: &str) -> Value {
    let mut events = Vec::new();
    let mut data = String::new();
    let mut flush = |data: &mut String| {
        if let Ok(event) = serde_json::from_str::<Value>(data) {
            events.push(event);
        }
        data.clear();
    };
    for line in text.lines() {
        if line.is_empty() {
            flush(&mut data);
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    flush(&mut data);
    Value::Array(events)
}

impl Transport for Http {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: &Value,
    ) -> Result<Value, String> {
        Self::attempt(url, headers, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_is_a_send_transport() {
        fn assert_transport<T: Transport>() {}
        assert_transport::<Http>();
    }

    #[test]
    fn sse_bodies_decode_to_their_data_events() {
        let body = "event: response.created\ndata: {\"type\":\"a\"}\n\n\
                    : keep-alive\n\n\
                    data: {\"type\":\ndata: \"b\"}\n\n\
                    data: [DONE]\n";
        let events = sse_events(body);
        assert_eq!(events[0]["type"], "a");
        assert_eq!(events[1]["type"], "b");
        assert_eq!(events.as_array().unwrap().len(), 2);
    }
}
