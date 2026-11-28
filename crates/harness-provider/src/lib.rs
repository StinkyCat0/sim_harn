//! Model providers: one blocking completion per turn, three wire formats.
//!
//! The crate owns exactly four concerns, one per module group:
//!
//! - `presets` + `provider_config`: where to send, with which model and key,
//!   and how a key is resolved (file beats environment; a key is never logged).
//! - `openai_wire` / `anthropic_wire` / `gemini_wire`: request shape, reply
//!   parsing, and token accounting for each protocol.
//! - `http_transport` + `retry_policy`: one POST, retried only where a retry
//!   can help.
//! - `model_reply`: the normalized reply the loop consumes.
//!
//! Tool descriptors are `harness_schema::ToolDescriptor` unchanged; there is no
//! second tool-spec type to drift.

pub mod anthropic_wire;
pub mod gemini_wire;
pub mod http_transport;
pub mod model_reply;
pub mod openai_wire;
pub mod presets;
pub mod provider_config;
pub mod retry_policy;

pub use http_transport::{Http, Transport};
pub use model_reply::ModelReply;
pub use presets::{preset, presets, Preset, PRESETS};
pub use provider_config::{
    config_path, from_env, from_env_with, is_local, load, resolve, resolve_with, save, KeySource,
    ProviderConfig, ProviderKind, ProviderView, ResolvedProvider,
};
pub use retry_policy::{
    complete, complete_with, delay_ms, is_retryable, ProviderError, BASE_DELAY_MS, MAX_ATTEMPTS,
};

use harness_schema::ToolDescriptor;
use serde_json::Value;

use provider_config::ProviderConfig as Config;

/// Build the wire body for a provider. `kind` selects the protocol; `config`
/// supplies model, token ceiling, and the tool descriptors' schemas.
pub fn request_body(
    kind: ProviderKind,
    config: &Config,
    prompt: &str,
    tools: &[ToolDescriptor],
) -> Value {
    match kind {
        ProviderKind::OpenAi => openai_wire::request_body(config, prompt, tools),
        ProviderKind::Anthropic => anthropic_wire::request_body(config, prompt, tools),
        ProviderKind::Gemini => gemini_wire::request_body(config, prompt, tools),
    }
}

pub fn parse_reply(kind: ProviderKind, body: &Value) -> Result<ModelReply, String> {
    match kind {
        ProviderKind::OpenAi => openai_wire::parse_reply(body),
        ProviderKind::Anthropic => anthropic_wire::parse_reply(body),
        ProviderKind::Gemini => gemini_wire::parse_reply(body),
    }
}

pub fn endpoint(config: &Config) -> String {
    let base = config.base_url.trim_end_matches('/');
    match config.kind {
        ProviderKind::OpenAi => format!("{base}/chat/completions"),
        ProviderKind::Anthropic => format!("{base}/v1/messages"),
        ProviderKind::Gemini => format!(
            "{base}/v1beta/models/{}:generateContent",
            config.model.trim()
        ),
    }
}

pub fn headers(config: &Config) -> Vec<(&'static str, String)> {
    match config.kind {
        ProviderKind::OpenAi => vec![
            ("Authorization", format!("Bearer {}", config.api_key)),
            ("Content-Type", "application/json".into()),
        ],
        ProviderKind::Anthropic => vec![
            ("x-api-key", config.api_key.clone()),
            ("anthropic-version", "2023-06-01".into()),
            ("Content-Type", "application/json".into()),
        ],
        ProviderKind::Gemini => vec![
            ("x-goog-api-key", config.api_key.clone()),
            ("Content-Type", "application/json".into()),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(kind: ProviderKind, base_url: &str, model: &str) -> Config {
        Config {
            kind,
            preset: String::new(),
            base_url: base_url.into(),
            model: model.into(),
            api_key: "sk-test".into(),
            max_tokens: 64,
        }
    }

    #[test]
    fn endpoints_join_without_double_slashes() {
        let openai = config(ProviderKind::OpenAi, "https://api.test/v1/", "m");
        assert_eq!(endpoint(&openai), "https://api.test/v1/chat/completions");
        let anthropic = config(ProviderKind::Anthropic, "https://api.test", "m");
        assert_eq!(endpoint(&anthropic), "https://api.test/v1/messages");
        let gemini = config(ProviderKind::Gemini, "https://api.test", "gemini-2.0-flash");
        assert_eq!(
            endpoint(&gemini),
            "https://api.test/v1beta/models/gemini-2.0-flash:generateContent"
        );
    }

    #[test]
    fn headers_carry_the_provider_specific_auth() {
        let openai = config(ProviderKind::OpenAi, "https://x", "m");
        assert_eq!(headers(&openai)[0].0, "Authorization");
        assert_eq!(headers(&openai)[0].1, "Bearer sk-test");

        let anthropic = config(ProviderKind::Anthropic, "https://x", "m");
        assert!(headers(&anthropic)
            .iter()
            .any(|(name, value)| *name == "x-api-key" && value == "sk-test"));
        assert!(headers(&anthropic)
            .iter()
            .any(|(name, value)| *name == "anthropic-version" && value == "2023-06-01"));

        let gemini = config(ProviderKind::Gemini, "https://x", "m");
        assert!(headers(&gemini)
            .iter()
            .any(|(name, value)| *name == "x-goog-api-key" && value == "sk-test"));
    }

    #[test]
    fn kind_serde_is_lowercase() {
        assert_eq!(
            serde_json::to_string(&ProviderKind::OpenAi).unwrap(),
            "\"openai\""
        );
        assert_eq!(
            serde_json::to_string(&ProviderKind::Anthropic).unwrap(),
            "\"anthropic\""
        );
        assert_eq!(
            serde_json::to_string(&ProviderKind::Gemini).unwrap(),
            "\"gemini\""
        );
    }

    #[test]
    fn request_dispatch_matches_kind() {
        let openai = config(ProviderKind::OpenAi, "https://x/v1", "m");
        let body = request_body(ProviderKind::OpenAi, &openai, "p", &[]);
        assert_eq!(body["messages"][0]["content"], "p");
        let gemini = config(ProviderKind::Gemini, "https://x", "m");
        let body = request_body(ProviderKind::Gemini, &gemini, "p", &[]);
        assert_eq!(body["contents"][0]["parts"][0]["text"], "p");
    }
}
