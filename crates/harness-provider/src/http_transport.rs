//! One blocking HTTP POST with a 120 second ceiling.
//!
//! Failures are strings because that is the transport contract; retryability
//! is encoded in the prefix (`HTTP 429: ...`, `transport: ...`) and decided in
//! `retry_policy`, so a fake transport can exercise the same policy.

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
        let mut request = ureq::post(url).timeout(Duration::from_secs(120));
        for (name, value) in headers {
            request = request.set(name, value);
        }
        match request.send_json(body) {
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
}
