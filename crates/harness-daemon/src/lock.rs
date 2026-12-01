//! Cross-process advisory locks for session and daemon state.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

pub struct FileLock {
    _file: File,
}

impl FileLock {
    /// Non-blocking exclusive lock. A second process gets `WouldBlock` instead
    /// of racing the same session/daemon state.
    pub fn acquire(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            // The lock file's contents are irrelevant; never truncate it.
            .truncate(false)
            .open(path)?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("{} is locked by another process", path.display()),
            ));
        }
        Ok(Self { _file: file })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub fn lock_dir(root: &Path) -> PathBuf {
    root.join(".sim_harn").join("locks")
}

pub fn session_lock(root: &Path, session: &str) -> io::Result<FileLock> {
    FileLock::acquire(&lock_dir(root).join(format!("session-{session}.lock")))
}

pub fn daemon_lock(root: &Path) -> io::Result<FileLock> {
    FileLock::acquire(&lock_dir(root).join("daemon.lock"))
}
