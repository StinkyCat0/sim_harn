//! Child status parsing and capped pipe draining.

use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;

use crate::limits::PIPE_KEEP;

/// Bytes read from one pipe, with whether anything was dropped past the cap.
#[derive(Clone, Debug, Default)]
pub struct Drain {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// Split an exit status into `(code, signaled)`. A process killed by a signal
/// has no code; a normal exit is never `signaled`.
pub fn split_status(status: &ExitStatus) -> (Option<i32>, bool) {
    match (status.code(), status.signal()) {
        (Some(code), _) => (Some(code), false),
        (None, Some(_)) => (None, true),
        (None, None) => (None, false),
    }
}

/// Read a pipe to EOF, keeping at most [`PIPE_KEEP`] bytes but never stopping
/// the read, so the writer is never blocked by a full pipe.
pub fn drain_capped(mut pipe: impl Read) -> Drain {
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if kept.len() < PIPE_KEEP {
                    let take = n.min(PIPE_KEEP - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                    truncated |= take < n;
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    Drain {
        bytes: kept,
        truncated,
    }
}
