//! One JSONL file per run. Every record is validated against
//! `trace-record.schema.json` before it is written, so a trace cannot silently
//! drift from the schema the inspector and conformance tests rely on.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use harness_schema::{schema_document, validate, RunId, TraceRecord};
use serde_json::Value;

pub struct TraceWriter {
    path: PathBuf,
    file: File,
    schema: Value,
    patterns: Vec<String>,
}

impl TraceWriter {
    pub fn create(run_dir: &Path, run_id: &RunId) -> std::io::Result<Self> {
        std::fs::create_dir_all(run_dir)?;
        let path = run_dir.join("trace.jsonl");
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&path)?;
        let schema = schema_document::document("harness/trace-record.schema.json")
            .expect("trace schema is embedded");
        let _ = run_id;
        Ok(Self {
            path,
            file,
            schema,
            patterns: Vec::new(),
        })
    }

    /// Bundle-specific patterns apply on top of the built-in credential rules.
    pub fn set_redaction_patterns(&mut self, patterns: Vec<String>) {
        self.patterns = patterns;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&mut self, record: &TraceRecord) -> std::io::Result<()> {
        let mut value = serde_json::to_value(record)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        redact_value(&mut value, &self.patterns);
        if let Err(errors) = validate(&self.schema, &value) {
            let detail = errors
                .iter()
                .map(|error| format!("{} at {}: {}", error.keyword, error.pointer, error.message))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("trace record violates schema: {detail}"),
            ));
        }
        writeln!(self.file, "{value}")?;
        self.file.flush()
    }
}

fn redact_value(value: &mut Value, patterns: &[String]) {
    match value {
        Value::String(text) => {
            let (clean, _) = harness_guard::redact(text);
            let (clean, _) = harness_guard::redact_patterns(&clean, patterns);
            *text = clean;
        }
        Value::Array(values) => {
            for value in values {
                redact_value(value, patterns);
            }
        }
        Value::Object(fields) => {
            for value in fields.values_mut() {
                redact_value(value, patterns);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redaction_walks_nested_trace_values() {
        let mut value = json!({
            "text": "OPENAI_API_KEY=sk-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH",
            "nested": [{"detail": "custom-secret"}]
        });
        redact_value(&mut value, &["custom-[a-z]+".into()]);
        let text = value.to_string();
        assert!(
            !text.contains("sk-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH"),
            "{text}"
        );
        assert!(!text.contains("custom-secret"), "{text}");
    }
}
