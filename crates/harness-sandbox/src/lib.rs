//! Execution sandbox.
//!
//! With bubblewrap: new user, pid, net, ipc, uts and mount namespaces; `/usr`
//! and `/etc` read-only; a private `/tmp`; the workspace bound read-write at
//! its own path; no network unless explicitly allowed. Without bubblewrap the
//! restricted backend runs the command with rlimits and a scrubbed environment
//! and says so in `Capabilities` — it does not pretend to isolate.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub mod backend_detection;
pub mod bubblewrap_command;
pub mod exit_status;
pub mod limits;
pub mod server_launch;
pub mod workspace_snapshot;

pub use backend_detection::{detect, Backend};
pub use limits::Limits;
pub use workspace_snapshot::{CleanupReport, RestoreReport, SnapshotMeta};

#[derive(Clone, Debug)]
pub struct Config {
    pub workspace: PathBuf,
    pub network: bool,
    pub timeout: Duration,
    /// Per-process CPU seconds, enforced with `ulimit -t`.
    pub cpu_seconds: u64,
    /// Address-space cap per process, `ulimit -v` (MiB).
    pub memory_mb: u64,
    /// Largest single file, `ulimit -f` (MiB).
    pub max_file_mb: u64,
    /// Private `/tmp` size (MiB).
    pub tmp_mb: u64,
    /// Workspace footprint that counts as over quota (source, not build cache).
    pub max_workspace_mb: u64,
    pub max_snapshot_mb: u64,
    /// Extra read-only host paths, bound at the same path.
    pub ro_binds: Vec<PathBuf>,
    /// Mount the host toolchain: `~/.cargo` writable (registry locks, build
    /// caches) and `~/.rustup` read-only. Without it, verifiers cannot run
    /// `cargo` inside the sandbox.
    pub toolchain: bool,
}

impl Config {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            network: false,
            timeout: Duration::from_secs(60),
            cpu_seconds: 30,
            memory_mb: 1024,
            max_file_mb: 64,
            tmp_mb: 64,
            max_workspace_mb: 256,
            max_snapshot_mb: 128,
            ro_binds: vec![PathBuf::from("/etc")],
            toolchain: true,
        }
    }
}

/// What the sandbox can actually do. Built from the detected backend, never
/// from hopes: `Restricted` reports `filesystem_isolated: false`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub backend: String,
    pub version: Option<String>,
    pub filesystem_isolated: bool,
    pub network_isolated: bool,
    pub pid_isolated: bool,
    pub user_isolated: bool,
    pub network_allowed: bool,
    pub workspace: String,
    pub limits: Limits,
}

/// Result of one command run inside the sandbox.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Exec {
    pub command: String,
    pub backend: String,
    pub exit: Option<i32>,
    pub signaled: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub truncated: bool,
    pub workspace_bytes: u64,
    pub over_quota: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct Sandbox {
    root: PathBuf,
    cfg: Config,
    backend: Backend,
}

impl Sandbox {
    /// Detect the backend and canonicalize the workspace.
    pub fn new(cfg: Config) -> std::io::Result<Self> {
        let root = cfg.workspace.canonicalize()?;
        Ok(Self {
            root,
            cfg,
            backend: detect(),
        })
    }

    /// Force a backend. Used by tests and by hosts that want the honest
    /// restricted path even when bubblewrap exists.
    pub fn with_backend(cfg: Config, backend: Backend) -> std::io::Result<Self> {
        let root = cfg.workspace.canonicalize()?;
        Ok(Self { root, cfg, backend })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub fn capabilities(&self) -> Capabilities {
        let isolated = self.backend.isolates();
        Capabilities {
            backend: self.backend.name().into(),
            version: self.backend.version().map(str::to_string),
            filesystem_isolated: isolated,
            network_isolated: isolated && !self.cfg.network,
            pid_isolated: isolated,
            user_isolated: isolated,
            network_allowed: self.cfg.network,
            workspace: self.root.display().to_string(),
            limits: Limits::from_config(&self.cfg),
        }
    }

    pub fn run(&self, command: &str) -> Exec {
        self.run_in(command, None, None)
    }

    pub fn run_in(&self, command: &str, cwd: Option<&Path>, timeout: Option<Duration>) -> Exec {
        let timeout = timeout
            .unwrap_or(self.cfg.timeout)
            .clamp(Duration::from_secs(1), Duration::from_secs(300));
        let cwd = match cwd {
            Some(path) => match path.canonicalize() {
                Ok(path) if path.starts_with(&self.root) => path,
                Ok(_) => return self.setup_error(command, "cwd escapes the workspace"),
                Err(e) => return self.setup_error(command, &format!("cwd: {e}")),
            },
            None => self.root.clone(),
        };

        let mut cmd =
            bubblewrap_command::build(&self.backend, &self.cfg, &self.root, &cwd, command);
        tune(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => return self.setup_error(command, &format!("spawn: {e}")),
        };
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let out_thread = std::thread::spawn(move || exit_status::drain_capped(stdout));
        let err_thread = std::thread::spawn(move || exit_status::drain_capped(stderr));

        let deadline = started + timeout;
        let mut timed_out = false;
        let mut status = None;
        loop {
            match child.try_wait() {
                Ok(Some(exited)) => {
                    status = Some(exited);
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    kill_group(&mut child);
                    return self.setup_error(command, &format!("wait: {e}"));
                }
            }
            if Instant::now() >= deadline {
                timed_out = true;
                kill_group(&mut child);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let out = out_thread.join().unwrap_or_default();
        let err = err_thread.join().unwrap_or_default();
        let (exit, mut signaled) = status
            .map(|s| exit_status::split_status(&s))
            .unwrap_or((None, false));
        if timed_out {
            signaled = true;
        }

        let workspace_bytes = self.usage_bytes();
        let over_quota = workspace_bytes > self.cfg.max_workspace_mb * 1024 * 1024;

        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit,
            signaled,
            stdout: String::from_utf8_lossy(&out.bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err.bytes).into_owned(),
            duration_ms: started.elapsed().as_millis() as u64,
            timed_out,
            truncated: out.truncated || err.truncated,
            workspace_bytes,
            over_quota,
            error: None,
        }
    }

    /// Bytes the agent can edit: everything except VCS, build caches, and the
    /// harness's own state.
    pub fn usage_bytes(&self) -> u64 {
        let mut total = 0u64;
        let mut budget = 200_000usize;
        walk_usage(&self.root, &mut total, &mut budget);
        total
    }

    fn setup_error(&self, command: &str, message: &str) -> Exec {
        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit: None,
            signaled: false,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            timed_out: false,
            truncated: false,
            workspace_bytes: 0,
            over_quota: false,
            error: Some(message.to_string()),
        }
    }
}

/// Own session per run, so a timeout can kill the whole process group.
fn tune(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
}

/// Kill the child's whole process group, then reap the leader. `tune` made the
/// child a session/group leader, so the negative pid names its group.
fn kill_group(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn skip_dir(name: &str) -> bool {
    matches!(name, ".git" | "target" | "node_modules" | ".sim_harn")
}

fn walk_usage(dir: &Path, total: &mut u64, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if !skip_dir(&entry.file_name().to_string_lossy()) {
                walk_usage(&path, total, budget);
            }
        } else if meta.is_file() {
            *total += meta.len();
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SandboxError {
    Io { message: String },
    Denied { reason: String },
    NotFound { what: String },
    TooLarge { message: String },
}

impl SandboxError {
    pub fn message(&self) -> String {
        match self {
            SandboxError::Io { message } => message.clone(),
            SandboxError::Denied { reason } => format!("denied: {reason}"),
            SandboxError::NotFound { what } => format!("not found: {what}"),
            SandboxError::TooLarge { message } => message.clone(),
        }
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for SandboxError {}

// ---------------------------------------------------------------------------
// Test support
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_names_are_honest() {
        let restricted = Backend::Restricted;
        assert_eq!(restricted.name(), "restricted");
        assert_eq!(restricted.version(), None);
        assert!(!restricted.isolates());

        let bwrap = Backend::Bubblewrap {
            version: "bubblewrap 0.13.1".into(),
        };
        assert_eq!(bwrap.name(), "bubblewrap");
        assert_eq!(bwrap.version(), Some("bubblewrap 0.13.1"));
        assert!(bwrap.isolates());

        // Detection may legitimately find either backend; it must agree with
        // the evidence `bwrap --version` provides.
        let detected = detect();
        let bwrap_works = std::process::Command::new("bwrap")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert_eq!(detected.isolates(), bwrap_works);
    }

    #[test]
    fn restricted_capabilities_never_claim_isolation() {
        let tmp = TempWorkspace::new("capabilities");
        let sandbox = Sandbox::with_backend(Config::new(tmp.path()), Backend::Restricted).unwrap();
        let caps = sandbox.capabilities();
        assert_eq!(caps.backend, "restricted");
        assert_eq!(caps.version, None);
        assert!(!caps.filesystem_isolated);
        assert!(!caps.network_isolated);
        assert!(!caps.pid_isolated);
        assert!(!caps.user_isolated);
        assert!(!caps.network_allowed);
        assert_eq!(caps.workspace, sandbox.root().display().to_string());
        assert_eq!(caps.limits.timeout_s, 60);
    }

    #[test]
    fn restricted_exec_captures_exit_and_streams() {
        let tmp = TempWorkspace::new("restricted-exec");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();

        let exec = sandbox.run("printf hello; printf oops >&2; exit 7");
        assert_eq!(exec.backend, "restricted");
        assert_eq!(exec.exit, Some(7));
        assert!(!exec.signaled);
        assert_eq!(exec.stdout, "hello");
        assert_eq!(exec.stderr, "oops");
        assert!(!exec.timed_out);
        assert!(!exec.truncated);
        assert!(exec.error.is_none());
    }

    #[test]
    fn timeout_kills_the_process_group() {
        let tmp = TempWorkspace::new("timeout");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();

        let exec = sandbox.run_in("sleep 5", None, Some(Duration::from_secs(1)));
        assert!(exec.timed_out, "1s timeout must fire for `sleep 5`");
        assert!(exec.signaled, "killed process reports a signal");
        assert_eq!(exec.exit, None);
        assert!(
            exec.duration_ms < 4_000,
            "timeout must not wait for sleep: {}ms",
            exec.duration_ms
        );
        assert!(exec.error.is_none());
    }

    #[test]
    fn cwd_outside_workspace_is_refused() {
        let tmp = TempWorkspace::new("cwd-escape");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();
        let exec = sandbox.run_in("true", Some(Path::new("/tmp")), None);
        assert_eq!(exec.exit, None);
        assert!(exec.error.is_some());
    }

    #[test]
    fn usage_skips_build_caches_and_state() {
        let tmp = TempWorkspace::new("usage");
        std::fs::write(tmp.path().join("src.txt"), b"12345").unwrap();
        for dir in ["target", ".git", "node_modules", ".sim_harn"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join("big.bin"), vec![0u8; 4096]).unwrap();
        }
        let sandbox = Sandbox::with_backend(Config::new(tmp.path()), Backend::Restricted).unwrap();
        assert_eq!(sandbox.usage_bytes(), 5);
    }
}

/// Temporary workspace under the system temp dir, removed on drop.
#[cfg(test)]
pub(crate) struct TempWorkspace(PathBuf);

#[cfg(test)]
impl TempWorkspace {
    pub(crate) fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "harness-sandbox-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp workspace");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub mod backend_detection;
pub mod bubblewrap_command;
pub mod exit_status;
pub mod limits;
pub mod server_launch;
pub mod workspace_snapshot;

pub use backend_detection::{detect, Backend};
pub use limits::Limits;
pub use workspace_snapshot::{CleanupReport, RestoreReport, SnapshotMeta};

#[derive(Clone, Debug)]
pub struct Config {
    pub workspace: PathBuf,
    pub network: bool,
    pub timeout: Duration,
    /// Per-process CPU seconds, enforced with `ulimit -t`.
    pub cpu_seconds: u64,
    /// Address-space cap per process, `ulimit -v` (MiB).
    pub memory_mb: u64,
    /// Largest single file, `ulimit -f` (MiB).
    pub max_file_mb: u64,
    /// Private `/tmp` size (MiB).
    pub tmp_mb: u64,
    /// Workspace footprint that counts as over quota (source, not build cache).
    pub max_workspace_mb: u64,
    pub max_snapshot_mb: u64,
    /// Extra read-only host paths, bound at the same path.
    pub ro_binds: Vec<PathBuf>,
    /// Mount the host toolchain: `~/.cargo` writable (registry locks, build
    /// caches) and `~/.rustup` read-only. Without it, verifiers cannot run
    /// `cargo` inside the sandbox.
    pub toolchain: bool,
}

impl Config {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            network: false,
            timeout: Duration::from_secs(60),
            cpu_seconds: 30,
            memory_mb: 1024,
            max_file_mb: 64,
            tmp_mb: 64,
            max_workspace_mb: 256,
            max_snapshot_mb: 128,
            ro_binds: vec![PathBuf::from("/etc")],
            toolchain: true,
        }
    }
}

/// What the sandbox can actually do. Built from the detected backend, never
/// from hopes: `Restricted` reports `filesystem_isolated: false`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub backend: String,
    pub version: Option<String>,
    pub filesystem_isolated: bool,
    pub network_isolated: bool,
    pub pid_isolated: bool,
    pub user_isolated: bool,
    pub network_allowed: bool,
    pub workspace: String,
    pub limits: Limits,
}

/// Result of one command run inside the sandbox.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Exec {
    pub command: String,
    pub backend: String,
    pub exit: Option<i32>,
    pub signaled: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub truncated: bool,
    pub workspace_bytes: u64,
    pub over_quota: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct Sandbox {
    root: PathBuf,
    cfg: Config,
    backend: Backend,
}

impl Sandbox {
    /// Detect the backend and canonicalize the workspace.
    pub fn new(cfg: Config) -> std::io::Result<Self> {
        let root = cfg.workspace.canonicalize()?;
        Ok(Self {
            root,
            cfg,
            backend: detect(),
        })
    }

    /// Force a backend. Used by tests and by hosts that want the honest
    /// restricted path even when bubblewrap exists.
    pub fn with_backend(cfg: Config, backend: Backend) -> std::io::Result<Self> {
        let root = cfg.workspace.canonicalize()?;
        Ok(Self { root, cfg, backend })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub fn capabilities(&self) -> Capabilities {
        let isolated = self.backend.isolates();
        Capabilities {
            backend: self.backend.name().into(),
            version: self.backend.version().map(str::to_string),
            filesystem_isolated: isolated,
            network_isolated: isolated && !self.cfg.network,
            pid_isolated: isolated,
            user_isolated: isolated,
            network_allowed: self.cfg.network,
            workspace: self.root.display().to_string(),
            limits: Limits::from_config(&self.cfg),
        }
    }

    pub fn run(&self, command: &str) -> Exec {
        self.run_in(command, None, None)
    }

    pub fn run_in(&self, command: &str, cwd: Option<&Path>, timeout: Option<Duration>) -> Exec {
        let timeout = timeout
            .unwrap_or(self.cfg.timeout)
            .clamp(Duration::from_secs(1), Duration::from_secs(300));
        let cwd = match cwd {
            Some(path) => match path.canonicalize() {
                Ok(path) if path.starts_with(&self.root) => path,
                Ok(_) => return self.setup_error(command, "cwd escapes the workspace"),
                Err(e) => return self.setup_error(command, &format!("cwd: {e}")),
            },
            None => self.root.clone(),
        };

        let mut cmd =
            bubblewrap_command::build(&self.backend, &self.cfg, &self.root, &cwd, command);
        tune(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => return self.setup_error(command, &format!("spawn: {e}")),
        };
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let out_thread = std::thread::spawn(move || exit_status::drain_capped(stdout));
        let err_thread = std::thread::spawn(move || exit_status::drain_capped(stderr));

        let deadline = started + timeout;
        let mut timed_out = false;
        let mut status = None;
        loop {
            match child.try_wait() {
                Ok(Some(exited)) => {
                    status = Some(exited);
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    kill_group(&mut child);
                    return self.setup_error(command, &format!("wait: {e}"));
                }
            }
            if Instant::now() >= deadline {
                timed_out = true;
                kill_group(&mut child);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let out = out_thread.join().unwrap_or_default();
        let err = err_thread.join().unwrap_or_default();
        let (exit, mut signaled) = status
            .map(|s| exit_status::split_status(&s))
            .unwrap_or((None, false));
        if timed_out {
            signaled = true;
        }

        let workspace_bytes = self.usage_bytes();
        let over_quota = workspace_bytes > self.cfg.max_workspace_mb * 1024 * 1024;

        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit,
            signaled,
            stdout: String::from_utf8_lossy(&out.bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err.bytes).into_owned(),
            duration_ms: started.elapsed().as_millis() as u64,
            timed_out,
            truncated: out.truncated || err.truncated,
            workspace_bytes,
            over_quota,
            error: None,
        }
    }

    /// Bytes the agent can edit: everything except VCS, build caches, and the
    /// harness's own state.
    pub fn usage_bytes(&self) -> u64 {
        let mut total = 0u64;
        let mut budget = 200_000usize;
        walk_usage(&self.root, &mut total, &mut budget);
        total
    }

    fn setup_error(&self, command: &str, message: &str) -> Exec {
        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit: None,
            signaled: false,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            timed_out: false,
            truncated: false,
            workspace_bytes: 0,
            over_quota: false,
            error: Some(message.to_string()),
        }
    }
}

/// Own session per run, so a timeout can kill the whole process group.
fn tune(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            // If the daemon dies without unwinding, the kernel kills the
            // sandbox leader instead of leaving a tool process orphaned.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

/// Kill the child's whole process group, then reap the leader. `tune` made the
/// child a session/group leader, so the negative pid names its group.
fn kill_group(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn skip_dir(name: &str) -> bool {
    matches!(name, ".git" | "target" | "node_modules" | ".sim_harn")
}

fn walk_usage(dir: &Path, total: &mut u64, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if !skip_dir(&entry.file_name().to_string_lossy()) {
                walk_usage(&path, total, budget);
            }
        } else if meta.is_file() {
            *total += meta.len();
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SandboxError {
    Io { message: String },
    Denied { reason: String },
    NotFound { what: String },
    TooLarge { message: String },
}

impl SandboxError {
    pub fn message(&self) -> String {
        match self {
            SandboxError::Io { message } => message.clone(),
            SandboxError::Denied { reason } => format!("denied: {reason}"),
            SandboxError::NotFound { what } => format!("not found: {what}"),
            SandboxError::TooLarge { message } => message.clone(),
        }
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for SandboxError {}

// ---------------------------------------------------------------------------
// Test support
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_names_are_honest() {
        let restricted = Backend::Restricted;
        assert_eq!(restricted.name(), "restricted");
        assert_eq!(restricted.version(), None);
        assert!(!restricted.isolates());

        let bwrap = Backend::Bubblewrap {
            version: "bubblewrap 0.13.1".into(),
        };
        assert_eq!(bwrap.name(), "bubblewrap");
        assert_eq!(bwrap.version(), Some("bubblewrap 0.13.1"));
        assert!(bwrap.isolates());

        // Detection may legitimately find either backend; it must agree with
        // the evidence `bwrap --version` provides.
        let detected = detect();
        let bwrap_works = std::process::Command::new("bwrap")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert_eq!(detected.isolates(), bwrap_works);
    }

    #[test]
    fn restricted_capabilities_never_claim_isolation() {
        let tmp = TempWorkspace::new("capabilities");
        let sandbox = Sandbox::with_backend(Config::new(tmp.path()), Backend::Restricted).unwrap();
        let caps = sandbox.capabilities();
        assert_eq!(caps.backend, "restricted");
        assert_eq!(caps.version, None);
        assert!(!caps.filesystem_isolated);
        assert!(!caps.network_isolated);
        assert!(!caps.pid_isolated);
        assert!(!caps.user_isolated);
        assert!(!caps.network_allowed);
        assert_eq!(caps.workspace, sandbox.root().display().to_string());
        assert_eq!(caps.limits.timeout_s, 60);
    }

    #[test]
    fn restricted_exec_captures_exit_and_streams() {
        let tmp = TempWorkspace::new("restricted-exec");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();

        let exec = sandbox.run("printf hello; printf oops >&2; exit 7");
        assert_eq!(exec.backend, "restricted");
        assert_eq!(exec.exit, Some(7));
        assert!(!exec.signaled);
        assert_eq!(exec.stdout, "hello");
        assert_eq!(exec.stderr, "oops");
        assert!(!exec.timed_out);
        assert!(!exec.truncated);
        assert!(exec.error.is_none());
    }

    #[test]
    fn timeout_kills_the_process_group() {
        let tmp = TempWorkspace::new("timeout");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();

        let exec = sandbox.run_in("sleep 5", None, Some(Duration::from_secs(1)));
        assert!(exec.timed_out, "1s timeout must fire for `sleep 5`");
        assert!(exec.signaled, "killed process reports a signal");
        assert_eq!(exec.exit, None);
        assert!(
            exec.duration_ms < 4_000,
            "timeout must not wait for sleep: {}ms",
            exec.duration_ms
        );
        assert!(exec.error.is_none());
    }

    #[test]
    fn cwd_outside_workspace_is_refused() {
        let tmp = TempWorkspace::new("cwd-escape");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();
        let exec = sandbox.run_in("true", Some(Path::new("/tmp")), None);
        assert_eq!(exec.exit, None);
        assert!(exec.error.is_some());
    }

    #[test]
    fn usage_skips_build_caches_and_state() {
        let tmp = TempWorkspace::new("usage");
        std::fs::write(tmp.path().join("src.txt"), b"12345").unwrap();
        for dir in ["target", ".git", "node_modules", ".sim_harn"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join("big.bin"), vec![0u8; 4096]).unwrap();
        }
        let sandbox = Sandbox::with_backend(Config::new(tmp.path()), Backend::Restricted).unwrap();
        assert_eq!(sandbox.usage_bytes(), 5);
    }
}

/// Temporary workspace under the system temp dir, removed on drop.
#[cfg(test)]
pub(crate) struct TempWorkspace(PathBuf);

#[cfg(test)]
impl TempWorkspace {
    pub(crate) fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "harness-sandbox-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp workspace");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub mod backend_detection;
pub mod bubblewrap_command;
pub mod exit_status;
pub mod limits;
pub mod server_launch;
pub mod workspace_snapshot;

pub use backend_detection::{detect, Backend};
pub use limits::Limits;
pub use workspace_snapshot::{CleanupReport, RestoreReport, SnapshotMeta};

#[derive(Clone, Debug)]
pub struct Config {
    pub workspace: PathBuf,
    pub network: bool,
    pub timeout: Duration,
    /// Per-process CPU seconds, enforced with `ulimit -t`.
    pub cpu_seconds: u64,
    /// Address-space cap per process, `ulimit -v` (MiB).
    pub memory_mb: u64,
    /// Largest single file, `ulimit -f` (MiB).
    pub max_file_mb: u64,
    /// Private `/tmp` size (MiB).
    pub tmp_mb: u64,
    /// Workspace footprint that counts as over quota (source, not build cache).
    pub max_workspace_mb: u64,
    pub max_snapshot_mb: u64,
    /// Extra read-only host paths, bound at the same path.
    pub ro_binds: Vec<PathBuf>,
    /// Mount the host toolchain: `~/.cargo` writable (registry locks, build
    /// caches) and `~/.rustup` read-only. Without it, verifiers cannot run
    /// `cargo` inside the sandbox.
    pub toolchain: bool,
}

impl Config {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            network: false,
            timeout: Duration::from_secs(60),
            cpu_seconds: 30,
            memory_mb: 1024,
            max_file_mb: 64,
            tmp_mb: 64,
            max_workspace_mb: 256,
            max_snapshot_mb: 128,
            ro_binds: vec![PathBuf::from("/etc")],
            toolchain: true,
        }
    }
}

/// What the sandbox can actually do. Built from the detected backend, never
/// from hopes: `Restricted` reports `filesystem_isolated: false`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub backend: String,
    pub version: Option<String>,
    pub filesystem_isolated: bool,
    pub network_isolated: bool,
    pub pid_isolated: bool,
    pub user_isolated: bool,
    pub network_allowed: bool,
    pub workspace: String,
    pub limits: Limits,
}

/// Result of one command run inside the sandbox.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Exec {
    pub command: String,
    pub backend: String,
    pub exit: Option<i32>,
    pub signaled: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub truncated: bool,
    pub workspace_bytes: u64,
    pub over_quota: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub struct Sandbox {
    root: PathBuf,
    cfg: Config,
    backend: Backend,
}

impl Sandbox {
    /// Detect the backend and canonicalize the workspace.
    pub fn new(cfg: Config) -> std::io::Result<Self> {
        let root = cfg.workspace.canonicalize()?;
        Ok(Self {
            root,
            cfg,
            backend: detect(),
        })
    }

    /// Force a backend. Used by tests and by hosts that want the honest
    /// restricted path even when bubblewrap exists.
    pub fn with_backend(cfg: Config, backend: Backend) -> std::io::Result<Self> {
        let root = cfg.workspace.canonicalize()?;
        Ok(Self { root, cfg, backend })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub fn capabilities(&self) -> Capabilities {
        let isolated = self.backend.isolates();
        Capabilities {
            backend: self.backend.name().into(),
            version: self.backend.version().map(str::to_string),
            filesystem_isolated: isolated,
            network_isolated: isolated && !self.cfg.network,
            pid_isolated: isolated,
            user_isolated: isolated,
            network_allowed: self.cfg.network,
            workspace: self.root.display().to_string(),
            limits: Limits::from_config(&self.cfg),
        }
    }

    pub fn run(&self, command: &str) -> Exec {
        self.run_in(command, None, None)
    }

    pub fn run_in(&self, command: &str, cwd: Option<&Path>, timeout: Option<Duration>) -> Exec {
        let timeout = timeout
            .unwrap_or(self.cfg.timeout)
            .clamp(Duration::from_secs(1), Duration::from_secs(300));
        let cwd = match cwd {
            Some(path) => match path.canonicalize() {
                Ok(path) if path.starts_with(&self.root) => path,
                Ok(_) => return self.setup_error(command, "cwd escapes the workspace"),
                Err(e) => return self.setup_error(command, &format!("cwd: {e}")),
            },
            None => self.root.clone(),
        };

        let mut cmd =
            bubblewrap_command::build(&self.backend, &self.cfg, &self.root, &cwd, command);
        tune(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => return self.setup_error(command, &format!("spawn: {e}")),
        };
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let out_thread = std::thread::spawn(move || exit_status::drain_capped(stdout));
        let err_thread = std::thread::spawn(move || exit_status::drain_capped(stderr));

        let deadline = started + timeout;
        let mut timed_out = false;
        let mut status = None;
        loop {
            match child.try_wait() {
                Ok(Some(exited)) => {
                    status = Some(exited);
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    kill_group(&mut child);
                    return self.setup_error(command, &format!("wait: {e}"));
                }
            }
            if Instant::now() >= deadline {
                timed_out = true;
                kill_group(&mut child);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let out = out_thread.join().unwrap_or_default();
        let err = err_thread.join().unwrap_or_default();
        let (exit, mut signaled) = status
            .map(|s| exit_status::split_status(&s))
            .unwrap_or((None, false));
        if timed_out {
            signaled = true;
        }

        let workspace_bytes = self.usage_bytes();
        let over_quota = workspace_bytes > self.cfg.max_workspace_mb * 1024 * 1024;

        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit,
            signaled,
            stdout: String::from_utf8_lossy(&out.bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err.bytes).into_owned(),
            duration_ms: started.elapsed().as_millis() as u64,
            timed_out,
            truncated: out.truncated || err.truncated,
            workspace_bytes,
            over_quota,
            error: None,
        }
    }

    /// Bytes the agent can edit: everything except VCS, build caches, and the
    /// harness's own state.
    pub fn usage_bytes(&self) -> u64 {
        let mut total = 0u64;
        let mut budget = 200_000usize;
        walk_usage(&self.root, &mut total, &mut budget);
        total
    }

    fn setup_error(&self, command: &str, message: &str) -> Exec {
        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit: None,
            signaled: false,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            timed_out: false,
            truncated: false,
            workspace_bytes: 0,
            over_quota: false,
            error: Some(message.to_string()),
        }
    }
}

/// Own session per run, so a timeout can kill the whole process group.
fn tune(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            // If the daemon dies without unwinding, the kernel kills the
            // sandbox leader instead of leaving a tool process orphaned.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

/// Kill the child's whole process group, then reap the leader. `tune` made the
/// child a session/group leader, so the negative pid names its group.
fn kill_group(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn skip_dir(name: &str) -> bool {
    matches!(name, ".git" | "target" | "node_modules" | ".sim_harn")
}

fn walk_usage(dir: &Path, total: &mut u64, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if !skip_dir(&entry.file_name().to_string_lossy()) {
                walk_usage(&path, total, budget);
            }
        } else if meta.is_file() {
            *total += meta.len();
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SandboxError {
    Io { message: String },
    Denied { reason: String },
    NotFound { what: String },
    TooLarge { message: String },
}

impl SandboxError {
    pub fn message(&self) -> String {
        match self {
            SandboxError::Io { message } => message.clone(),
            SandboxError::Denied { reason } => format!("denied: {reason}"),
            SandboxError::NotFound { what } => format!("not found: {what}"),
            SandboxError::TooLarge { message } => message.clone(),
        }
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for SandboxError {}

// ---------------------------------------------------------------------------
// Test support
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_names_are_honest() {
        let restricted = Backend::Restricted;
        assert_eq!(restricted.name(), "restricted");
        assert_eq!(restricted.version(), None);
        assert!(!restricted.isolates());

        let bwrap = Backend::Bubblewrap {
            version: "bubblewrap 0.13.1".into(),
        };
        assert_eq!(bwrap.name(), "bubblewrap");
        assert_eq!(bwrap.version(), Some("bubblewrap 0.13.1"));
        assert!(bwrap.isolates());

        // Detection may legitimately find either backend; it must agree with
        // the evidence `bwrap --version` provides.
        let detected = detect();
        let bwrap_works = std::process::Command::new("bwrap")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert_eq!(detected.isolates(), bwrap_works);
    }

    #[test]
    fn restricted_capabilities_never_claim_isolation() {
        let tmp = TempWorkspace::new("capabilities");
        let sandbox = Sandbox::with_backend(Config::new(tmp.path()), Backend::Restricted).unwrap();
        let caps = sandbox.capabilities();
        assert_eq!(caps.backend, "restricted");
        assert_eq!(caps.version, None);
        assert!(!caps.filesystem_isolated);
        assert!(!caps.network_isolated);
        assert!(!caps.pid_isolated);
        assert!(!caps.user_isolated);
        assert!(!caps.network_allowed);
        assert_eq!(caps.workspace, sandbox.root().display().to_string());
        assert_eq!(caps.limits.timeout_s, 60);
    }

    #[test]
    fn restricted_exec_captures_exit_and_streams() {
        let tmp = TempWorkspace::new("restricted-exec");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();

        let exec = sandbox.run("printf hello; printf oops >&2; exit 7");
        assert_eq!(exec.backend, "restricted");
        assert_eq!(exec.exit, Some(7));
        assert!(!exec.signaled);
        assert_eq!(exec.stdout, "hello");
        assert_eq!(exec.stderr, "oops");
        assert!(!exec.timed_out);
        assert!(!exec.truncated);
        assert!(exec.error.is_none());
    }

    #[test]
    fn timeout_kills_the_process_group() {
        let tmp = TempWorkspace::new("timeout");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();

        let exec = sandbox.run_in("sleep 5", None, Some(Duration::from_secs(1)));
        assert!(exec.timed_out, "1s timeout must fire for `sleep 5`");
        assert!(exec.signaled, "killed process reports a signal");
        assert_eq!(exec.exit, None);
        assert!(
            exec.duration_ms < 4_000,
            "timeout must not wait for sleep: {}ms",
            exec.duration_ms
        );
        assert!(exec.error.is_none());
    }

    #[test]
    fn cwd_outside_workspace_is_refused() {
        let tmp = TempWorkspace::new("cwd-escape");
        let mut cfg = Config::new(tmp.path());
        cfg.toolchain = false;
        let sandbox = Sandbox::with_backend(cfg, Backend::Restricted).unwrap();
        let exec = sandbox.run_in("true", Some(Path::new("/tmp")), None);
        assert_eq!(exec.exit, None);
        assert!(exec.error.is_some());
    }

    #[test]
    fn usage_skips_build_caches_and_state() {
        let tmp = TempWorkspace::new("usage");
        std::fs::write(tmp.path().join("src.txt"), b"12345").unwrap();
        for dir in ["target", ".git", "node_modules", ".sim_harn"] {
            std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
            std::fs::write(tmp.path().join(dir).join("big.bin"), vec![0u8; 4096]).unwrap();
        }
        let sandbox = Sandbox::with_backend(Config::new(tmp.path()), Backend::Restricted).unwrap();
        assert_eq!(sandbox.usage_bytes(), 5);
    }
}

/// Temporary workspace under the system temp dir, removed on drop.
#[cfg(test)]
pub(crate) struct TempWorkspace(PathBuf);

#[cfg(test)]
impl TempWorkspace {
    pub(crate) fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "harness-sandbox-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp workspace");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
