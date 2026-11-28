//! Backend detection.
//!
//! `bwrap --version` succeeding is the only evidence of a real isolation
//! backend. Everything else falls back to `Restricted`, which runs commands
//! with rlimits and a scrubbed environment and says so in `Capabilities`.

use std::process::Command;

/// Which execution backend a sandbox is using.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    Bubblewrap { version: String },
    Restricted,
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Backend::Bubblewrap { .. } => "bubblewrap",
            Backend::Restricted => "restricted",
        }
    }

    pub fn version(&self) -> Option<&str> {
        match self {
            Backend::Bubblewrap { version } => Some(version),
            Backend::Restricted => None,
        }
    }

    /// Whether this backend actually isolates filesystem, pid, user and
    /// network namespaces.
    pub fn isolates(&self) -> bool {
        matches!(self, Backend::Bubblewrap { .. })
    }
}

/// Detect the best available backend. Failure to run `bwrap --version` (or a
/// non-zero exit) is `Restricted`; we never claim isolation we cannot verify.
pub fn detect() -> Backend {
    match Command::new("bwrap").arg("--version").output() {
        Ok(out) if out.status.success() => Backend::Bubblewrap {
            version: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        },
        _ => Backend::Restricted,
    }
}
