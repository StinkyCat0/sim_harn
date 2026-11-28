//! Retry policy and completion entry points.
//!
//! Three attempts, retrying only what can succeed later: HTTP 429, HTTP 5xx,
//! and transport failures. Delays are 500 ms then 1000 ms (500 ms x 2^n).

use std::fmt;
use std::time::Duration;

use harness_schema::ToolDescriptor;
use serde_json::Value;

use crate::http_transport::{Http, Transport};
use crate::model_reply::ModelReply;
use crate::provider_config::ProviderConfig;
use crate::subscription::{credential, Subscription};
use crate::{endpoint, headers, parse_reply, request_body};

pub const MAX_ATTEMPTS: usize = 3;
pub const BASE_DELAY_MS: u64 = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderError {
    pub message: String,
}

impl ProviderError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

impl From<String> for ProviderError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for ProviderError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

/// 500 ms, 1000 ms, 2000 ms, ...
pub fn delay_ms(attempt: u32) -> u64 {
    BASE_DELAY_MS.saturating_mul(1u64 << attempt.min(31))
}

pub fn is_retryable(message: &str) -> bool {
    if message.starts_with("transport:") {
        return true;
    }
    if let Some(rest) = message.strip_prefix("HTTP ") {
        let code: u16 = rest
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .parse()
            .unwrap_or(0);
        return code == 429 || (500..=599).contains(&code);
    }
    false
}

pub fn complete_with(
    transport: &dyn Transport,
    config: &ProviderConfig,
    prompt: &str,
    tools: &[ToolDescriptor],
) -> Result<ModelReply, ProviderError> {
    let credential = credential(config, transport).map_err(ProviderError::new)?;
    let body = request_body(config.kind, config, prompt, tools);
    let raw = post_with_retry(
        transport,
        &endpoint(config),
        &headers(config, &credential),
        &body,
    )
    .map_err(|error| match Subscription::for_config(config) {
        // A revoked or signed-out subscription: say how to recover.
        Some(subscription) if error.message.starts_with("HTTP 401") => {
            ProviderError::new(format!("{}; {}", error.message, subscription.login_hint()))
        }
        _ => error,
    })?;
    parse_reply(config.kind, &raw).map_err(ProviderError::new)
}

pub fn complete(
    config: &ProviderConfig,
    prompt: &str,
    tools: &[ToolDescriptor],
) -> Result<ModelReply, ProviderError> {
    complete_with(&Http, config, prompt, tools)
}

fn post_with_retry(
    transport: &dyn Transport,
    url: &str,
    headers: &[(&str, String)],
    body: &Value,
) -> Result<Value, ProviderError> {
    let mut last = String::new();
    for attempt in 0..MAX_ATTEMPTS {
        match transport.post_json(url, headers, body) {
            Ok(value) => return Ok(value),
            Err(message) => {
                let retryable = is_retryable(&message);
                last = message;
                if !retryable || attempt + 1 == MAX_ATTEMPTS {
                    break;
                }
                std::thread::sleep(Duration::from_millis(delay_ms(attempt as u32)));
            }
        }
    }
    Err(ProviderError::new(last))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::provider_config::ProviderConfig;

    struct Fake {
        responses: Arc<Mutex<Vec<Result<Value, String>>>>,
        calls: Arc<AtomicUsize>,
    }

    impl Fake {
        fn new(responses: Vec<Result<Value, String>>) -> Self {
            Self {
                responses: Arc::new(Mutex::new(responses)),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl Transport for Fake {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&str, String)],
            _body: &Value,
        ) -> Result<Value, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.responses.lock().unwrap().remove(0)
        }
    }

    fn config() -> ProviderConfig {
        let mut config = ProviderConfig::from_preset("deepseek").unwrap();
        config.api_key = "sk-test".into();
        config
    }

    fn ok_body() -> Value {
        json!({
            "choices": [{ "message": { "content": "ok" } }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 2 }
        })
    }

    #[test]
    fn retries_429_once_then_succeeds() {
        let fake = Fake::new(vec![Err("HTTP 429: slow down".into()), Ok(ok_body())]);
        let reply = complete_with(&fake, &config(), "hi", &[]).unwrap();
        assert_eq!(reply.text, "ok");
        assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn does_not_retry_a_400() {
        let fake = Fake::new(vec![Err("HTTP 400: bad request".into())]);
        let error = complete_with(&fake, &config(), "hi", &[]).unwrap_err();
        assert!(error.message.contains("400"));
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn retries_transport_failures_and_gives_up_after_three() {
        let fake = Fake::new(vec![
            Err("transport: connection reset".into()),
            Err("HTTP 503: unavailable".into()),
            Err("HTTP 502: bad gateway".into()),
        ]);
        let error = complete_with(&fake, &config(), "hi", &[]).unwrap_err();
        assert!(error.message.contains("502"));
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn classifies_retryability_and_delays() {
        assert!(is_retryable("HTTP 429: x"));
        assert!(is_retryable("HTTP 500: x"));
        assert!(is_retryable("transport: eof"));
        assert!(!is_retryable("HTTP 400: x"));
        assert!(!is_retryable("HTTP 401: x"));
        assert_eq!(delay_ms(0), 500);
        assert_eq!(delay_ms(1), 1000);
        assert_eq!(delay_ms(2), 2000);
    }
}
