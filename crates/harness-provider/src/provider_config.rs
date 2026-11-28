//! Provider selection: the on-disk `provider.json`, its validation, and the
//! resolution order that lets an environment key stand in for a file.
//!
//! A key is never logged and never exposed through `ProviderView`: the view is
//! what UIs and the daemon serialize.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::presets::{env_key_for, preset};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    #[serde(rename = "openai")]
    OpenAi,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "gemini")]
    Gemini,
}

fn default_max_tokens() -> u32 {
    2048
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    #[serde(default)]
    pub preset: String,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

/// Redacted so a stray `{config:?}` can never publish a key.
impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("kind", &self.kind)
            .field("preset", &self.preset)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field(
                "api_key",
                &if self.api_key.trim().is_empty() {
                    "<none>"
                } else {
                    "<redacted>"
                },
            )
            .field("max_tokens", &self.max_tokens)
            .finish()
    }
}

impl ProviderConfig {
    pub fn defaults(kind: ProviderKind) -> Self {
        let id = match kind {
            ProviderKind::OpenAi => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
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

    /// The serializable/UI-visible projection. Deliberately has no key field.
    pub fn view(&self) -> ProviderView {
        ProviderView {
            kind: self.kind,
            preset: self.preset.clone(),
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            max_tokens: self.max_tokens,
            has_key: !self.api_key.trim().is_empty(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.base_url.starts_with("http://") && !self.base_url.starts_with("https://") {
            return Err("base url must start with http:// or https://".into());
        }
        if self.model.trim().is_empty() {
            return Err("model must not be empty".into());
        }
        if self.api_key.trim().is_empty() && !is_local(&self.base_url) {
            return Err("an api key is required (local endpoints may omit it)".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    pub kind: ProviderKind,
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
    config.validate().ok()?;
    Some(config)
}

pub fn save(config: &ProviderConfig) -> std::io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let encoded = serde_json::to_vec_pretty(config)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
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

/// Where the effective configuration came from. `File` beats everything.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeySource {
    File,
    Env,
    ProviderEnv,
}

#[derive(Clone, Debug)]
pub struct ResolvedProvider {
    pub config: ProviderConfig,
    pub source: KeySource,
}

/// Look up one environment variable, trimmed and non-empty. Tests inject a
/// closure so they never mutate the process environment.
fn nonempty<F: Fn(&str) -> Option<String>>(lookup: &F, name: &str) -> Option<String> {
    lookup(name).filter(|value| !value.trim().is_empty())
}

/// Resolution order: file, then `SIM_HARN_*`, then bare provider keys.
pub fn resolve() -> Option<ResolvedProvider> {
    resolve_with(|name| std::env::var(name).ok())
}

pub fn resolve_with<F>(lookup: F) -> Option<ResolvedProvider>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(config) = load() {
        return Some(ResolvedProvider {
            config,
            source: KeySource::File,
        });
    }
    resolve_env_with(lookup)
}

/// Environment-only resolution: no provider.json consult. Useful to test and
/// to report what the environment would select when a file already exists.
pub fn resolve_env_with<F>(lookup: F) -> Option<ResolvedProvider>
where
    F: Fn(&str) -> Option<String>,
{
    from_env_lookup(&lookup)
}

/// The setup-message path: environment only, no file.
pub fn from_env() -> Option<ProviderConfig> {
    from_env_with(|name| std::env::var(name).ok())
}

pub fn from_env_with<F>(lookup: F) -> Option<ProviderConfig>
where
    F: Fn(&str) -> Option<String>,
{
    from_env_lookup(&lookup).map(|resolved| resolved.config)
}

fn from_env_lookup<F>(lookup: &F) -> Option<ResolvedProvider>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(id) = nonempty(lookup, "SIM_HARN_PROVIDER") {
        if let Some(preset) = preset(&id) {
            let mut config = ProviderConfig::from_preset(preset.id)?;
            apply_overrides(&mut config, lookup);
            if let Some(key) = env_key_for(preset).and_then(|name| nonempty(lookup, name)) {
                config.api_key = key;
            }
            if config.validate().is_ok() {
                return Some(ResolvedProvider {
                    config,
                    source: KeySource::Env,
                });
            }
        }
    }

    // Bare provider keys, in a fixed order so the choice is reproducible.
    for (env_name, preset_id) in [
        ("OPENAI_API_KEY", "openai"),
        ("DEEPSEEK_API_KEY", "deepseek"),
        ("ANTHROPIC_API_KEY", "anthropic"),
    ] {
        if let Some(key) = nonempty(lookup, env_name) {
            let mut config = ProviderConfig::from_preset(preset_id)?;
            config.api_key = key;
            apply_overrides(&mut config, lookup);
            if config.validate().is_ok() {
                return Some(ResolvedProvider {
                    config,
                    source: KeySource::ProviderEnv,
                });
            }
        }
    }
    None
}

fn apply_overrides<F: Fn(&str) -> Option<String>>(config: &mut ProviderConfig, lookup: &F) {
    if let Some(model) = nonempty(lookup, "SIM_HARN_MODEL") {
        config.model = model;
    }
    if let Some(base_url) = nonempty(lookup, "SIM_HARN_BASE_URL") {
        config.base_url = base_url;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn deepseek_preset_is_openai_compatible() {
        let config = ProviderConfig::from_preset("deepseek").expect("preset");
        assert_eq!(config.kind, ProviderKind::OpenAi);
        assert_eq!(config.base_url, "https://api.deepseek.com/v1");
        assert_eq!(config.model, "deepseek-chat");
        assert_eq!(config.max_tokens, 2048);
    }

    #[test]
    fn validation_requires_a_key_unless_local() {
        let mut config = ProviderConfig::from_preset("openai").unwrap();
        assert!(config.validate().is_err());
        config.api_key = "sk-test".into();
        assert!(config.validate().is_ok());

        let mut local = ProviderConfig::from_preset("ollama").unwrap();
        assert!(local.validate().is_ok());
        local.base_url = "ftp://example.com".into();
        assert!(local.validate().is_err());
        local.base_url = "http://localhost:1234/v1".into();
        local.model.clear();
        assert!(local.validate().is_err());
    }

    #[test]
    fn view_never_contains_the_key() {
        let mut config = ProviderConfig::from_preset("openai").unwrap();
        config.api_key = "sk-secret-value".into();
        let view = config.view();
        assert!(view.has_key);
        let encoded = serde_json::to_string(&view).unwrap();
        assert!(!encoded.contains("sk-secret-value"));
        assert!(!format!("{config:?}").contains("sk-secret-value"));
    }

    #[test]
    fn provider_env_resolution_prefers_deepseek_when_only_it_is_set() {
        let resolved = from_env_with(env(&[("DEEPSEEK_API_KEY", "sk-deep")])).expect("resolved");
        assert_eq!(resolved.preset, "deepseek");
        assert_eq!(resolved.kind, ProviderKind::OpenAi);
        assert_eq!(resolved.api_key, "sk-deep");
        assert_eq!(resolved.base_url, "https://api.deepseek.com/v1");

        let resolved = resolve_env_with(env(&[("DEEPSEEK_API_KEY", "sk-deep")])).expect("resolved");
        assert_eq!(resolved.source, KeySource::ProviderEnv);
    }

    #[test]
    fn sim_harn_provider_selects_preset_and_uses_its_env_key() {
        let resolved = from_env_with(env(&[
            ("SIM_HARN_PROVIDER", "deepseek"),
            ("SIM_HARN_MODEL", "deepseek-reasoner"),
            ("SIM_HARN_BASE_URL", "https://example.test/v1"),
            ("DEEPSEEK_API_KEY", "sk-deep"),
            ("OPENAI_API_KEY", "sk-openai"),
        ]))
        .expect("resolved");
        assert_eq!(resolved.preset, "deepseek");
        assert_eq!(resolved.model, "deepseek-reasoner");
        assert_eq!(resolved.base_url, "https://example.test/v1");
        assert_eq!(resolved.api_key, "sk-deep");
        assert_eq!(
            resolve_env_with(env(&[
                ("SIM_HARN_PROVIDER", "deepseek"),
                ("DEEPSEEK_API_KEY", "sk-deep"),
            ]))
            .unwrap()
            .source,
            KeySource::Env
        );
    }

    #[test]
    fn local_preset_resolves_without_a_key() {
        let resolved = from_env_with(env(&[("SIM_HARN_PROVIDER", "ollama")])).expect("resolved");
        assert_eq!(resolved.preset, "ollama");
        assert!(resolved.api_key.is_empty());
    }

    #[test]
    fn no_environment_means_no_provider() {
        assert!(from_env_with(env(&[])).is_none());
    }
}
