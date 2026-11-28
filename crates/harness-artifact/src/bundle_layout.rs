//! On-disk layout of a harness bundle: one JSON file plus two prompt files.
//! The editable surface is exactly those three, always relative.

use std::path::{Path, PathBuf};

use harness_schema::BundleId;

pub const HARNESS_FILE: &str = "harness.json";
pub const SYSTEM_FILE: &str = "prompts/system.md";
pub const TASK_FILE: &str = "prompts/task.md";

pub fn default_editable_surface() -> Vec<String> {
    vec![
        HARNESS_FILE.to_string(),
        SYSTEM_FILE.to_string(),
        TASK_FILE.to_string(),
    ]
}

pub fn ensure_layout(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(root.join("prompts"))
}

/// The seed context ceiling: as large as any preset model's window, so a
/// model run is bounded by its model (`ProviderConfig::fit_window`), not by
/// the harness. A bundle edit may still lower it.
pub const SEED_CONTEXT_TOKENS: u32 = 1_048_576;

/// Create the seed bundle for `init`: three files, schema-valid, digestible.
pub fn init_bundle(state_root: &Path, id: &BundleId, domain: &str) -> std::io::Result<PathBuf> {
    let root = state_root.join("harness").join(id.as_str());
    ensure_layout(&root)?;
    let bundle = harness_schema::HarnessBundle {
        v: 1,
        id: id.clone(),
        domain: domain.to_string(),
        prompt_policy: harness_schema::PromptPolicy {
            system_file: SYSTEM_FILE.to_string(),
            task_template: TASK_FILE.to_string(),
            stop_rule: "Finish only after the narrowest verifier passes.".to_string(),
        },
        tool_catalog: harness_tools::catalog(),
        middleware: vec![harness_schema::Middleware {
            id: "context_window".into(),
            kind: harness_schema::MiddlewareKind::Context,
            config: harness_schema::MiddlewareConfig {
                enabled: Some(true),
                max_tokens: Some(SEED_CONTEXT_TOKENS),
                pattern: None,
            },
        }],
        budget: {
            let defaults = harness_schema::Budget::default();
            harness_schema::Budget {
                max_context_tokens: SEED_CONTEXT_TOKENS,
                // Every turn may fill the window.
                max_total_tokens: SEED_CONTEXT_TOKENS.saturating_mul(defaults.max_turns),
                ..defaults
            }
        },
        editable_surface: default_editable_surface(),
    };
    let encoded = serde_json::to_vec_pretty(&bundle)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    std::fs::write(root.join(HARNESS_FILE), encoded)?;
    std::fs::write(
        root.join(SYSTEM_FILE),
        "You are a coding agent working inside the user's repository. Read the code before editing, use the narrowest tool that fits, run a verifier after a change, and never claim a result you did not observe. Keep changes small and explain them in a short final report.\n",
    )?;
    std::fs::write(
        root.join(TASK_FILE),
        "Task:\n{{task}}\n\nStop only after the narrowest verifier passes.\n",
    )?;
    Ok(root)
}
