//! Load a case and refuse one that does not match the schema. The task text is
//! data; the checks are never shown to the model.

use std::path::Path;

use harness_schema::{schema_document, validate, EvalCase};

pub fn load(path: &Path) -> std::io::Result<EvalCase> {
    let text = std::fs::read_to_string(path)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let schema = schema_document::document("harness/eval-case.schema.json")
        .expect("eval-case schema is embedded");
    if let Err(errors) = validate(&schema, &value) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{}: {:?}",
                path.display(),
                errors
                    .iter()
                    .map(|error| format!("{} at {}", error.keyword, error.pointer))
                    .collect::<Vec<_>>()
            ),
        ));
    }
    serde_json::from_value(value)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

pub fn case_path(project_root: &Path, id: &str) -> std::path::PathBuf {
    project_root
        .join("evals")
        .join("cases")
        .join(format!("{id}.json"))
}
