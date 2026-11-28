//! Model providers: one blocking completion per turn, four wire formats.
//!
//! The crate owns exactly five concerns, one per module group:
//!
//! - `presets` + `provider_config`: where to send, with which model and key,
//!   and how a key is resolved (file beats environment; a key is never logged).
//! - `subscription` + `subscription_login`: Claude Pro/Max and ChatGPT
//!   Plus/Pro logins, their token store, and refresh.
//! - `openai_wire` / `anthropic_wire` / `gemini_wire` / `codex_wire`: request
//!   shape, reply parsing, and token accounting for each protocol.
//! - `http_transport` + `retry_policy`: one POST, retried only where a retry
//!   can help.
//! - `model_reply`: the normalized reply the loop consumes.
//!
//! Tool descriptors are `harness_schema::ToolDescriptor` unchanged; there is no
//! second tool-spec type to drift.

pub mod anthropic_wire;
pub mod codex_wire;
pub mod gemini_wire;
pub mod http_transport;
pub mod model_reply;
pub mod openai_wire;
pub mod presets;
pub mod provider_config;
pub mod retry_policy;
pub mod subscription;
pub mod subscription_login;

pub use http_transport::{Http, Transport};
pub use model_reply::ModelReply;
pub use presets::{preset, presets, Preset, PRESETS};
pub use provider_config::{
    config_path, from_env, from_env_with, is_local, load, resolve, resolve_with, save, AuthMode,
    KeySource, ProviderConfig, ProviderKind, ProviderView, ResolvedProvider,
};
pub use retry_policy::{
    complete, complete_with, delay_ms, is_retryable, ProviderError, BASE_DELAY_MS, MAX_ATTEMPTS,
};
pub use subscription::{Credential, Subscription, SubscriptionStatus, Tokens};

use harness_schema::ToolDescriptor;
use serde_json::Value;

use provider_config::ProviderConfig as Config;

/// What Claude Code sends; subscription tokens are scoped to it.
const CLAUDE_CODE_USER_AGENT: &str = "claude-cli/2.1.330 (external, cli)";
const CLAUDE_OAUTH_BETAS: &str = "claude-code-20250219,oauth-2025-04-20";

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
        ProviderKind::OpenAiCodex => codex_wire::request_body(config, prompt, tools),
    }
}

pub fn parse_reply(kind: ProviderKind, body: &Value) -> Result<ModelReply, String> {
    match kind {
        ProviderKind::OpenAi => openai_wire::parse_reply(body),
        ProviderKind::Anthropic => anthropic_wire::parse_reply(body),
        ProviderKind::Gemini => gemini_wire::parse_reply(body),
        ProviderKind::OpenAiCodex => codex_wire::parse_reply(body),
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
        ProviderKind::OpenAiCodex => format!("{base}/codex/responses"),
    }
}

/// Request headers. `credential` comes from `subscription::credential`: the
/// configured key, or a subscription access token.
pub fn headers(config: &Config, credential: &Credential) -> Vec<(&'static str, String)> {
    let json = ("Content-Type", "application/json".to_string());
    match (config.kind, credential) {
        (ProviderKind::Anthropic, Credential::ApiKey(key)) => vec![
            ("x-api-key", key.clone()),
            ("anthropic-version", "2023-06-01".into()),
            json,
        ],
        (ProviderKind::Anthropic, Credential::Bearer { token, .. }) => vec![
            ("Authorization", format!("Bearer {token}")),
            ("anthropic-version", "2023-06-01".into()),
            ("anthropic-beta", CLAUDE_OAUTH_BETAS.into()),
            ("User-Agent", CLAUDE_CODE_USER_AGENT.into()),
            ("x-app", "cli".into()),
            json,
        ],
        (ProviderKind::Gemini, Credential::ApiKey(key) | Credential::Bearer { token: key, .. }) => {
            vec![("x-goog-api-key", key.clone()), json]
        }
        (ProviderKind::OpenAi, Credential::ApiKey(key) | Credential::Bearer { token: key, .. }) => {
            vec![("Authorization", format!("Bearer {key}")), json]
        }
        (ProviderKind::OpenAiCodex, credential) => {
            let (token, account_id) = match credential {
                Credential::ApiKey(key) => (key, None),
                Credential::Bearer { token, account_id } => (token, account_id.as_ref()),
            };
            let mut headers = vec![
                ("Authorization", format!("Bearer {token}")),
                ("OpenAI-Beta", "responses=experimental".into()),
                ("originator", "codex_cli_rs".into()),
                ("Accept", "text/event-stream".into()),
                json,
            ];
            if let Some(account_id) = account_id {
                headers.push(("chatgpt-account-id", account_id.clone()));
            }
            headers
        }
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
            auth: AuthMode::ApiKey,
            context_window: 4096,
        }
    }

    fn key() -> Credential {
        Credential::ApiKey("sk-test".into())
    }

    fn has(headers: &[(&str, String)], name: &str, value: &str) -> bool {
        headers.iter().any(|(n, v)| *n == name && v == value)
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
        let codex = ProviderConfig::from_preset("chatgpt-subscription").unwrap();
        assert_eq!(
            endpoint(&codex),
            "https://chatgpt.com/backend-api/codex/responses"
        );
    }

    #[test]
    fn headers_carry_the_provider_specific_auth() {
        let openai = config(ProviderKind::OpenAi, "https://x", "m");
        assert_eq!(headers(&openai, &key())[0].0, "Authorization");
        assert_eq!(headers(&openai, &key())[0].1, "Bearer sk-test");

        let anthropic = config(ProviderKind::Anthropic, "https://x", "m");
        assert!(has(&headers(&anthropic, &key()), "x-api-key", "sk-test"));
        assert!(has(
            &headers(&anthropic, &key()),
            "anthropic-version",
            "2023-06-01"
        ));

        let gemini = config(ProviderKind::Gemini, "https://x", "m");
        assert!(has(&headers(&gemini, &key()), "x-goog-api-key", "sk-test"));
    }

    #[test]
    fn subscription_headers_use_bearer_tokens() {
        let claude = ProviderConfig::from_preset("claude-subscription").unwrap();
        let token = Credential::Bearer {
            token: "oat-1".into(),
            account_id: None,
        };
        let sent = headers(&claude, &token);
        assert!(has(&sent, "Authorization", "Bearer oat-1"));
        assert!(sent.iter().all(|(name, _)| *name != "x-api-key"));
        assert!(sent
            .iter()
            .any(|(name, value)| *name == "anthropic-beta" && value.contains("oauth-2025-04-20")));

        let codex = ProviderConfig::from_preset("chatgpt-subscription").unwrap();
        let token = Credential::Bearer {
            token: "at-1".into(),
            account_id: Some("acct-1".into()),
        };
        let sent = headers(&codex, &token);
        assert!(has(&sent, "Authorization", "Bearer at-1"));
        assert!(has(&sent, "chatgpt-account-id", "acct-1"));
        assert!(has(&sent, "Accept", "text/event-stream"));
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
        assert_eq!(
            serde_json::to_string(&ProviderKind::OpenAiCodex).unwrap(),
            "\"openai-codex\""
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
