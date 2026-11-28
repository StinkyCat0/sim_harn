//! Subscription credentials: Claude Pro/Max and ChatGPT Plus/Pro OAuth tokens.
//!
//! Tokens live in `auth.json` beside `provider.json` (mode 0600), one entry
//! per subscription. An access token within five minutes of expiry is
//! refreshed before use and the rotated pair is written back. Tokens are never
//! logged; `Tokens` and `Credential` debug-print redacted.

use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::http_transport::Transport;
use crate::provider_config::{config_dir, write_private, AuthMode, ProviderConfig, ProviderKind};

// Claude Code's public OAuth client (claude.ai login, manual code paste).
pub(crate) const ANTHROPIC_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub(crate) const ANTHROPIC_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
pub(crate) const ANTHROPIC_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
pub(crate) const ANTHROPIC_REDIRECT_URI: &str = "https://platform.claude.com/oauth/code/callback";
pub(crate) const ANTHROPIC_SCOPES: &str =
    "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";

// The Codex CLI's public OAuth client (ChatGPT login).
pub(crate) const OPENAI_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub(crate) const OPENAI_ISSUER: &str = "https://auth.openai.com";
pub(crate) const OPENAI_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub(crate) const OPENAI_SCOPES: &str = "openid profile email offline_access";
const OPENAI_AUTH_CLAIM: &str = "https://api.openai.com/auth";
const OPENAI_PROFILE_CLAIM: &str = "https://api.openai.com/profile";

const REFRESH_MARGIN_MS: i64 = 5 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subscription {
    Claude,
    ChatGpt,
}

impl Subscription {
    pub const ALL: [Subscription; 2] = [Self::Claude, Self::ChatGpt];

    /// The `auth.json` key and the `sim_harn login <id>` argument.
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "anthropic",
            Self::ChatGpt => "openai",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Pro/Max",
            Self::ChatGpt => "ChatGPT Plus/Pro",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id.trim() {
            "anthropic" | "claude" => Some(Self::Claude),
            "openai" | "chatgpt" => Some(Self::ChatGpt),
            _ => None,
        }
    }

    /// The preset that routes requests through this subscription.
    pub fn preset(self) -> &'static str {
        match self {
            Self::Claude => "claude-subscription",
            Self::ChatGpt => "chatgpt-subscription",
        }
    }

    pub fn for_config(config: &ProviderConfig) -> Option<Self> {
        if config.auth != AuthMode::Subscription {
            return None;
        }
        match config.kind {
            ProviderKind::Anthropic => Some(Self::Claude),
            ProviderKind::OpenAiCodex => Some(Self::ChatGpt),
            ProviderKind::OpenAi | ProviderKind::Gemini => None,
        }
    }

    pub fn login_hint(self) -> String {
        format!("run `sim_harn login {}`", self.id())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    /// Unix milliseconds.
    pub expires_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl fmt::Debug for Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tokens")
            .field("access", &"<redacted>")
            .field("refresh", &"<redacted>")
            .field("expires_ms", &self.expires_ms)
            .field("account_id", &self.account_id)
            .field("email", &self.email)
            .finish()
    }
}

/// What a request authenticates with.
#[derive(Clone)]
pub enum Credential {
    ApiKey(String),
    /// A subscription access token; `account_id` is ChatGPT's workspace id.
    Bearer {
        token: String,
        account_id: Option<String>,
    },
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("ApiKey(<redacted>)"),
            Self::Bearer { account_id, .. } => f
                .debug_struct("Bearer")
                .field("token", &"<redacted>")
                .field("account_id", account_id)
                .finish(),
        }
    }
}

/// UI/CLI-safe login state: never a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionStatus {
    pub id: &'static str,
    pub label: &'static str,
    pub logged_in: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

pub fn auth_path() -> PathBuf {
    config_dir().join("auth.json")
}

fn read_store() -> Map<String, Value> {
    std::fs::read_to_string(auth_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

fn write_store(map: Map<String, Value>) -> std::io::Result<()> {
    let encoded = serde_json::to_vec_pretty(&Value::Object(map))
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    write_private(&auth_path(), &encoded)
}

pub fn load(subscription: Subscription) -> Option<Tokens> {
    read_store()
        .remove(subscription.id())
        .and_then(|value| serde_json::from_value(value).ok())
}

pub fn store(subscription: Subscription, tokens: &Tokens) -> std::io::Result<()> {
    let mut map = read_store();
    let value = serde_json::to_value(tokens)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    map.insert(subscription.id().to_string(), value);
    write_store(map)
}

/// Forget a login. `Ok(false)` when there was none.
pub fn remove(subscription: Subscription) -> std::io::Result<bool> {
    let mut map = read_store();
    if map.remove(subscription.id()).is_none() {
        return Ok(false);
    }
    write_store(map)?;
    Ok(true)
}

pub fn status(subscription: Subscription) -> SubscriptionStatus {
    let tokens = load(subscription);
    SubscriptionStatus {
        id: subscription.id(),
        label: subscription.label(),
        logged_in: tokens.is_some(),
        email: tokens.and_then(|tokens| tokens.email),
    }
}

/// Serializes refreshes inside one process: providers rotate refresh tokens,
/// so two concurrent refreshes would race and one would be revoked.
static REFRESH: Mutex<()> = Mutex::new(());

/// The credential for one request: the configured key, or a subscription
/// access token refreshed first when it is about to expire.
pub fn credential(
    config: &ProviderConfig,
    transport: &dyn Transport,
) -> Result<Credential, String> {
    let Some(subscription) = Subscription::for_config(config) else {
        return Ok(Credential::ApiKey(config.api_key.clone()));
    };
    let _guard = REFRESH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let tokens = load(subscription).ok_or_else(|| {
        format!(
            "not logged in to {}: {}",
            subscription.label(),
            subscription.login_hint()
        )
    })?;
    let tokens = if tokens.expires_ms - REFRESH_MARGIN_MS <= now_ms() {
        let fresh = refresh(subscription, &tokens, transport)?;
        store(subscription, &fresh)
            .map_err(|error| format!("saving refreshed {} login: {error}", subscription.label()))?;
        fresh
    } else {
        tokens
    };
    Ok(Credential::Bearer {
        token: tokens.access,
        account_id: tokens.account_id,
    })
}

pub fn refresh(
    subscription: Subscription,
    tokens: &Tokens,
    transport: &dyn Transport,
) -> Result<Tokens, String> {
    let (url, body) = match subscription {
        Subscription::Claude => (
            ANTHROPIC_TOKEN_URL,
            json!({
                "grant_type": "refresh_token",
                "refresh_token": tokens.refresh,
                "client_id": ANTHROPIC_CLIENT_ID,
            }),
        ),
        Subscription::ChatGpt => (
            OPENAI_TOKEN_URL,
            json!({
                "grant_type": "refresh_token",
                "refresh_token": tokens.refresh,
                "client_id": OPENAI_CLIENT_ID,
                "scope": "openid profile email",
            }),
        ),
    };
    let reply = transport
        .post_json(url, &json_headers(), &body)
        .map_err(|error| {
            format!(
                "refreshing the {} login failed ({error}); {}",
                subscription.label(),
                subscription.login_hint()
            )
        })?;
    tokens_from_reply(subscription, &reply, Some(tokens))
}

pub(crate) fn json_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "application/json".into()),
        ("Accept", "application/json".into()),
    ]
}

/// Normalize a token-endpoint reply. A refresh reply may omit the refresh
/// token or identity; those carry over from `previous`.
pub(crate) fn tokens_from_reply(
    subscription: Subscription,
    reply: &Value,
    previous: Option<&Tokens>,
) -> Result<Tokens, String> {
    let text = |key: &str| {
        reply
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let access = text("access_token").ok_or("token reply has no access_token")?;
    let refresh = text("refresh_token")
        .or_else(|| previous.map(|tokens| tokens.refresh.clone()))
        .ok_or("token reply has no refresh_token")?;
    let access_claims = jwt_claims(&access);
    let expires_ms = match reply.get("expires_in").and_then(Value::as_i64) {
        Some(seconds) => now_ms() + seconds * 1000,
        None => access_claims
            .as_ref()
            .and_then(|claims| claims.get("exp"))
            .and_then(Value::as_i64)
            .map(|seconds| seconds * 1000)
            .unwrap_or_else(|| now_ms() + 3_600_000),
    };
    let claim_text = |claims: Option<&Value>, pointer: &str| {
        claims
            .and_then(|claims| claims.pointer(pointer))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (account_id, email) = match subscription {
        Subscription::Claude => (
            claim_text(Some(reply), "/account/uuid"),
            claim_text(Some(reply), "/account/email_address"),
        ),
        Subscription::ChatGpt => {
            let id_claims = text("id_token").and_then(|token| jwt_claims(&token));
            // JSON-pointer escaping for the URL-shaped claim names.
            let auth = OPENAI_AUTH_CLAIM.replace('~', "~0").replace('/', "~1");
            let profile = OPENAI_PROFILE_CLAIM.replace('~', "~0").replace('/', "~1");
            let account_pointer = format!("/{auth}/chatgpt_account_id");
            (
                claim_text(access_claims.as_ref(), &account_pointer)
                    .or_else(|| claim_text(id_claims.as_ref(), &account_pointer)),
                claim_text(access_claims.as_ref(), &format!("/{profile}/email"))
                    .or_else(|| claim_text(id_claims.as_ref(), "/email")),
            )
        }
    };
    let account_id = account_id.or_else(|| previous.and_then(|tokens| tokens.account_id.clone()));
    if subscription == Subscription::ChatGpt && account_id.is_none() {
        return Err(
            "the ChatGPT token names no account; is this account on a ChatGPT plan?".into(),
        );
    }
    Ok(Tokens {
        access,
        refresh,
        expires_ms,
        account_id,
        email: email.or_else(|| previous.and_then(|tokens| tokens.email.clone())),
    })
}

/// The unverified payload of a JWT. Used only to read our own token's
/// account and expiry claims; the server verifies the signature.
pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use super::*;

    fn jwt(claims: Value) -> String {
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!(
            "{}.{}.sig",
            engine.encode(br#"{"alg":"none"}"#),
            engine.encode(claims.to_string())
        )
    }

    struct Recorder {
        seen: StdMutex<Vec<(String, Value)>>,
        reply: Value,
    }

    impl Transport for Recorder {
        fn post_json(
            &self,
            url: &str,
            _headers: &[(&str, String)],
            body: &Value,
        ) -> Result<Value, String> {
            self.seen
                .lock()
                .unwrap()
                .push((url.to_string(), body.clone()));
            Ok(self.reply.clone())
        }
    }

    #[test]
    fn subscription_follows_kind_and_auth() {
        let claude = ProviderConfig::from_preset("claude-subscription").unwrap();
        assert_eq!(
            Subscription::for_config(&claude),
            Some(Subscription::Claude)
        );
        let chatgpt = ProviderConfig::from_preset("chatgpt-subscription").unwrap();
        assert_eq!(
            Subscription::for_config(&chatgpt),
            Some(Subscription::ChatGpt)
        );
        let keyed = ProviderConfig::from_preset("anthropic").unwrap();
        assert_eq!(Subscription::for_config(&keyed), None);
        for subscription in Subscription::ALL {
            assert_eq!(Subscription::parse(subscription.id()), Some(subscription));
            let preset = ProviderConfig::from_preset(subscription.preset()).unwrap();
            assert_eq!(Subscription::for_config(&preset), Some(subscription));
        }
    }

    #[test]
    fn api_key_configs_never_touch_the_token_store() {
        let mut config = ProviderConfig::from_preset("openai").unwrap();
        config.api_key = "sk-test".into();
        let transport = Recorder {
            seen: StdMutex::new(Vec::new()),
            reply: json!({}),
        };
        match credential(&config, &transport).unwrap() {
            Credential::ApiKey(key) => assert_eq!(key, "sk-test"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(transport.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn chatgpt_tokens_take_account_and_expiry_from_the_jwt() {
        let access = jwt(json!({
            "exp": 2_000_000_000,
            OPENAI_AUTH_CLAIM: { "chatgpt_account_id": "acct-1" },
            OPENAI_PROFILE_CLAIM: { "email": "me@example.com" },
        }));
        let tokens = tokens_from_reply(
            Subscription::ChatGpt,
            &json!({ "access_token": access, "refresh_token": "r1" }),
            None,
        )
        .unwrap();
        assert_eq!(tokens.account_id.as_deref(), Some("acct-1"));
        assert_eq!(tokens.email.as_deref(), Some("me@example.com"));
        assert_eq!(tokens.expires_ms, 2_000_000_000_000);

        let anonymous = jwt(json!({ "exp": 2_000_000_000 }));
        assert!(tokens_from_reply(
            Subscription::ChatGpt,
            &json!({ "access_token": anonymous, "refresh_token": "r1" }),
            None,
        )
        .is_err());
    }

    #[test]
    fn claude_refresh_posts_the_refresh_grant_and_keeps_missing_fields() {
        let previous = Tokens {
            access: "old".into(),
            refresh: "r-old".into(),
            expires_ms: 0,
            account_id: Some("acct".into()),
            email: Some("me@example.com".into()),
        };
        let transport = Recorder {
            seen: StdMutex::new(Vec::new()),
            reply: json!({ "access_token": "new", "expires_in": 3600 }),
        };
        let started = now_ms();
        let fresh = refresh(Subscription::Claude, &previous, &transport).unwrap();
        assert_eq!(fresh.access, "new");
        assert_eq!(fresh.refresh, "r-old");
        assert_eq!(fresh.email.as_deref(), Some("me@example.com"));
        assert!(fresh.expires_ms >= started + 3_600_000);

        let seen = transport.seen.lock().unwrap();
        assert_eq!(seen[0].0, ANTHROPIC_TOKEN_URL);
        assert_eq!(seen[0].1["grant_type"], "refresh_token");
        assert_eq!(seen[0].1["refresh_token"], "r-old");
        assert_eq!(seen[0].1["client_id"], ANTHROPIC_CLIENT_ID);
    }

    #[test]
    fn debug_output_redacts_tokens() {
        let tokens = Tokens {
            access: "secret-access".into(),
            refresh: "secret-refresh".into(),
            expires_ms: 0,
            account_id: None,
            email: None,
        };
        let printed = format!("{tokens:?}");
        assert!(!printed.contains("secret"));
        let credential = Credential::Bearer {
            token: "secret-access".into(),
            account_id: None,
        };
        assert!(!format!("{credential:?}").contains("secret"));
    }
}
