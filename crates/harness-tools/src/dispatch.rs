//! Path confinement and the single dispatch point for built-in tools.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use harness_protocol::tool_server::{Refusal, ToolCallOutcome, ToolProvider};
use harness_protocol::HarnessMeta;
use harness_sandbox::{Config as SandboxConfig, Sandbox};
use harness_schema::SandboxClass;
use serde_json::Value;

use crate::argument_validation::{validate_arguments, Args};
use crate::tool_catalog;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolFailure {
    UnknownTool { name: String },
    InvalidArgs { pointer: String, message: String },
    Denied { reason: String },
    Failed { message: String },
    Timeout { seconds: u64 },
}

impl ToolFailure {
    pub fn message(&self) -> String {
        match self {
            ToolFailure::UnknownTool { name } => format!("unknown tool `{name}`"),
            ToolFailure::InvalidArgs { pointer, message } => {
                format!("invalid `{pointer}`: {message}")
            }
            ToolFailure::Denied { reason } => format!("denied: {reason}"),
            ToolFailure::Failed { message } => message.clone(),
            ToolFailure::Timeout { seconds } => format!("timed out after {seconds}s"),
        }
    }
}

/// A canonical workspace root. Every path a tool receives is relative and is
/// rejected if it is absolute, contains `..`, a NUL, or resolves outside.
#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    pub fn new(root: impl AsRef<Path>) -> std::io::Result<Self> {
        Ok(Self {
            root: root.as_ref().canonicalize()?,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn rel(&self, path: &Path) -> String {
        let stripped = path.strip_prefix(&self.root).unwrap_or(path);
        let shown = stripped.display().to_string();
        if shown.is_empty() {
            ".".into()
        } else {
            shown
        }
    }

    pub fn resolve(&self, raw: &str) -> Result<PathBuf, ToolFailure> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(ToolFailure::InvalidArgs {
                pointer: "path".into(),
                message: "must not be empty".into(),
            });
        }
        if raw.contains('\0') {
            return Err(ToolFailure::Denied {
                reason: "path contains a NUL byte".into(),
            });
        }
        let input = Path::new(raw);
        if input.is_absolute() {
            return Err(ToolFailure::Denied {
                reason: "absolute paths are not allowed".into(),
            });
        }

        let mut target = self.root.clone();
        for component in input.components() {
            match component {
                Component::Normal(part) => target.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    return Err(ToolFailure::Denied {
                        reason: "`..` is not allowed".into(),
                    })
                }
                _ => {
                    return Err(ToolFailure::Denied {
                        reason: "unsupported path component".into(),
                    })
                }
            }
        }

        if target.exists() {
            let canonical = target.canonicalize().map_err(|error| ToolFailure::Failed {
                message: format!("{}: {error}", target.display()),
            })?;
            if !canonical.starts_with(&self.root) {
                return Err(ToolFailure::Denied {
                    reason: "path escapes the workspace".into(),
                });
            }
            return Ok(canonical);
        }

        // The target may not exist yet. Canonicalize the nearest existing
        // ancestor (resolving symlinks) and append the fresh components.
        let mut ancestor = target.clone();
        let mut created: Vec<std::ffi::OsString> = Vec::new();
        while !ancestor.exists() {
            let name = ancestor.file_name().ok_or_else(|| ToolFailure::Denied {
                reason: "path has no existing ancestor".into(),
            })?;
            created.push(name.to_owned());
            if !ancestor.pop() {
                return Err(ToolFailure::Denied {
                    reason: "path has no existing ancestor".into(),
                });
            }
        }
        let canonical = ancestor
            .canonicalize()
            .map_err(|error| ToolFailure::Failed {
                message: format!("{}: {error}", ancestor.display()),
            })?;
        if !canonical.starts_with(&self.root) {
            return Err(ToolFailure::Denied {
                reason: "path escapes the workspace".into(),
            });
        }
        let mut resolved = canonical;
        for name in created.iter().rev() {
            resolved.push(name);
        }
        Ok(resolved)
    }
}

/// Built-ins and external HMP servers answer the same trait, so the loop does
/// not care which one it is holding.
pub struct BuiltinProvider {
    workspace: Workspace,
    sandbox: Arc<Sandbox>,
    allow_shell: bool,
    descriptors: Vec<harness_schema::ToolDescriptor>,
    guard: Option<harness_guard::GuardRules>,
}

fn has_handler(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "write_file"
            | "edit_file"
            | "list_dir"
            | "search"
            | "glob"
            | "grep"
            | "shell"
    )
}

impl BuiltinProvider {
    pub fn new(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let workspace = Workspace::new(root)?;
        let mut config = SandboxConfig::new(workspace.root());
        config.network = std::env::var("SIM_HARN_SANDBOX_NET")
            .map(|value| value == "1")
            .unwrap_or(false);
        let sandbox = Sandbox::new(config)?;
        Ok(Self {
            workspace,
            sandbox: Arc::new(sandbox),
            allow_shell: true,
            descriptors: tool_catalog::catalog(),
            guard: None,
        })
    }

    /// Build a provider whose visible tool set is exactly `descriptors`. Every
    /// name must have a built-in handler; anything else is a bundle error, not
    /// a runtime surprise. The workspace is the current directory (useful for
    /// protocol and descriptor tests); use `new` when a run needs its own root.
    pub fn with_descriptors(
        descriptors: Vec<harness_schema::ToolDescriptor>,
    ) -> std::io::Result<Self> {
        let root = std::env::current_dir()?;
        Self::with_descriptors_at(root, descriptors)
    }

    /// Same as `with_descriptors`, but the workspace is explicit. Runs and
    /// eval fixtures use this so path confinement applies to their own root.
    pub fn with_descriptors_at(
        root: impl AsRef<Path>,
        descriptors: Vec<harness_schema::ToolDescriptor>,
    ) -> std::io::Result<Self> {
        let mut provider = Self::new(root)?;
        provider.set_descriptors(descriptors)?;
        Ok(provider)
    }

    fn set_descriptors(
        &mut self,
        descriptors: Vec<harness_schema::ToolDescriptor>,
    ) -> std::io::Result<()> {
        if let Some(missing) = descriptors.iter().find(|tool| !has_handler(&tool.name)) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("tool `{}` has no built-in handler", missing.name),
            ));
        }
        self.descriptors = descriptors;
        Ok(())
    }

    pub fn descriptors(&self) -> &[harness_schema::ToolDescriptor] {
        &self.descriptors
    }

    pub fn allow_shell(mut self, allow: bool) -> Self {
        self.allow_shell = allow;
        self
    }

    /// Enforce guard rules inside dispatch. The loop normally checks first;
    /// this protects direct callers such as `sim_harn tool-serve`.
    pub fn with_guard(mut self, rules: harness_guard::GuardRules) -> Self {
        self.guard = Some(rules);
        self
    }

    pub fn root(&self) -> &Path {
        self.workspace.root()
    }

    pub fn sandbox_arc(&self) -> Arc<Sandbox> {
        Arc::clone(&self.sandbox)
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn dispatch(&self, name: &str, arguments: &Value) -> ToolCallOutcome {
        let started = Instant::now();
        let Some(descriptor) = self.descriptors.iter().find(|tool| tool.name == name) else {
            return failure(
                ToolFailure::UnknownTool {
                    name: name.to_string(),
                },
                started,
            );
        };
        if let Err(errors) = validate_arguments(&descriptor, arguments) {
            let detail = errors
                .iter()
                .map(|error| format!("{} at {}", error.keyword, error.pointer))
                .collect::<Vec<_>>()
                .join(", ");
            return failure(
                ToolFailure::InvalidArgs {
                    pointer: "arguments".into(),
                    message: detail,
                },
                started,
            );
        }
        if let Some(rules) = &self.guard {
            match harness_guard::check(descriptor, arguments, rules) {
                harness_guard::Verdict::Allow => {}
                harness_guard::Verdict::Deny { rule } => {
                    return ToolCallOutcome {
                        content: Vec::new(),
                        structured: None,
                        is_error: true,
                        exit_code: None,
                        sandboxed: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                        refusal: Some(Refusal::GuardDenied(rule)),
                    };
                }
                harness_guard::Verdict::RequireApproval => {
                    return ToolCallOutcome {
                        content: Vec::new(),
                        structured: None,
                        is_error: true,
                        exit_code: None,
                        sandboxed: false,
                        duration_ms: started.elapsed().as_millis() as u64,
                        refusal: Some(Refusal::ApprovalRequired(format!(
                            "`{name}` requires an explicit grant"
                        ))),
                    };
                }
            }
        }
        if descriptor.sandbox == SandboxClass::Required
            && !self.sandbox.capabilities().filesystem_isolated
        {
            return ToolCallOutcome {
                content: Vec::new(),
                structured: None,
                is_error: true,
                exit_code: None,
                sandboxed: false,
                duration_ms: started.elapsed().as_millis() as u64,
                refusal: Some(Refusal::SandboxUnavailable(format!(
                    "`{name}` requires filesystem isolation and bwrap is unavailable"
                ))),
            };
        }

        let args = Args::new(arguments);
        match name {
            "read_file" => match crate::fs_ops::read_file(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "write_file" => match crate::fs_ops::write_file(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "edit_file" => match crate::edit_ops::edit_file(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "list_dir" => match crate::fs_ops::list_dir(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "search" => match crate::search::search(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "grep" => match crate::search::search(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "glob" => match crate::glob::glob(&self.workspace, &args) {
                Ok(text) => success(text, None, false, started),
                Err(error) => failure(error, started),
            },
            "shell" => {
                if !self.allow_shell {
                    return failure(
                        ToolFailure::Denied {
                            reason: "shell is disabled for this harness".into(),
                        },
                        started,
                    );
                }
                match crate::shell_tool::run(&self.sandbox, &self.workspace, &args) {
                    Ok((text, exit_code)) => success(text, exit_code, true, started),
                    Err(error) => failure(error, started),
                }
            }
            other => failure(
                ToolFailure::UnknownTool {
                    name: other.to_string(),
                },
                started,
            ),
        }
    }
}

impl ToolProvider for BuiltinProvider {
    fn list_tools(&self) -> Vec<harness_schema::ToolDescriptor> {
        self.descriptors.clone()
    }

    fn call(
        &mut self,
        name: &str,
        arguments: &Value,
        _meta: Option<&HarnessMeta>,
    ) -> ToolCallOutcome {
        self.dispatch(name, arguments)
    }
}

fn success(
    text: String,
    exit_code: Option<i32>,
    sandboxed: bool,
    started: Instant,
) -> ToolCallOutcome {
    ToolCallOutcome {
        content: vec![harness_schema::ContentBlock::text(text)],
        structured: None,
        is_error: false,
        exit_code,
        sandboxed,
        duration_ms: started.elapsed().as_millis() as u64,
        refusal: None,
    }
}

fn failure(error: ToolFailure, started: Instant) -> ToolCallOutcome {
    ToolCallOutcome {
        content: vec![harness_schema::ContentBlock::text(error.message())],
        structured: None,
        is_error: true,
        exit_code: None,
        sandboxed: false,
        duration_ms: started.elapsed().as_millis() as u64,
        refusal: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_workspace(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "harness-tools-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn default_provider_lists_eight_tools() {
        let root = temp_workspace("default");
        let provider = BuiltinProvider::new(&root).unwrap();
        assert_eq!(provider.descriptors().len(), 8);
        let names = provider
            .list_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "read_file",
                "write_file",
                "edit_file",
                "list_dir",
                "search",
                "glob",
                "grep",
                "shell"
            ]
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_descriptors_limits_listing_and_dispatch() {
        let root = temp_workspace("subset");
        std::fs::write(root.join("note.txt"), "hello\n").unwrap();
        let read = tool_catalog::find("read_file").unwrap();
        let provider = BuiltinProvider::with_descriptors_at(&root, vec![read]).unwrap();
        assert_eq!(provider.descriptors().len(), 1);
        assert_eq!(provider.list_tools().len(), 1);
        assert_eq!(provider.list_tools()[0].name, "read_file");
        let read_outcome = provider.dispatch("read_file", &json!({"path": "note.txt"}));
        assert!(!read_outcome.is_error, "{:?}", read_outcome.content);
        let unknown = provider.dispatch("write_file", &json!({"path": "x", "content": "y"}));
        assert!(unknown.is_error);
        assert_eq!(unknown.content.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn with_descriptors_rejects_a_name_without_a_handler() {
        let mut descriptor = tool_catalog::find("read_file").unwrap();
        descriptor.name = "not_a_builtin".into();
        let error = match BuiltinProvider::with_descriptors(vec![descriptor]) {
            Ok(_) => panic!("a descriptor without a handler must be rejected"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("not_a_builtin"));
    }
}
