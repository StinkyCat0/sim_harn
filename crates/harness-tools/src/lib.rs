//! Tool interface: schemas, argument validation, and dispatch.
//!
//! Specs are hand-written and static on purpose. They are the contract the
//! model reads, the validator enforces, and the UI documents — one source of
//! truth. `validate` is strict: unknown parameters are errors, not warnings,
//! because a model that invents fields is usually also wrong about intent.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use harness_sandbox::Sandbox;

use serde::Serialize;
use serde_json::{Map, Value};

pub mod fs_ops;
pub mod parse;
pub mod search;
pub mod shell;

use parse::ParsedCall;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    String,
    Integer,
    Boolean,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::String => "string",
            Kind::Integer => "integer",
            Kind::Boolean => "boolean",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
    pub description: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: &'static str,
    pub summary: &'static str,
    /// When to reach for this tool, and when not to.
    pub usage: &'static str,
    pub params: &'static [Param],
    pub returns: &'static str,
}

pub const CATALOG: &[ToolSpec] = &[
    ToolSpec {
        name: "read_file",
        summary: "Read a UTF-8 text file from the workspace.",
        usage: "Use before editing or reasoning about code you have not seen. Pass offset/limit for a large file instead of re-reading it whole; never guess at contents you can read.",
        params: &[
            Param {
                name: "path",
                kind: Kind::String,
                required: true,
                description: "Workspace-relative file path.",
            },
            Param {
                name: "offset",
                kind: Kind::Integer,
                required: false,
                description: "1-based first line to return. Default 1.",
            },
            Param {
                name: "limit",
                kind: Kind::Integer,
                required: false,
                description: "Maximum lines to return. Default 200.",
            },
        ],
        returns: "Numbered lines, plus the file's total line count.",
    },
    ToolSpec {
        name: "write_file",
        summary: "Create a file or replace it whole.",
        usage: "Only for new files or a deliberate full rewrite. For a change to an existing file use edit_file so the diff stays reviewable.",
        params: &[
            Param {
                name: "path",
                kind: Kind::String,
                required: true,
                description: "Workspace-relative destination.",
            },
            Param {
                name: "content",
                kind: Kind::String,
                required: true,
                description: "Complete new contents, UTF-8.",
            },
        ],
        returns: "Bytes written and the resolved path.",
    },
    ToolSpec {
        name: "edit_file",
        summary: "Replace one exact string in a file.",
        usage: "Include enough surrounding text for the match to be unique. If the text occurs more than once the call fails; pass replace_all only when every occurrence should change.",
        params: &[
            Param {
                name: "path",
                kind: Kind::String,
                required: true,
                description: "Workspace-relative file path.",
            },
            Param {
                name: "old",
                kind: Kind::String,
                required: true,
                description: "Exact text to replace, including whitespace.",
            },
            Param {
                name: "new",
                kind: Kind::String,
                required: true,
                description: "Replacement text.",
            },
            Param {
                name: "replace_all",
                kind: Kind::Boolean,
                required: false,
                description: "Replace every occurrence. Default false.",
            },
        ],
        returns: "Number of replacements and the file's line count.",
    },
    ToolSpec {
        name: "list_dir",
        summary: "List a directory tree by name.",
        usage: "Survey the layout before searching or reading. Depth 1 is one level; raise it only when the tree is small.",
        params: &[
            Param {
                name: "path",
                kind: Kind::String,
                required: true,
                description: "Workspace-relative directory. Use \".\" for the root.",
            },
            Param {
                name: "depth",
                kind: Kind::Integer,
                required: false,
                description: "Levels to descend, 1-4. Default 1.",
            },
        ],
        returns: "Sorted entries; directories end with a slash.",
    },
    ToolSpec {
        name: "search",
        summary: "Regex search across workspace text files.",
        usage: "Find definitions, call sites, and error strings. Skips .git, target, and node_modules. Case-sensitive unless the pattern uses (?i).",
        params: &[
            Param {
                name: "pattern",
                kind: Kind::String,
                required: true,
                description: "Rust regex syntax.",
            },
            Param {
                name: "path",
                kind: Kind::String,
                required: false,
                description: "Directory to search, workspace-relative. Default \".\".",
            },
            Param {
                name: "max_results",
                kind: Kind::Integer,
                required: false,
                description: "Stop after this many matching lines. Default 40.",
            },
        ],
        returns: "path:line: text for each match, and the match count.",
    },
    ToolSpec {
        name: "shell",
        summary: "Run a shell command in the workspace.",
        usage: "For builds, tests, and git. Prefer read_file, edit_file, and search for file work. Output is capped; a non-zero exit is reported, not treated as a tool failure.",
        params: &[
            Param {
                name: "command",
                kind: Kind::String,
                required: true,
                description: "Command line, run through sh -c.",
            },
            Param {
                name: "cwd",
                kind: Kind::String,
                required: false,
                description: "Working directory, workspace-relative. Default \".\".",
            },
            Param {
                name: "timeout_s",
                kind: Kind::Integer,
                required: false,
                description: "Seconds before the process is killed. Default 30, max 120.",
            },
        ],
        returns: "Exit code, stdout, stderr, and wall time.",
    },
];

pub fn catalog() -> &'static [ToolSpec] {
    CATALOG
}

pub fn spec(name: &str) -> Option<&'static ToolSpec> {
    catalog().iter().find(|s| s.name == name)
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolError {
    Parse {
        message: String,
    },
    UnknownTool {
        name: String,
    },
    InvalidArgs {
        field: String,
        message: String,
    },
    Denied {
        reason: String,
    },
    Failed {
        message: String,
    },
    Timeout {
        seconds: u64,
    },
}

impl ToolError {
    pub fn message(&self) -> String {
        match self {
            ToolError::Parse { message } => format!("parse: {message}"),
            ToolError::UnknownTool { name } => format!("unknown tool `{name}`"),
            ToolError::InvalidArgs { field, message } => format!("invalid `{field}`: {message}"),
            ToolError::Denied { reason } => format!("denied: {reason}"),
            ToolError::Failed { message } => message.clone(),
            ToolError::Timeout { seconds } => format!("timed out after {seconds}s"),
        }
    }
}

/// Validated tool arguments. Accessors return defaults rather than panicking:
/// validation already rejected missing required values and wrong types.
#[derive(Clone, Debug)]
pub struct Args(Map<String, Value>);

impl Args {
    pub fn str(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or("")
    }

    pub fn opt_str(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Value::as_str)
    }

    pub fn int(&self, key: &str) -> Option<u64> {
        self.0.get(key).and_then(Value::as_u64)
    }

    pub fn int_or(&self, key: &str, default: u64) -> u64 {
        self.int(key).unwrap_or(default)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.0.get(key).and_then(Value::as_bool).unwrap_or(false)
    }
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Strict check: required fields present, types exact, no invented fields.
pub fn validate(spec: &ToolSpec, args: &Value) -> Result<Args, ToolError> {
    let obj = args.as_object().ok_or_else(|| ToolError::InvalidArgs {
        field: "arguments".into(),
        message: format!("expected an object, got {}", json_type(args)),
    })?;

    for key in obj.keys() {
        if !spec.params.iter().any(|p| p.name == key) {
            let allowed: Vec<&str> = spec.params.iter().map(|p| p.name).collect();
            return Err(ToolError::InvalidArgs {
                field: key.clone(),
                message: format!("unknown parameter; allowed: {}", allowed.join(", ")),
            });
        }
    }

    for param in spec.params {
        match obj.get(param.name) {
            None if param.required => {
                return Err(ToolError::InvalidArgs {
                    field: param.name.into(),
                    message: "missing required parameter".into(),
                })
            }
            None => {}
            Some(value) => {
                let ok = match param.kind {
                    Kind::String => value.is_string(),
                    Kind::Integer => value.as_u64().is_some(),
                    Kind::Boolean => value.is_boolean(),
                };
                if !ok {
                    return Err(ToolError::InvalidArgs {
                        field: param.name.into(),
                        message: format!("expected {}, got {}", param.kind.name(), json_type(value)),
                    });
                }
            }
        }
    }

    Ok(Args(obj.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read_spec() -> &'static ToolSpec {
        spec("read_file").unwrap()
    }

    #[test]
    fn accepts_valid_arguments() {
        let args = validate(read_spec(), &json!({ "path": "src/lib.rs", "limit": 20 })).unwrap();
        assert_eq!(args.str("path"), "src/lib.rs");
        assert_eq!(args.int("limit"), Some(20));
        assert_eq!(args.int_or("offset", 1), 1);
    }

    #[test]
    fn rejects_missing_required() {
        let err = validate(read_spec(), &json!({ "limit": 5 })).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs { field, .. } if field == "path"));
    }

    #[test]
    fn rejects_unknown_parameter() {
        let err = validate(read_spec(), &json!({ "path": "x", "verbosity": 3 })).unwrap_err();
        match err {
            ToolError::InvalidArgs { field, message } => {
                assert_eq!(field, "verbosity");
                assert!(message.contains("allowed: path, offset, limit"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_wrong_type() {
        let err = validate(read_spec(), &json!({ "path": 7 })).unwrap_err();
        match err {
            ToolError::InvalidArgs { field, message } => {
                assert_eq!(field, "path");
                assert!(message.contains("expected string, got number"));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_non_object_arguments() {
        let err = validate(read_spec(), &json!("src/lib.rs")).unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs { .. }));
    }

    #[test]
    fn catalog_is_documented() {
        for spec in catalog() {
            assert!(!spec.summary.is_empty(), "{}", spec.name);
            assert!(!spec.usage.is_empty(), "{}", spec.name);
            assert!(!spec.returns.is_empty(), "{}", spec.name);
            assert!(!spec.params.is_empty(), "{}", spec.name);
            for param in spec.params {
                assert!(!param.description.is_empty(), "{}.{}", spec.name, param.name);
            }
            assert!(spec.params.iter().any(|p| p.required), "{}", spec.name);
        }
    }
}

/// Dispatches parsed calls against one workspace root.
pub struct Router {
    root: PathBuf,
    sandbox: Arc<Sandbox>,
    allow_shell: bool,
    max_output: usize,
}

impl Router {
    pub fn new(root: impl Into<PathBuf>) -> std::io::Result<Self> {
        let root = root.into().canonicalize()?;
        let mut config = harness_sandbox::Config::new(root.clone());
        config.network = std::env::var("SIM_HARN_SANDBOX_NET")
            .map(|v| v == "1")
            .unwrap_or(false);
        let sandbox = Sandbox::new(config)?;
        Ok(Self {
            root,
            sandbox: Arc::new(sandbox),
            allow_shell: true,
            max_output: 16 * 1024,
        })
    }

    pub fn allow_shell(mut self, allow: bool) -> Self {
        self.allow_shell = allow;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    pub fn sandbox_arc(&self) -> Arc<Sandbox> {
        Arc::clone(&self.sandbox)
    }

    pub fn dispatch(&self, call: &ParsedCall) -> ToolOutcome {
        let started = Instant::now();
        let result = self.run(call);
        let duration_us = started.elapsed().as_micros() as u64;
        match result {
            Ok(output) => ToolOutcome {
                call_id: call.id.clone(),
                name: call.name.clone(),
                ok: true,
                output: self.cap(output),
                error: None,
                duration_us,
            },
            Err(error) => ToolOutcome {
                call_id: call.id.clone(),
                name: call.name.clone(),
                ok: false,
                output: String::new(),
                error: Some(error),
                duration_us,
            },
        }
    }

    /// Parse raw model output and execute every call in order.
    pub fn route(&self, text: &str) -> RouteReport {
        let started = Instant::now();
        let parsed = parse::parse_calls(text);
        let elapsed = |t: Instant| t.elapsed().as_micros() as u64;

        let calls = match parsed {
            Ok(calls) if calls.len() > 32 => {
                return RouteReport {
                    calls: Vec::new(),
                    outcomes: Vec::new(),
                    error: Some(ToolError::Parse {
                        message: format!("{} tool calls in one output; limit is 32", calls.len()),
                    }),
                    elapsed_us: elapsed(started),
                }
            }
            Ok(calls) => calls,
            Err(error) => {
                return RouteReport {
                    calls: Vec::new(),
                    outcomes: Vec::new(),
                    error: Some(error),
                    elapsed_us: elapsed(started),
                }
            }
        };

        let views = calls
            .iter()
            .map(|call| CallView {
                id: call.id.clone(),
                name: call.name.clone(),
                args: call.args.clone(),
                format: call.format.label().to_string(),
            })
            .collect();
        let outcomes = calls.iter().map(|call| self.dispatch(call)).collect();

        RouteReport {
            calls: views,
            outcomes,
            error: None,
            elapsed_us: elapsed(started),
        }
    }

    fn run(&self, call: &ParsedCall) -> Result<String, ToolError> {
        let spec = spec(&call.name).ok_or_else(|| ToolError::UnknownTool {
            name: call.name.clone(),
        })?;
        let args = validate(spec, &call.args)?;
        match call.name.as_str() {
            "read_file" => fs_ops::read_file(self, &args),
            "write_file" => fs_ops::write_file(self, &args),
            "edit_file" => fs_ops::edit_file(self, &args),
            "list_dir" => fs_ops::list_dir(self, &args),
            "search" => search::search(self, &args),
            "shell" => {
                if !self.allow_shell {
                    return Err(ToolError::Denied {
                        reason: "shell is disabled for this harness".into(),
                    });
                }
                shell::run(self, &args)
            }
            other => Err(ToolError::UnknownTool {
                name: other.to_string(),
            }),
        }
    }

    /// Confine a user-supplied path to the workspace. Rejects absolute paths,
    /// `..`, NUL bytes, and symlinks whose target resolves outside the root.
    pub(crate) fn resolve(&self, raw: &str) -> Result<PathBuf, ToolError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(ToolError::InvalidArgs {
                field: "path".into(),
                message: "must not be empty".into(),
            });
        }
        if raw.contains('\0') {
            return Err(ToolError::Denied {
                reason: "path contains a NUL byte".into(),
            });
        }
        let input = Path::new(raw);
        if input.is_absolute() {
            return Err(ToolError::Denied {
                reason: "absolute paths are not allowed".into(),
            });
        }

        let mut target = self.root.clone();
        for component in input.components() {
            match component {
                Component::Normal(part) => target.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    return Err(ToolError::Denied {
                        reason: "`..` is not allowed".into(),
                    })
                }
                _ => {
                    return Err(ToolError::Denied {
                        reason: "unsupported path component".into(),
                    })
                }
            }
        }

        if target.exists() {
            let canonical = target.canonicalize().map_err(|e| ToolError::Failed {
                message: format!("{}: {e}", target.display()),
            })?;
            if !canonical.starts_with(&self.root) {
                return Err(ToolError::Denied {
                    reason: "path escapes the workspace".into(),
                });
            }
            return Ok(canonical);
        }

        // The target may not exist yet. Canonicalize the nearest existing
        // ancestor (which resolves any symlink in the chain) and append the
        // fresh components; `..` and absolute paths were rejected above.
        let mut ancestor = target.clone();
        let mut created: Vec<std::ffi::OsString> = Vec::new();
        while !ancestor.exists() {
            let name = ancestor.file_name().ok_or_else(|| ToolError::Denied {
                reason: "path has no existing ancestor".into(),
            })?;
            created.push(name.to_owned());
            if !ancestor.pop() {
                return Err(ToolError::Denied {
                    reason: "path has no existing ancestor".into(),
                });
            }
        }
        let canonical = ancestor.canonicalize().map_err(|e| ToolError::Failed {
            message: format!("{}: {e}", ancestor.display()),
        })?;
        if !canonical.starts_with(&self.root) {
            return Err(ToolError::Denied {
                reason: "path escapes the workspace".into(),
            });
        }
        let mut resolved = canonical;
        for name in created.iter().rev() {
            resolved.push(name);
        }
        Ok(resolved)
    }

    fn cap(&self, text: String) -> String {
        if text.len() <= self.max_output {
            return text;
        }
        let head = take_prefix(&text, self.max_output * 6 / 10);
        let tail = take_suffix(&text, self.max_output * 3 / 10);
        let omitted = text.len().saturating_sub(head.len() + tail.len());
        format!("{head}\n… [{omitted} bytes omitted] …\n{tail}")
    }
}

pub(crate) fn rel(router: &Router, path: &Path) -> String {
    let stripped = path.strip_prefix(router.root()).unwrap_or(path);
    let shown = stripped.display().to_string();
    if shown.is_empty() {
        ".".into()
    } else {
        shown
    }
}

fn take_prefix(text: &str, max: usize) -> &str {
    let mut end = 0;
    for (i, c) in text.char_indices() {
        if i + c.len_utf8() > max {
            break;
        }
        end = i + c.len_utf8();
    }
    &text[..end]
}

fn take_suffix(text: &str, max: usize) -> &str {
    let mut start = text.len();
    for (i, c) in text.char_indices().rev() {
        if text.len() - i > max {
            break;
        }
        start = i;
        let _ = c;
    }
    &text[start..]
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutcome {
    pub call_id: Option<String>,
    pub name: String,
    pub ok: bool,
    pub output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
    pub duration_us: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallView {
    pub id: Option<String>,
    pub name: String,
    pub args: Value,
    pub format: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteReport {
    pub calls: Vec<CallView>,
    pub outcomes: Vec<ToolOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ToolError>,
    pub elapsed_us: u64,
}
