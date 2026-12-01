//! The built-in catalog. These descriptors are the contract the model reads,
//! the validator enforces, and the UI documents — one source of truth.

use harness_schema::{ApprovalClass, SandboxClass, SideEffect, ToolDescriptor};
use serde_json::{json, Value};

fn input_schema(required: &[&str], properties: Value) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": properties
    })
}

// The arguments are one catalog row, already ordered like the `ToolDescriptor` fields.
#[allow(clippy::too_many_arguments)]
fn descriptor(
    name: &str,
    title: &str,
    description: String,
    input_schema: Value,
    side_effects: SideEffect,
    sandbox: SandboxClass,
    approval: ApprovalClass,
    timeout_ms: u32,
) -> ToolDescriptor {
    ToolDescriptor {
        name: name.into(),
        title: title.into(),
        description,
        input_schema,
        side_effects,
        sandbox,
        approval,
        timeout_ms,
        version: "1.0.0".into(),
    }
}

pub fn catalog() -> Vec<ToolDescriptor> {
    vec![
        descriptor(
            "read_file",
            "Read file",
            "Read a UTF-8 text file from the workspace.\n\nWhen: before editing or reasoning about code you have not seen. Pass offset/limit for a large file instead of re-reading it whole.\nReturns: numbered lines plus the file's total line count."
                .into(),
            input_schema(
                &["path"],
                json!({
                    "path": { "type": "string", "pattern": "\\S" },
                    "offset": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 2000 }
                }),
            ),
            SideEffect::Read,
            SandboxClass::Optional,
            ApprovalClass::Never,
            5000,
        ),
        descriptor(
            "write_file",
            "Write file",
            "Create a file or replace it whole.\n\nWhen: only for new files or a deliberate full rewrite. For a change to an existing file use edit_file so the diff stays reviewable.\nReturns: bytes written and the resolved path."
                .into(),
            input_schema(
                &["path", "content"],
                json!({
                    "path": { "type": "string", "pattern": "\\S" },
                    "content": { "type": "string" }
                }),
            ),
            SideEffect::Write,
            SandboxClass::Optional,
            ApprovalClass::Policy,
            5000,
        ),
        descriptor(
            "edit_file",
            "Edit file",
            "Replace one exact string in a file.\n\nWhen: include enough surrounding text for the match to be unique. If the text occurs more than once the call fails; pass replace_all only when every occurrence should change.\nReturns: number of replacements and the file's line count."
                .into(),
            input_schema(
                &["path", "old", "new"],
                json!({
                    "path": { "type": "string", "pattern": "\\S" },
                    "old": { "type": "string" },
                    "new": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                }),
            ),
            SideEffect::Write,
            SandboxClass::Optional,
            ApprovalClass::Policy,
            5000,
        ),
        descriptor(
            "list_dir",
            "List directory",
            "List a directory tree by name.\n\nWhen: survey the layout before searching or reading. Depth 1 is one level; raise it only when the tree is small.\nReturns: sorted entries; directories end with a slash."
                .into(),
            input_schema(
                &["path"],
                json!({
                    "path": { "type": "string", "pattern": "\\S" },
                    "depth": { "type": "integer", "minimum": 1, "maximum": 4 }
                }),
            ),
            SideEffect::Read,
            SandboxClass::Optional,
            ApprovalClass::Never,
            5000,
        ),
        descriptor(
            "search",
            "Search",
            "Regex search across workspace text files.\n\nWhen: find definitions, call sites, and error strings. Skips .git, target, and node_modules. Case-sensitive unless the pattern uses (?i).\nReturns: path:line: text for each match, and the match count."
                .into(),
            input_schema(
                &["pattern"],
                json!({
                    "pattern": { "type": "string", "pattern": "\\S" },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 200 }
                }),
            ),
            SideEffect::Read,
            SandboxClass::Optional,
            ApprovalClass::Never,
            10000,
        ),
        descriptor(
            "glob",
            "Glob",
            "Match workspace paths with a glob.\n\nWhen: locate files by name or extension without a shell. `*` stays in one path segment, `**` crosses directories, `?` matches one character.\nReturns: matching paths, one per line."
                .into(),
            input_schema(
                &["pattern"],
                json!({
                    "pattern": { "type": "string", "pattern": "\\S" },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 2000 }
                }),
            ),
            SideEffect::Read,
            SandboxClass::Optional,
            ApprovalClass::Never,
            10000,
        ),
        descriptor(
            "grep",
            "Grep",
            "Regex search across workspace text files.\n\nWhen: find definitions, call sites, and error strings. Same engine as search; use whichever name your prompt expects. Skips .git, target, and node_modules.\nReturns: path:line: text for each match, and the match count."
                .into(),
            input_schema(
                &["pattern"],
                json!({
                    "pattern": { "type": "string", "pattern": "\\S" },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": 200 }
                }),
            ),
            SideEffect::Read,
            SandboxClass::Optional,
            ApprovalClass::Never,
            10000,
        ),
        descriptor(
            "shell",
            "Shell",
            "Run a shell command in the workspace.\n\nWhen: for builds, tests, and git. Prefer read_file, edit_file, and search for file work. Output is capped; a non-zero exit is reported, not treated as a tool failure.\nReturns: exit code, stdout, stderr, and wall time."
                .into(),
            input_schema(
                &["command"],
                json!({
                    "command": { "type": "string", "pattern": "\\S" },
                    "cwd": { "type": "string" },
                    "timeout_s": { "type": "integer", "minimum": 1, "maximum": 120 }
                }),
            ),
            SideEffect::Exec,
            SandboxClass::Required,
            ApprovalClass::Policy,
            120000,
        ),
    ]
}

pub fn find(name: &str) -> Option<ToolDescriptor> {
    catalog().into_iter().find(|tool| tool.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_schema::{schema_document, validate};

    #[test]
    fn every_descriptor_is_schema_valid_and_documented() {
        let schema = schema_document::document("harness/tool-descriptor.schema.json").unwrap();
        let tools = catalog();
        assert_eq!(tools.len(), 8);
        for tool in tools {
            let encoded = serde_json::to_value(&tool).unwrap();
            validate(&schema, &encoded)
                .unwrap_or_else(|errors| panic!("{}: {errors:?}", tool.name));
            assert!(tool.description.contains("When:"), "{}", tool.name);
            assert!(tool.description.contains("Returns:"), "{}", tool.name);
            assert_eq!(tool.input_schema["additionalProperties"], false);
            assert_eq!(tool.input_schema["type"], "object");
        }
    }
}
