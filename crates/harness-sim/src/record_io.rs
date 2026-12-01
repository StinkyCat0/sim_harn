//! Atomic SIM I/O. A parse or schema failure names the file and the JSON
//! pointer, because a ledger you cannot locate an error in is a ledger you
//! cannot trust.

use std::os::unix::io::AsRawFd;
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

/// An exclusive advisory lock over one SIM ledger path. A round takes it
/// before reading the ledger and holds it until the final write, so two rounds
/// on the same ledger cannot interleave a read-modify-write.
#[derive(Debug)]
pub struct LedgerLock {
    _file: std::fs::File,
}

impl LedgerLock {
    pub fn acquire(sim_path: &Path) -> Result<Self, RecordError> {
        let path = sim_path.with_extension("lock");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| RecordError::Io(format!("{}: {error}", path.display())))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock
                || matches!(error.raw_os_error(), Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN)
            {
                return Err(RecordError::Io(
                    "ledger is busy (another round holds it)".into(),
                ));
            }
            return Err(RecordError::Io(format!("{}: {error}", path.display())));
        }
        Ok(Self { _file: file })
    }
}

impl Drop for LedgerLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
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
    validate_value(&file, &value)?;
    serde_json::from_value(value).map_err(|error| RecordError::Parse {
        file,
        message: error.to_string(),
    })
}

/// Validate a serialized record against the embedded schema. Shared by
/// `decode` and `save_atomic` so a record that cannot be loaded can never be
/// written.
fn validate_value(file: &str, value: &serde_json::Value) -> Result<(), RecordError> {
    let schema = schema_document::document("harness/sim-record.schema.json")
        .expect("sim-record schema is embedded");
    if let Err(errors) = validate(&schema, value) {
        let first = &errors[0];
        return Err(RecordError::Schema {
            file: file.to_string(),
            pointer: first.pointer.clone(),
            message: format!("{}: {}", first.keyword, first.message),
        });
    }
    Ok(())
}

/// Write via a temporary file in the same directory, fsync it, rename, then
/// fsync the directory. A reader never sees a half-written ledger.
pub fn save_atomic(path: &Path, record: &SimRecord) -> Result<(), RecordError> {
    let value =
        serde_json::to_value(record).map_err(|error| RecordError::Serialize(error.to_string()))?;
    validate_value(&path.display().to_string(), &value)?;
    let bytes = serde_json::to_vec_pretty(&value)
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use harness_schema::{
        Attempt, AttemptId, HarnessDigest, PolicyRef, Problem, ProblemId, Provenance, RunId,
        SimRecord,
    };

    use super::{load, save_atomic};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir()
                .join(format!("sim-record-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn attempt(index: u32) -> Attempt {
        Attempt {
            attempt_id: AttemptId::parse(&format!("P1:a{index}")).unwrap(),
            round: 0,
            sample: 0,
            accepted: false,
            backfilled: false,
            what: "tighten the completion gate".into(),
            files: Vec::new(),
            predicted: Vec::new(),
            fixed: Vec::new(),
            missed: Vec::new(),
            passed: 0,
            total: 0,
            domain: "coding_source".into(),
            provenance: Provenance {
                run_id: RunId::parse("run-1700000000000-a1b2c3").unwrap(),
                domain: "coding_source".into(),
                benchmark: "local_coding_v1".into(),
                policy: PolicyRef {
                    provider: "scripted".into(),
                    model: "scripted".into(),
                },
                harness_digest: HarnessDigest::parse(&format!("sha256:{}", "a".repeat(64)))
                    .unwrap(),
                round: 0,
            },
        }
    }

    fn record_with_attempts(count: u32) -> SimRecord {
        let mut record = SimRecord::empty();
        record.next_id = 2;
        record.problems.push(Problem {
            id: ProblemId::parse("P1").unwrap(),
            name: "premature completion".into(),
            opened_round: 0,
            attempts: (0..count).map(attempt).collect(),
        });
        record
    }

    #[test]
    fn valid_record_saves_and_reloads() {
        let dir = TempDir::new("valid");
        let path = dir.path().join("sim/sim.json");
        let record = record_with_attempts(2);

        save_atomic(&path, &record).unwrap();

        assert_eq!(load(&path).unwrap(), record);
    }

    #[test]
    fn record_over_attempt_cap_is_rejected_without_touching_disk() {
        let dir = TempDir::new("over-cap");
        let path = dir.path().join("sim.json");
        let valid = record_with_attempts(1);
        save_atomic(&path, &valid).unwrap();
        let before = std::fs::read(&path).unwrap();

        let error = save_atomic(&path, &record_with_attempts(257)).unwrap_err();
        let message = error.to_string();

        assert!(
            message.contains("maxItems")
                || message.contains("maximum 256")
                || message.contains("/problems/0"),
            "unexpected error message: {message}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(load(&path).unwrap(), valid);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
