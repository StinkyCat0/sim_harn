//! The executable view of a bundle: prompts assembled, middleware resolved,
//! and the tool set checked against the built-in handlers before a run starts.

use std::path::Path;

use harness_schema::{Budget, BundleId, HarnessBundle, MiddlewareKind, ToolDescriptor};

use crate::{bundle_load, ArtifactError};

/// Everything the loop, context compiler, guard, and trace writer need from a
/// bundle, with middleware already folded into booleans and numbers.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecutionProfile {
    pub bundle_id: BundleId,
    pub system_prompt: String,
    pub task_template: String,
    pub stop_rule: String,
    pub tools: Vec<ToolDescriptor>,
    pub budget: Budget,
    pub context_budget_tokens: u32,
    pub reserve_tokens: u32,
    pub soft_guard: bool,
    pub verification: bool,
    pub redaction_patterns: Vec<String>,
}

impl ExecutionProfile {
    /// Fill the task template. Every `{{task}}` is replaced; a template with
    /// no placeholder gets the task appended so the model still sees it.
    pub fn task_prompt(&self, task: &str) -> String {
        if self.task_template.contains("{{task}}") {
            self.task_template.replace("{{task}}", task)
        } else {
            format!("{}\n\nTask: {task}", self.task_template)
        }
    }
}

/// Resolve `bundle` against its on-disk root. Prompt files must exist and
/// every tool name must have a built-in handler.
pub fn execution_profile(
    root: &Path,
    bundle: &HarnessBundle,
) -> Result<ExecutionProfile, ArtifactError> {
    let system = bundle_load::prompt(root, &bundle.prompt_policy.system_file)?;
    let task_template = bundle_load::prompt(root, &bundle.prompt_policy.task_template)?;

    let builtins = harness_tools::catalog();
    for tool in &bundle.tool_catalog {
        if !builtins.iter().any(|builtin| builtin.name == tool.name) {
            return Err(ArtifactError::Invalid(format!(
                "tool `{}` has no built-in handler",
                tool.name
            )));
        }
    }

    let stop_rule = bundle.prompt_policy.stop_rule.clone();
    let system_prompt = if stop_rule.trim().is_empty() {
        system.trim().to_string()
    } else {
        format!("{system}\n\nStop rule: {stop_rule}\n")
            .trim()
            .to_string()
    };

    let mut context_budget_tokens = bundle.budget.max_context_tokens;
    let mut soft_guard = true;
    let mut verification = true;
    let mut redaction_patterns = Vec::new();
    for middleware in &bundle.middleware {
        match middleware.kind {
            MiddlewareKind::Context => {
                if let Some(max_tokens) = middleware.config.max_tokens {
                    context_budget_tokens = max_tokens;
                }
            }
            MiddlewareKind::Guard => {
                if middleware.config.enabled == Some(false) {
                    soft_guard = false;
                }
            }
            MiddlewareKind::Verification => {
                if middleware.config.enabled == Some(false) {
                    verification = false;
                }
            }
            MiddlewareKind::Redaction => {
                if let Some(pattern) = &middleware.config.pattern {
                    redaction_patterns.push(pattern.clone());
                }
            }
        }
    }

    Ok(ExecutionProfile {
        bundle_id: bundle.id.clone(),
        system_prompt,
        task_template,
        stop_rule,
        tools: bundle.tool_catalog.clone(),
        budget: bundle.budget.clone(),
        context_budget_tokens,
        reserve_tokens: 256,
        soft_guard,
        verification,
        redaction_patterns,
    })
}

/// Load the bundle at `root`, then resolve it into an execution profile.
pub fn load_profile(root: &Path) -> Result<ExecutionProfile, ArtifactError> {
    let bundle = bundle_load::load(root)?;
    execution_profile(root, &bundle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_schema::{Middleware, MiddlewareConfig, PromptPolicy};
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "harness-profile-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(path.join("prompts")).unwrap();
        path
    }

    fn bundle() -> HarnessBundle {
        HarnessBundle {
            v: 1,
            id: BundleId::parse("coding-default").unwrap(),
            domain: "coding_source".into(),
            prompt_policy: PromptPolicy {
                system_file: "prompts/system.md".into(),
                task_template: "prompts/task.md".into(),
                stop_rule: "Finish after the verifier passes.".into(),
            },
            tool_catalog: harness_tools::catalog(),
            middleware: Vec::new(),
            budget: Budget::default(),
            editable_surface: vec![
                "harness.json".into(),
                "prompts/system.md".into(),
                "prompts/task.md".into(),
            ],
        }
    }

    fn seed(tag: &str, bundle: &HarnessBundle) -> PathBuf {
        let root = temp_root(tag);
        std::fs::write(
            root.join("harness.json"),
            serde_json::to_vec_pretty(bundle).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("prompts/system.md"), "You are a coding agent.").unwrap();
        std::fs::write(root.join("prompts/task.md"), "Do: {{task}}").unwrap();
        root
    }

    fn middleware(id: &str, kind: MiddlewareKind, config: MiddlewareConfig) -> Middleware {
        Middleware {
            id: id.into(),
            kind,
            config,
        }
    }

    #[test]
    fn system_prompt_appends_the_stop_rule_once() {
        let bundle = bundle();
        let root = seed("stop-rule", &bundle);
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(
            profile.system_prompt,
            "You are a coding agent.\n\nStop rule: Finish after the verifier passes."
        );
        assert_eq!(profile.stop_rule, "Finish after the verifier passes.");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_stop_rule_is_not_appended() {
        let mut bundle = bundle();
        bundle.prompt_policy.stop_rule = "  ".into();
        let root = seed("empty-stop-rule", &bundle);
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(profile.system_prompt, "You are a coding agent.");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_template_replaces_every_placeholder() {
        let bundle = bundle();
        let root = seed("task-template", &bundle);
        std::fs::write(root.join("prompts/task.md"), "{{task}} and {{task}}").unwrap();
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(profile.task_prompt("ship it"), "ship it and ship it");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn task_template_without_placeholder_appends_the_task() {
        let bundle = bundle();
        let root = seed("task-fallback", &bundle);
        std::fs::write(root.join("prompts/task.md"), "Read the repo first.").unwrap();
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(
            profile.task_prompt("ship it"),
            "Read the repo first.\n\nTask: ship it"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn last_context_middleware_overrides_the_budget() {
        let mut bundle = bundle();
        bundle.budget.max_context_tokens = 100;
        bundle.middleware = vec![
            middleware(
                "context-a",
                MiddlewareKind::Context,
                MiddlewareConfig {
                    max_tokens: Some(4096),
                    ..MiddlewareConfig::default()
                },
            ),
            middleware(
                "context-b",
                MiddlewareKind::Context,
                MiddlewareConfig {
                    max_tokens: Some(2048),
                    ..MiddlewareConfig::default()
                },
            ),
        ];
        let root = seed("context", &bundle);
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(profile.context_budget_tokens, 2048);
        assert_eq!(profile.reserve_tokens, 256);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn context_middleware_without_max_tokens_keeps_the_budget() {
        let mut bundle = bundle();
        bundle.budget.max_context_tokens = 777;
        bundle.middleware = vec![middleware(
            "context",
            MiddlewareKind::Context,
            MiddlewareConfig::default(),
        )];
        let root = seed("context-default", &bundle);
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(profile.context_budget_tokens, 777);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn guard_and_verification_are_disabled_only_by_explicit_false() {
        let mut bundle = bundle();
        bundle.middleware = vec![
            middleware(
                "guard",
                MiddlewareKind::Guard,
                MiddlewareConfig {
                    enabled: Some(false),
                    ..MiddlewareConfig::default()
                },
            ),
            middleware(
                "verification",
                MiddlewareKind::Verification,
                MiddlewareConfig {
                    enabled: Some(false),
                    ..MiddlewareConfig::default()
                },
            ),
        ];
        let root = seed("disabled", &bundle);
        let profile = execution_profile(&root, &bundle).unwrap();
        assert!(!profile.soft_guard);
        assert!(!profile.verification);
        std::fs::remove_dir_all(root).unwrap();

        let mut enabled = bundle.clone();
        enabled.middleware = vec![
            middleware(
                "guard",
                MiddlewareKind::Guard,
                MiddlewareConfig {
                    enabled: Some(true),
                    ..MiddlewareConfig::default()
                },
            ),
            middleware(
                "verification",
                MiddlewareKind::Verification,
                MiddlewareConfig::default(),
            ),
        ];
        let root = seed("enabled", &enabled);
        let profile = execution_profile(&root, &enabled).unwrap();
        assert!(profile.soft_guard);
        assert!(profile.verification);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn redaction_patterns_are_collected_in_order() {
        let mut bundle = bundle();
        bundle.middleware = vec![
            middleware(
                "redact-token",
                MiddlewareKind::Redaction,
                MiddlewareConfig {
                    pattern: Some("sk-[a-z0-9]+".into()),
                    ..MiddlewareConfig::default()
                },
            ),
            middleware(
                "redact-empty",
                MiddlewareKind::Redaction,
                MiddlewareConfig::default(),
            ),
            middleware(
                "redact-key",
                MiddlewareKind::Redaction,
                MiddlewareConfig {
                    pattern: Some("ghp_[A-Za-z0-9]+".into()),
                    ..MiddlewareConfig::default()
                },
            ),
        ];
        let root = seed("redaction", &bundle);
        let profile = execution_profile(&root, &bundle).unwrap();
        assert_eq!(
            profile.redaction_patterns,
            vec!["sk-[a-z0-9]+", "ghp_[A-Za-z0-9]+"]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unknown_bundle_tool_is_rejected() {
        let mut bundle = bundle();
        let mut invented = bundle.tool_catalog[0].clone();
        invented.name = "invented_tool".into();
        bundle.tool_catalog.push(invented);
        let root = seed("unknown-tool", &bundle);
        let error = execution_profile(&root, &bundle).unwrap_err();
        assert!(
            matches!(&error, ArtifactError::Invalid(message) if message.contains("invented_tool")),
            "{error:?}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn load_profile_reads_the_bundle_and_its_prompts() {
        let bundle = bundle();
        let root = seed("load", &bundle);
        let profile = load_profile(&root).unwrap();
        assert_eq!(profile.bundle_id.as_str(), "coding-default");
        assert_eq!(profile.tools.len(), 8);
        assert_eq!(profile.task_prompt("go"), "Do: go");
        std::fs::remove_dir_all(root).unwrap();
    }
}
