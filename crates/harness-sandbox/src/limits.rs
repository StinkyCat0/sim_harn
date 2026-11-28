//! Resource limits and the amount of child output we keep.
//!
//! Limits are applied *inside* the shell that runs the command so the command
//! and every child it spawns inherit them. A limit on bubblewrap itself would
//! only bound bubblewrap.

use serde::{Deserialize, Serialize};

use crate::Config;

/// Bytes of stdout/stderr kept per stream; the rest is drained and dropped so a
/// chatty child cannot block on a full pipe.
pub const PIPE_KEEP: usize = 64 * 1024;

/// Serializable view of the limits applied to one exec.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub cpu_seconds: u64,
    pub memory_mb: u64,
    pub max_file_mb: u64,
    pub tmp_mb: u64,
    pub max_workspace_mb: u64,
    pub timeout_s: u64,
}

impl Limits {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            cpu_seconds: cfg.cpu_seconds,
            memory_mb: cfg.memory_mb,
            max_file_mb: cfg.max_file_mb,
            tmp_mb: cfg.tmp_mb,
            max_workspace_mb: cfg.max_workspace_mb,
            timeout_s: cfg.timeout.as_secs(),
        }
    }
}

/// The shell prelude that sets rlimits and then replaces the shell with the
/// caller's command. The command itself is passed as `$1` so it is never
/// interpolated into the script text.
pub fn shell_prelude(cfg: &Config) -> String {
    format!(
        "ulimit -t {}; ulimit -v {}; ulimit -f {}; ulimit -c 0; exec /bin/sh -c \"$1\"",
        cfg.cpu_seconds,
        cfg.memory_mb * 1024,
        cfg.max_file_mb * 1024
    )
}
