//! Model providers: one blocking JSON call, two wire formats.
//!
//! The loop hands a policy the assembled prompt and the tool catalog; this
//! policy sends it, turns the reply into `Say` / `Call` / `Finish` steps, and
//! keeps any extra calls queued so a multi-tool turn executes in order.
//! No streaming yet: the loop waits for the full reply.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness_loop::{Policy, PolicyContext, Step};
use harness_tools::{Param, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "gemini")]
    Gemini,
}

/// Presets are just base URLs and default models; every one is editable.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    pub base_url: &'static str,
    pub model: &'static str,
    pub needs_key: bool,
}

pub const PRESETS: &[Preset] = &[
    Preset { id: "openai", label: "OpenAI", kind: Kind::OpenAi, base_url: "https://api.openai.com/v1", model: "gpt-4o-mini", needs_key: true },
    Preset { id: "anthropic", label: "Anthropic", kind: Kind::Anthropic, base_url: "https://api.anthropic.com", model: "claude-sonnet-4-5", needs_key: true },
    Preset { id: "gemini", label: "Google Gemini", kind: Kind::Gemini, base_url: "https://generativelanguage.googleapis.com", model: "gemini-2.0-flash", needs_key: true },
    Preset { id: "openrouter", label: "OpenRouter", kind: Kind::OpenAi, base_url: "https://openrouter.ai/api/v1", model: "deepseek/deepseek-chat", needs_key: true },
    Preset { id: "groq", label: "Groq", kind: Kind::OpenAi, base_url: "https://api.groq.com/openai/v1", model: "llama-3.3-70b-versatile", needs_key: true },
    Preset { id: "deepseek", label: "DeepSeek", kind: Kind::OpenAi, base_url: "https://api.deepseek.com/v1", model: "deepseek-chat", needs_key: true },
    Preset { id: "mistral", label: "Mistral", kind: Kind::OpenAi, base_url: "https://api.mistral.ai/v1", model: "mistral-large-latest", needs_key: true },
    Preset { id: "xai", label: "xAI", kind: Kind::OpenAi, base_url: "https://api.x.ai/v1", model: "grok-2-latest", needs_key: true },
    Preset { id: "together", label: "Together", kind: Kind::OpenAi, base_url: "https://api.together.xyz/v1", model: "meta-llama/Llama-3.3-70B-Instruct-Turbo", needs_key: true },
    Preset { id: "ollama", label: "Ollama (local)", kind: Kind::OpenAi, base_url: "http://127.0.0.1:11434/v1", model: "llama3.2", needs_key: false },
];

pub fn presets() -> Vec<Preset> {
    PRESETS.to_vec()
}

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.id == id)
}

fn default_max_tokens() -> u32 {
    2048
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub kind: Kind,
    #[serde(default)]
    pub preset: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

impl ProviderConfig {
    pub fn defaults(kind: Kind) -> Self {
        let id = match kind {
            Kind::OpenAi => "openai",
            Kind::Anthropic => "anthropic",
            Kind::Gemini => "gemini",
        };
        Self::from_preset(id).unwrap_or(Self {
            kind,
            preset: String::new(),
            base_url: String::new(),
            model: String::new(),
            api_key: String::new(),
            max_tokens: default_max_tokens(),
        })
    }

    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = preset(id)?;
        Some(Self {
            kind: preset.kind,
            preset: preset.id.to_string(),
            base_url: preset.base_url.to_string(),
            model: preset.model.to_string(),
            api_key: String::new(),
            max_tokens: default_max_tokens(),
        })
    }

    pub fn view(&self) -> ProviderView {
        ProviderView {
            kind: self.kind,
            preset: self.preset.clone(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            max_tokens: self.max_tokens,
            has_key: !self.api_key.is_empty(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub kind: Kind,
    pub preset: String,
    pub base_url: String,
    pub model: String,
    pub max_tokens: u32,
    pub has_key: bool,
}

pub fn config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("sim_harn")
        .join("provider.json")
}

pub fn load() -> Option<ProviderConfig> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    let config: ProviderConfig = serde_json::from_str(&text).ok()?;
    (!config.api_key.is_empty() && !config.model.is_empty()).then_some(config)
}

pub fn save(config: &ProviderConfig) -> std::io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let encoded = serde_json::to_vec_pretty(config)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(&path, encoded)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn is_local(base_url: &str) -> bool {
    base_url.contains("127.0.0.1") || base_url.contains("localhost") || base_url.contains("[::1]")
}

pub fn validate(config: &ProviderConfig) -> Result<(), String> {
    if !config.base_url.starts_with("http://") && !config.base_url.starts_with("https://") {
        return Err("base url must start with http:// or https://".into());
    }
    if config.model.trim().is_empty() {
        return Err("model must not be empty".into());
    }
    if config.api_key.trim().is_empty() && !is_local(&config.base_url) {
        return Err("an api key is required (local endpoints may omit it)".into());
    }
    Ok(())
}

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
    /// `Err((retryable, message))`.
    fn attempt(
        url: &str,
        headers: &[(&str, String)],
        body: &Value,
    ) -> Result<Value, (bool, String)> {
        let mut request = ureq::post(url).timeout(Duration::from_secs(120));
        for (name, value) in headers {
            request = request.set(name, value);
        }
        match request.send_json(body.clone()) {
            Ok(response) => response.into_json::<Value>().map_err(|e| {
                (
                    false,
                    format!("invalid JSON from provider: {e}"),
                )
            }),
            Err(ureq::Error::Status(code, response)) => {
                let detail: String = response
                    .into_string()
                    .unwrap_or_default()
                    .chars()
                    .take(400)
                    .collect();
                let retryable = code == 429 || code >= 500;
                Err((retryable, format!("HTTP {code}: {detail}")))
            }
            Err(ureq::Error::Transport(error)) => Err((true, format!("transport: {error}"))),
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
        let mut last = String::new();
        for attempt in 0..3u64 {
            match Self::attempt(url, headers, body) {
                Ok(value) => return Ok(value),
                Err((retryable, message)) => {
                    last = message;
                    if !retryable || attempt == 2 {
                        break;
                    }
                    // 300 ms, then 1.2 s.
                    let delay = 300 * (attempt + 1) * (attempt + 1);
                    std::thread::sleep(Duration::from_millis(delay));
                }
            }
        }
        Err(last)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<(String, Value)>,
}

pub fn endpoint(config: &ProviderConfig) -> String {
    let base = config.base_url.trim_end_matches('/');
    match config.kind {
        Kind::OpenAi => format!("{base}/chat/completions"),
        Kind::Anthropic => format!("{base}/v1/messages"),
        Kind::Gemini => format!(
            "{base}/v1beta/models/{}:generateContent",
            config.model.trim()
        ),
    }
}

fn headers(config: &ProviderConfig) -> Vec<(&'static str, String)> {
    match config.kind {
        Kind::OpenAi => vec![
            ("Authorization", format!("Bearer {}", config.api_key)),
            ("Content-Type", "application/json".into()),
        ],
        Kind::Anthropic => vec![
            ("x-api-key", config.api_key.clone()),
            ("anthropic-version", "2023-06-01".into()),
            ("Content-Type", "application/json".into()),
        ],
        Kind::Gemini => vec![
            ("x-goog-api-key", config.api_key.clone()),
            ("Content-Type", "application/json".into()),
        ],
    }
}

fn property(param: &Param) -> Value {
    json!({ "type": param.kind.name(), "description": param.description })
}

fn input_schema(spec: &ToolSpec) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for param in spec.params {
        properties.insert(param.name.to_string(), property(param));
        if param.required {
            required.push(param.name);
        }
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn description(spec: &ToolSpec) -> String {
    format!(
        "{}\n\nWhen: {}\nReturns: {}",
        spec.summary, spec.usage, spec.returns
    )
}

pub fn openai_tool(spec: &ToolSpec) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": description(spec),
            "parameters": input_schema(spec),
        }
    })
}

pub fn anthropic_tool(spec: &ToolSpec) -> Value {
    json!({
        "name": spec.name,
        "description": description(spec),
        "input_schema": input_schema(spec),
    })
}

pub fn gemini_tool(spec: &ToolSpec) -> Value {
    json!({
        "name": spec.name,
        "description": description(spec),
        "parameters": input_schema(spec),
    })
}

pub fn request_body(config: &ProviderConfig, prompt: &str, tools: &[ToolSpec]) -> Value {
    match config.kind {
        Kind::OpenAi => json!({
            "model": config.model,
            "messages": [{ "role": "user", "content": prompt }],
            "tools": tools.iter().map(openai_tool).collect::<Vec<_>>(),
            "tool_choice": "auto",
            "max_tokens": config.max_tokens,
            "stream": false,
        }),
        Kind::Anthropic => json!({
            "model": config.model,
            "max_tokens": config.max_tokens,
            "messages": [{ "role": "user", "content": prompt }],
            "tools": tools.iter().map(anthropic_tool).collect::<Vec<_>>(),
        }),
        Kind::Gemini => json!({
            "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
            "tools": [{ "functionDeclarations": tools.iter().map(gemini_tool).collect::<Vec<_>>() }],
            "generationConfig": { "maxOutputTokens": config.max_tokens },
        }),
    }
}

pub fn parse_reply(kind: Kind, body: &Value) -> Result<Reply, String> {
    match kind {
        Kind::OpenAi => {
            let message = body
                .pointer("/choices/0/message")
                .ok_or("reply has no choices[0].message")?;
            let text = message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut calls = Vec::new();
            if let Some(list) = message.get("tool_calls").and_then(Value::as_array) {
                for call in list {
                    let name = call
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .ok_or("tool call is missing function.name")?;
                    let args = match call.pointer("/function/arguments") {
                        Some(Value::String(raw)) if raw.trim().is_empty() => json!({}),
                        Some(Value::String(raw)) => serde_json::from_str(raw)
                            .map_err(|e| format!("arguments for `{name}`: {e}"))?,
                        Some(other) => other.clone(),
                        None => json!({}),
                    };
                    calls.push((name.to_string(), args));
                }
            }
            Ok(Reply { text, calls })
        }
        Kind::Gemini => {
            let parts = body
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .ok_or("reply has no candidates[0].content.parts")?;
            let mut text = String::new();
            let mut calls = Vec::new();
            for part in parts {
                if let Some(chunk) = part.get("text").and_then(Value::as_str) {
                    text.push_str(chunk);
                }
                if let Some(call) = part.get("functionCall") {
                    let name = call
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or("functionCall is missing name")?;
                    calls.push((
                        name.to_string(),
                        call.get("args").cloned().unwrap_or_else(|| json!({})),
                    ));
                }
            }
            Ok(Reply {
                text: text.trim().to_string(),
                calls,
            })
        }
        Kind::Anthropic => {
            let blocks = body
                .get("content")
                .and_then(Value::as_array)
                .ok_or("reply has no content blocks")?;
            let mut text = String::new();
            let mut calls = Vec::new();
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => text.push_str(block.get("text").and_then(Value::as_str).unwrap_or("")),
                    Some("tool_use") => {
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .ok_or("tool_use block is missing name")?;
                        calls.push((
                            name.to_string(),
                            block.get("input").cloned().unwrap_or_else(|| json!({})),
                        ));
                    }
                    _ => {}
                }
            }
            Ok(Reply {
                text: text.trim().to_string(),
                calls,
            })
        }
    }
}

pub fn complete_with(
    transport: &dyn Transport,
    config: &ProviderConfig,
    prompt: &str,
    tools: &[ToolSpec],
) -> Result<Reply, String> {
    let body = request_body(config, prompt, tools);
    let raw = transport.post_json(&endpoint(config), &headers(config), &body)?;
    parse_reply(config.kind, &raw)
}

pub fn complete(config: &ProviderConfig, prompt: &str, tools: &[ToolSpec]) -> Result<Reply, String> {
    complete_with(&Http, config, prompt, tools)
}

pub fn test(config: &ProviderConfig) -> Result<(String, u128), String> {
    let started = Instant::now();
    let reply = complete(config, "Reply with the single word: ok", &[])?;
    Ok((reply.text, started.elapsed().as_millis()))
}

pub struct ProviderPolicy {
    config: ProviderConfig,
    transport: Box<dyn Transport>,
    pending: VecDeque<Step>,
}

impl ProviderPolicy {
    pub fn new(config: ProviderConfig) -> Self {
        Self::with_transport(config, Box::new(Http))
    }

    pub fn with_transport(config: ProviderConfig, transport: Box<dyn Transport>) -> Self {
        Self {
            config,
            transport,
            pending: VecDeque::new(),
        }
    }
}

impl Policy for ProviderPolicy {
    fn name(&self) -> &str {
        "agent"
    }

    fn next(&mut self, ctx: &PolicyContext) -> Step {
        if let Some(step) = self.pending.pop_front() {
            return step;
        }
        match complete_with(self.transport.as_ref(), &self.config, ctx.prompt, ctx.tools) {
            Ok(reply) => {
                let mut calls: VecDeque<Step> = reply
                    .calls
                    .into_iter()
                    .map(|(name, args)| Step::Call { name, args })
                    .collect();
                let text = reply.text.trim().to_string();
                if calls.is_empty() {
                    // A reply with no tool calls is the answer; asking again
                    // would loop until the budget dies.
                    let answer = if text.is_empty() { "(empty reply)" } else { &text };
                    Step::Finish(answer.to_string())
                } else if !text.is_empty() {
                    self.pending = calls;
                    Step::Say(text)
                } else {
                    let step = calls.pop_front().expect("non-empty");
                    self.pending = calls;
                    step
                }
            }
            Err(error) => Step::Fail(format!("provider: {error}")),
        }
    }
}
