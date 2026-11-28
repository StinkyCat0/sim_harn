//! Edit manifests are written and fsynced *before* evaluation. The ordering is
//! the audit trail: a score with no prior manifest is not evidence.

use std::path::Path;

use harness_schema::{schema_document, validate, EditManifest};

use crate::record_io::{self, RecordError};

pub fn write(path: &Path, manifest: &EditManifest) -> Result<(), RecordError> {
    let value = serde_json::to_value(manifest)
        .map_err(|error| RecordError::Serialize(error.to_string()))?;
    let schema = schema_document::document("harness/edit-manifest.schema.json")
        .expect("edit-manifest schema is embedded");
    if let Err(errors) = validate(&schema, &value) {
        let first = &errors[0];
        return Err(RecordError::Schema {
            file: path.display().to_string(),
            pointer: first.pointer.clone(),
            message: format!("{}: {}", first.keyword, first.message),
        });
    }
    let bytes = record_io::to_json(manifest)?;
    record_io::write_synced(path, &bytes)
}

pub fn read(path: &Path) -> Result<EditManifest, RecordError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| RecordError::Io(format!("{}: {error}", path.display())))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| RecordError::Parse {
            file: path.display().to_string(),
            message: error.to_string(),
        })?;
    let schema = schema_document::document("harness/edit-manifest.schema.json")
        .expect("edit-manifest schema is embedded");
    if let Err(errors) = validate(&schema, &value) {
        let first = &errors[0];
        return Err(RecordError::Schema {
            file: path.display().to_string(),
            pointer: first.pointer.clone(),
            message: format!("{}: {}", first.keyword, first.message),
        });
    }
    serde_json::from_value(value).map_err(|error| RecordError::Parse {
        file: path.display().to_string(),
        message: error.to_string(),
    })
}
