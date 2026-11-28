//! Preset endpoints. A preset is only a starting point: every field it fills
//! is editable in `provider.json`.

use serde::Serialize;

use crate::provider_config::{AuthMode, ProviderKind};

/// One named provider endpoint. The table is data, not magic: adding a
/// provider means adding a row, never a new branch in the wires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: ProviderKind,
    pub base_url: &'static str,
    pub model: &'static str,
    pub needs_key: bool,
    /// `Subscription` presets authenticate with `sim_harn login`, not a key.
    pub auth: AuthMode,
    /// The model's full context window (prompt plus reply), in tokens.
    pub context_window: u32,
    /// The largest reply the model may produce; the default `maxTokens`.
    pub max_output_tokens: u32,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "openai",
        label: "OpenAI",
        kind: ProviderKind::OpenAi,
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-mini",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 128_000,
        max_output_tokens: 16_384,
    },
    Preset {
        id: "chatgpt-subscription",
        label: "ChatGPT Plus/Pro (subscription)",
        kind: ProviderKind::OpenAiCodex,
        base_url: "https://chatgpt.com/backend-api",
        model: "gpt-5.2-codex",
        needs_key: false,
        auth: AuthMode::Subscription,
        context_window: 400_000,
        max_output_tokens: 128_000,
    },
    Preset {
        id: "anthropic",
        label: "Anthropic",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        model: "claude-sonnet-4-5",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 200_000,
        max_output_tokens: 64_000,
    },
    Preset {
        id: "claude-subscription",
        label: "Claude Pro/Max (subscription)",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        model: "claude-sonnet-4-6",
        needs_key: false,
        auth: AuthMode::Subscription,
        context_window: 200_000,
        max_output_tokens: 64_000,
    },
    Preset {
        id: "gemini",
        label: "Google Gemini",
        kind: ProviderKind::Gemini,
        base_url: "https://generativelanguage.googleapis.com",
        model: "gemini-2.0-flash",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 1_048_576,
        max_output_tokens: 8_192,
    },
    Preset {
        id: "openrouter",
        label: "OpenRouter",
        kind: ProviderKind::OpenAi,
        base_url: "https://openrouter.ai/api/v1",
        model: "deepseek/deepseek-chat",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 128_000,
        max_output_tokens: 8_192,
    },
    Preset {
        id: "groq",
        label: "Groq",
        kind: ProviderKind::OpenAi,
        base_url: "https://api.groq.com/openai/v1",
        model: "llama-3.3-70b-versatile",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 131_072,
        max_output_tokens: 32_768,
    },
    Preset {
        id: "deepseek",
        label: "DeepSeek",
        kind: ProviderKind::OpenAi,
        base_url: "https://api.deepseek.com/v1",
        model: "deepseek-chat",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 128_000,
        max_output_tokens: 8_192,
    },
    Preset {
        id: "mistral",
        label: "Mistral",
        kind: ProviderKind::OpenAi,
        base_url: "https://api.mistral.ai/v1",
        model: "mistral-large-latest",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 131_072,
        max_output_tokens: 8_192,
    },
    Preset {
        id: "xai",
        label: "xAI",
        kind: ProviderKind::OpenAi,
        base_url: "https://api.x.ai/v1",
        model: "grok-2-latest",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 131_072,
        max_output_tokens: 8_192,
    },
    Preset {
        id: "together",
        label: "Together",
        kind: ProviderKind::OpenAi,
        base_url: "https://api.together.xyz/v1",
        model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        needs_key: true,
        auth: AuthMode::ApiKey,
        context_window: 131_072,
        max_output_tokens: 8_192,
    },
    Preset {
        id: "ollama",
        label: "Ollama (local)",
        kind: ProviderKind::OpenAi,
        base_url: "http://127.0.0.1:11434/v1",
        model: "llama3.2",
        needs_key: false,
        auth: AuthMode::ApiKey,
        // Ollama truncates prompts to its `num_ctx`, 4096 by default.
        context_window: 4_096,
        max_output_tokens: 1_024,
    },
];

pub fn presets() -> Vec<Preset> {
    PRESETS.to_vec()
}

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|candidate| candidate.id == id.trim())
}

/// The environment variable a preset normally reads its key from. Used only
/// when the operator selected the preset through `SIM_HARN_PROVIDER`; the
/// environment key is a fallback, never a log line. Subscription presets have
/// none: their tokens come from `sim_harn login`.
pub fn env_key_for(preset: &Preset) -> Option<&'static str> {
    if preset.auth == AuthMode::Subscription {
        return None;
    }
    match preset.id {
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        _ => match preset.kind {
            ProviderKind::OpenAi | ProviderKind::OpenAiCodex => Some("OPENAI_API_KEY"),
            ProviderKind::Anthropic => Some("ANTHROPIC_API_KEY"),
            ProviderKind::Gemini => Some("GEMINI_API_KEY"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_exact_and_ordered() {
        let ids: Vec<&str> = PRESETS.iter().map(|p| p.id).collect();
        assert_eq!(
            ids,
            [
                "openai",
                "chatgpt-subscription",
                "anthropic",
                "claude-subscription",
                "gemini",
                "openrouter",
                "groq",
                "deepseek",
                "mistral",
                "xai",
                "together",
                "ollama",
            ]
        );
        let deepseek = preset("deepseek").expect("deepseek preset");
        assert_eq!(deepseek.kind, ProviderKind::OpenAi);
        assert_eq!(deepseek.base_url, "https://api.deepseek.com/v1");
        assert_eq!(deepseek.model, "deepseek-chat");
        assert!(deepseek.needs_key);
        let ollama = preset("ollama").expect("ollama preset");
        assert!(!ollama.needs_key);
        let claude = preset("claude-subscription").expect("claude subscription preset");
        assert_eq!(claude.kind, ProviderKind::Anthropic);
        assert_eq!(claude.auth, AuthMode::Subscription);
        assert!(!claude.needs_key);
        let chatgpt = preset("chatgpt-subscription").expect("chatgpt subscription preset");
        assert_eq!(chatgpt.kind, ProviderKind::OpenAiCodex);
        assert_eq!(chatgpt.base_url, "https://chatgpt.com/backend-api");
    }

    #[test]
    fn env_key_follows_the_preset() {
        assert_eq!(
            env_key_for(preset("deepseek").unwrap()),
            Some("DEEPSEEK_API_KEY")
        );
        assert_eq!(
            env_key_for(preset("anthropic").unwrap()),
            Some("ANTHROPIC_API_KEY")
        );
        assert_eq!(
            env_key_for(preset("openrouter").unwrap()),
            Some("OPENAI_API_KEY")
        );
        assert_eq!(env_key_for(preset("claude-subscription").unwrap()), None);
        assert_eq!(env_key_for(preset("chatgpt-subscription").unwrap()), None);
    }
}
