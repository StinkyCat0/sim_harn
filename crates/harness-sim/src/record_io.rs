//! Atomic SIM I/O. A parse or schema failure names the file and the JSON
//! pointer, because a ledger you cannot locate an error in is a ledger you
//! cannot trust.

use std::path::Path;

use harness_schema::{schema_document, validate, SimRecord};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordError {
    Io(String),
    Parse {
        file: String,
        message: String,
    },
    Schema {
        file: String,
        pointer: String,
        message: String,
    },
    Serialize(String),
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecordError::Io(message) => write!(f, "io: {message}"),
            RecordError::Parse { file, message } => write!(f, "{file}: {message}"),
            RecordError::Schema {
                file,
                pointer,
                message,
            } => write!(f, "{file} at `{pointer}`: {message}"),
            RecordError::Serialize(message) => write!(f, "serialize: {message}"),
        }
    }
}

impl std::error::Error for RecordError {}

impl From<std::io::Error> for RecordError {
    fn from(error: std::io::Error) -> Self {
        RecordError::Io(error.to_string())
    }
}

pub fn load(path: &Path) -> Result<SimRecord, RecordError> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| RecordError::Io(format!("{}: {error}", path.display())))?;
    decode(path, &text)
}

pub fn decode(path: &Path, text: &str) -> Result<SimRecord, RecordError> {
    let file = path.display().to_string();
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| RecordError::Parse {
            file: file.clone(),
            message: error.to_string(),
        })?;
    let schema = schema_document::document("harness/sim-record.schema.json")
        .expect("sim-record schema is embedded");
    if let Err(errors) = validate(&schema, &value) {
        let first = &errors[0];
        return Err(RecordError::Schema {
            file,
            pointer: first.pointer.clone(),
            message: format!("{}: {}", first.keyword, first.message),
        });
    }
    serde_json::from_value(value).map_err(|error| RecordError::Parse {
        file,
        message: error.to_string(),
    })
}

/// Write via a temporary file in the same directory, fsync it, rename, then
/// fsync the directory. A reader never sees a half-written ledger.
pub fn save_atomic(path: &Path, record: &SimRecord) -> Result<(), RecordError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|error| RecordError::Serialize(error.to_string()))?;
    write_synced(path, &bytes)
}

pub fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), RecordError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("sim.json");
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub fn to_json<T: Serialize>(value: &T) -> Result<Vec<u8>, RecordError> {
    serde_json::to_vec_pretty(value).map_err(|error| RecordError::Serialize(error.to_string()))
}
