//! Interactive subscription logins. The CLI owns the terminal (printing URLs,
//! reading a pasted code); this module owns PKCE, the authorize URLs, the
//! local callback, and the token exchanges.
//!
//! - Claude: browser authorize, then paste the `code#state` that Anthropic's
//!   callback page shows (the same manual flow `claude` uses over SSH).
//! - ChatGPT: browser authorize with a one-shot listener on
//!   `localhost:1455`, or the device-code flow for machines without a browser.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::http_transport::Transport;
use crate::subscription::{
    json_headers, tokens_from_reply, Subscription, Tokens, ANTHROPIC_AUTHORIZE_URL,
    ANTHROPIC_CLIENT_ID, ANTHROPIC_REDIRECT_URI, ANTHROPIC_SCOPES, ANTHROPIC_TOKEN_URL,
    OPENAI_CLIENT_ID, OPENAI_ISSUER, OPENAI_SCOPES, OPENAI_TOKEN_URL,
};

const OPENAI_CALLBACK_PORT: u16 = 1455;
const OPENAI_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
const OPENAI_ORIGINATOR: &str = "codex_cli_rs";
const DEVICE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// RFC 7636 verifier and S256 challenge.
struct Pkce {
    verifier: String,
    challenge: String,
}

impl Pkce {
    fn new() -> Result<Self, String> {
        let verifier = random_urlsafe(32)?;
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        Ok(Self {
            verifier,
            challenge,
        })
    }
}

fn random_urlsafe(bytes: usize) -> Result<String, String> {
    let mut buffer = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut buffer))
        .map_err(|error| format!("reading /dev/urandom: {error}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer))
}

fn authorize_url(base: &str, params: &[(&str, &str)]) -> String {
    Url::parse_with_params(base, params)
        .expect("authorize base url is a valid constant")
        .into()
}

/// Claude Pro/Max: open `url`, sign in, paste the shown code into `finish`.
pub struct ClaudeLogin {
    pub url: String,
    pkce: Pkce,
    state: String,
}

impl ClaudeLogin {
    pub fn start() -> Result<Self, String> {
        let pkce = Pkce::new()?;
        let state = random_urlsafe(32)?;
        let url = authorize_url(
            ANTHROPIC_AUTHORIZE_URL,
            &[
                ("code", "true"),
                ("client_id", ANTHROPIC_CLIENT_ID),
                ("response_type", "code"),
                ("redirect_uri", ANTHROPIC_REDIRECT_URI),
                ("scope", ANTHROPIC_SCOPES),
                ("code_challenge", &pkce.challenge),
                ("code_challenge_method", "S256"),
                ("state", &state),
            ],
        );
        Ok(Self { url, pkce, state })
    }

    /// `pasted` is the `code#state` from the callback page; a bare code or
    /// the full callback URL is accepted too.
    pub fn finish(&self, pasted: &str, transport: &dyn Transport) -> Result<Tokens, String> {
        let (code, state) = split_pasted_code(pasted)?;
        if state.as_deref().is_some_and(|state| state != self.state) {
            return Err("the pasted code belongs to another login attempt; start again".into());
        }
        let body = json!({
            "grant_type": "authorization_code",
            "code": code,
            "redirect_uri": ANTHROPIC_REDIRECT_URI,
            "client_id": ANTHROPIC_CLIENT_ID,
            "code_verifier": self.pkce.verifier,
            "state": self.state,
        });
        let reply = transport
            .post_json(ANTHROPIC_TOKEN_URL, &json_headers(), &body)
            .map_err(|error| format!("token exchange failed: {error}"))?;
        tokens_from_reply(Subscription::Claude, &reply, None)
    }
}

fn split_pasted_code(pasted: &str) -> Result<(String, Option<String>), String> {
    let pasted = pasted.trim();
    if pasted.starts_with("http://") || pasted.starts_with("https://") {
        let url = Url::parse(pasted).map_err(|error| format!("pasted url: {error}"))?;
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let code = params
            .get("code")
            .cloned()
            .ok_or("the pasted url carries no code")?;
        return Ok((code, params.get("state").cloned()));
    }
    let (code, state) = match pasted.split_once('#') {
        Some((code, state)) => (code, Some(state.to_string())),
        None => (pasted, None),
    };
    if code.is_empty() {
        return Err("no code pasted".into());
    }
    Ok((code.to_string(), state))
}

/// ChatGPT Plus/Pro in a local browser: `start` binds the callback port,
/// `finish` blocks until the browser is redirected back.
pub struct ChatGptBrowserLogin {
    pub url: String,
    listener: TcpListener,
    pkce: Pkce,
    state: String,
}

impl ChatGptBrowserLogin {
    pub fn start() -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", OPENAI_CALLBACK_PORT)).map_err(|error| {
            format!(
                "cannot listen on localhost:{OPENAI_CALLBACK_PORT} ({error}); \
                 retry with `sim_harn login openai --device`"
            )
        })?;
        let pkce = Pkce::new()?;
        let state = random_urlsafe(32)?;
        let url = authorize_url(
            &format!("{OPENAI_ISSUER}/oauth/authorize"),
            &[
                ("response_type", "code"),
                ("client_id", OPENAI_CLIENT_ID),
                ("redirect_uri", OPENAI_REDIRECT_URI),
                ("scope", OPENAI_SCOPES),
                ("code_challenge", &pkce.challenge),
                ("code_challenge_method", "S256"),
                ("state", &state),
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", OPENAI_ORIGINATOR),
            ],
        );
        Ok(Self {
            url,
            listener,
            pkce,
            state,
        })
    }

    pub fn finish(self) -> Result<Tokens, String> {
        let code = loop {
            let (stream, _) = self
                .listener
                .accept()
                .map_err(|error| format!("waiting for the browser: {error}"))?;
            if let Some(outcome) = handle_callback(stream, &self.state) {
                break outcome?;
            }
        };
        exchange_openai_code(&code, &self.pkce.verifier, OPENAI_REDIRECT_URI)
    }
}

/// One request on the callback port. `None` for unrelated requests (favicon,
/// probes) so the caller keeps waiting.
fn handle_callback(mut stream: TcpStream, state: &str) -> Option<Result<String, String>> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut request_line = String::new();
    BufReader::new(&stream).read_line(&mut request_line).ok()?;
    let target = request_line.split_whitespace().nth(1)?;
    let url = Url::parse(&format!("http://localhost{target}")).ok()?;
    if url.path() != "/auth/callback" {
        respond(&mut stream, "404 Not Found", "Not found.");
        return None;
    }
    let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let outcome = if let Some(error) = params.get("error") {
        let detail = params.get("error_description").unwrap_or(error);
        Err(format!("authorization failed: {detail}"))
    } else if params.get("state").map(String::as_str) != Some(state) {
        Err("the callback belongs to another login attempt; start again".into())
    } else {
        params
            .get("code")
            .cloned()
            .ok_or_else(|| "the callback carries no code".to_string())
    };
    match &outcome {
        Ok(_) => respond(
            &mut stream,
            "200 OK",
            "Signed in to sim_harn. You can close this tab.",
        ),
        Err(error) => respond(&mut stream, "400 Bad Request", error),
    }
    Some(outcome)
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>sim_harn</title><p>{}</p>",
        message.replace('&', "&amp;").replace('<', "&lt;")
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// ChatGPT Plus/Pro without a local browser: visit `verification_url` on any
/// device and enter `user_code`.
pub struct ChatGptDeviceLogin {
    pub verification_url: String,
    pub user_code: String,
    device_auth_id: String,
    interval: Duration,
}

impl ChatGptDeviceLogin {
    pub fn start(transport: &dyn Transport) -> Result<Self, String> {
        let reply = transport
            .post_json(
                &format!("{OPENAI_ISSUER}/api/accounts/deviceauth/usercode"),
                &json_headers(),
                &json!({ "client_id": OPENAI_CLIENT_ID }),
            )
            .map_err(|error| format!("device login unavailable: {error}"))?;
        let field = |key: &str| {
            reply
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("device login reply has no {key}"))
        };
        let seconds = match reply.get("interval") {
            Some(Value::Number(number)) => number.as_u64(),
            Some(Value::String(text)) => text.trim().parse().ok(),
            _ => None,
        }
        .unwrap_or(5);
        Ok(Self {
            verification_url: format!("{OPENAI_ISSUER}/codex/device"),
            user_code: field("user_code")?,
            device_auth_id: field("device_auth_id")?,
            interval: Duration::from_secs(seconds.max(1)),
        })
    }

    /// Poll until the code is approved; 403/404 mean "not yet".
    pub fn finish(&self, transport: &dyn Transport) -> Result<Tokens, String> {
        let deadline = Instant::now() + DEVICE_TIMEOUT;
        let url = format!("{OPENAI_ISSUER}/api/accounts/deviceauth/token");
        let body = json!({ "device_auth_id": self.device_auth_id, "user_code": self.user_code });
        loop {
            std::thread::sleep(self.interval);
            match transport.post_json(&url, &json_headers(), &body) {
                Ok(reply) => {
                    let field = |key: &str| {
                        reply
                            .get(key)
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .ok_or_else(|| format!("device token reply has no {key}"))
                    };
                    return exchange_openai_code(
                        &field("authorization_code")?,
                        &field("code_verifier")?,
                        &format!("{OPENAI_ISSUER}/deviceauth/callback"),
                    );
                }
                Err(error) if error.starts_with("HTTP 403") || error.starts_with("HTTP 404") => {}
                Err(error) => return Err(format!("device login failed: {error}")),
            }
            if Instant::now() >= deadline {
                return Err("device login timed out after 15 minutes".into());
            }
        }
    }
}

/// OpenAI's code exchange is form-encoded, unlike every other call here.
fn exchange_openai_code(code: &str, verifier: &str, redirect_uri: &str) -> Result<Tokens, String> {
    let response = ureq::post(OPENAI_TOKEN_URL)
        .timeout(Duration::from_secs(30))
        .send_form(&[
            ("grant_type", "authorization_code"),
            ("client_id", OPENAI_CLIENT_ID),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect_uri),
        ]);
    let reply: Value = match response {
        Ok(response) => response
            .into_json()
            .map_err(|error| format!("token exchange returned invalid JSON: {error}"))?,
        Err(ureq::Error::Status(code, response)) => {
            let detail: String = response
                .into_string()
                .unwrap_or_default()
                .chars()
                .take(400)
                .collect();
            return Err(format!("token exchange failed: HTTP {code}: {detail}"));
        }
        Err(ureq::Error::Transport(error)) => {
            return Err(format!("token exchange failed: transport: {error}"))
        }
    };
    tokens_from_reply(Subscription::ChatGpt, &reply, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let pkce = Pkce::new().unwrap();
        assert_eq!(pkce.verifier.len(), 43);
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(pkce.verifier.as_bytes()));
        assert_eq!(pkce.challenge, expected);
        assert_ne!(Pkce::new().unwrap().verifier, pkce.verifier);
    }

    #[test]
    fn claude_authorize_url_carries_pkce_and_the_manual_redirect() {
        let login = ClaudeLogin::start().unwrap();
        let url = Url::parse(&login.url).unwrap();
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(params["client_id"], ANTHROPIC_CLIENT_ID);
        assert_eq!(params["redirect_uri"], ANTHROPIC_REDIRECT_URI);
        assert_eq!(params["code_challenge"], login.pkce.challenge);
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["state"], login.state);
        assert!(params["scope"]
            .split(' ')
            .any(|scope| scope == "user:inference"));
    }

    #[test]
    fn pasted_codes_split_into_code_and_state() {
        assert_eq!(
            split_pasted_code(" abc#xyz \n").unwrap(),
            ("abc".to_string(), Some("xyz".to_string()))
        );
        assert_eq!(split_pasted_code("abc").unwrap(), ("abc".to_string(), None));
        assert_eq!(
            split_pasted_code("https://platform.claude.com/oauth/code/callback?code=c1&state=s1")
                .unwrap(),
            ("c1".to_string(), Some("s1".to_string()))
        );
        assert!(split_pasted_code("  ").is_err());
    }

    struct Fails;

    impl Transport for Fails {
        fn post_json(&self, _: &str, _: &[(&str, String)], _: &Value) -> Result<Value, String> {
            panic!("a mismatched state must fail before any request");
        }
    }

    #[test]
    fn claude_rejects_a_code_from_another_attempt() {
        let login = ClaudeLogin::start().unwrap();
        let error = login.finish("code#other-state", &Fails).unwrap_err();
        assert!(error.contains("another login attempt"));
    }
}
