//! Execution sandbox.
//!
//! With bubblewrap: new user, pid, net, ipc, uts and mount namespaces; `/usr`
//! and `/etc` read-only; a private `/tmp`; the workspace bound read-write at
//! its own path; no network unless explicitly allowed. Without bubblewrap the
//! restricted backend runs the command with rlimits and a scrubbed environment
//! and says so in `Capabilities` — it does not pretend to isolate.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

pub mod exec;
pub mod snapshot;

pub use snapshot::{CleanupReport, RestoreReport, SnapshotMeta};

#[derive(Clone, Debug)]
pub struct Config {
    pub workspace: PathBuf,
    pub network: bool,
    pub timeout: Duration,
    /// Per-process CPU seconds, enforced with `ulimit -t`.
    pub cpu_seconds: u64,
    /// Address-space cap per process, `ulimit -v`.
    pub memory_mb: u64,
    /// Largest single file, `ulimit -f`.
    pub max_file_mb: u64,
    /// Private `/tmp` size.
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

    fn isolates(&self) -> bool {
        matches!(self, Backend::Bubblewrap { .. })
    }
}

pub fn detect() -> Backend {
    match std::process::Command::new("bwrap").arg("--version").output() {
        Ok(out) if out.status.success() => Backend::Bubblewrap {
            version: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        },
        _ => Backend::Restricted,
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub cpu_seconds: u64,
    pub memory_mb: u64,
    pub max_file_mb: u64,
    pub tmp_mb: u64,
    pub max_workspace_mb: u64,
    pub timeout_s: u64,
}

#[derive(Clone, Debug, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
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
            limits: Limits {
                cpu_seconds: self.cfg.cpu_seconds,
                memory_mb: self.cfg.memory_mb,
                max_file_mb: self.cfg.max_file_mb,
                tmp_mb: self.cfg.tmp_mb,
                max_workspace_mb: self.cfg.max_workspace_mb,
                timeout_s: self.cfg.timeout.as_secs(),
            },
        }
    }

    pub fn run(&self, command: &str) -> Exec {
        self.run_in(command, None, None)
    }

    pub fn run_in(&self, command: &str, cwd: Option<&Path>, timeout: Option<Duration>) -> Exec {
        let timeout = timeout.unwrap_or(self.cfg.timeout).clamp(
            Duration::from_secs(1),
            Duration::from_secs(300),
        );
        let cwd = match cwd {
            Some(path) => match path.canonicalize() {
                Ok(path) if path.starts_with(&self.root) => path,
                Ok(_) => return self.setup_error(command, "cwd escapes the workspace"),
                Err(e) => return self.setup_error(command, &format!("cwd: {e}")),
            },
            None => self.root.clone(),
        };

        let mut cmd = self.command(command, &cwd);
        tune(&mut cmd);

        let raw = match exec::run(cmd, timeout) {
            Ok(raw) => raw,
            Err(e) => return self.setup_error(command, &format!("spawn: {e}")),
        };

        let workspace_bytes = self.usage_bytes();
        let over_quota = workspace_bytes > self.cfg.max_workspace_mb * 1024 * 1024;
        let keep = exec::PIPE_KEEP;
        let truncated = raw.stdout.len() >= keep || raw.stderr.len() >= keep;

        Exec {
            command: command.to_string(),
            backend: self.backend.name().into(),
            exit: raw.exit,
            signaled: raw.signal,
            stdout: String::from_utf8_lossy(&raw.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&raw.stderr).into_owned(),
            duration_ms: raw.duration.as_millis() as u64,
            timed_out: raw.timed_out,
            truncated,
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

    fn command(&self, command: &str, cwd: &Path) -> std::process::Command {
        let mut cmd = match &self.backend {
            Backend::Bubblewrap { .. } => {
                let mut cmd = std::process::Command::new("bwrap");
                cmd.arg("--die-with-parent")
                    .arg("--new-session")
                    .arg("--unshare-all");
                if self.cfg.network {
                    cmd.arg("--share-net");
                }
                cmd.arg("--cap-drop").arg("ALL");
                cmd.arg("--ro-bind").arg("/usr").arg("/usr");
                for path in &self.cfg.ro_binds {
                    if path.exists() {
                        cmd.arg("--ro-bind").arg(path).arg(path);
                    }
                }
                // The dynamic loader lives in /lib64, so these links are load
                // bearing, not cosmetics.
                for (link, target) in [
                    ("/bin", "usr/bin"),
                    ("/lib", "usr/lib"),
                    ("/lib64", "usr/lib64"),
                ] {
                    let path = Path::new(link);
                    if !path.exists() && std::fs::symlink_metadata(path).is_err() {
                        continue;
                    }
                    if std::fs::symlink_metadata(path)
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(false)
                    {
                        cmd.arg("--symlink").arg(target).arg(link);
                    } else {
                        cmd.arg("--ro-bind").arg(link).arg(link);
                    }
                }
                if let Some((cargo, rustup)) = self.toolchain_paths() {
                    cmd.arg("--bind").arg(&cargo).arg(&cargo);
                    if rustup.exists() {
                        cmd.arg("--ro-bind").arg(&rustup).arg(&rustup);
                    }
                }
                cmd.arg("--proc")
                    .arg("/proc")
                    .arg("--dev")
                    .arg("/dev")
                    .arg("--size")
                    .arg((self.cfg.tmp_mb * 1024 * 1024).to_string())
                    .arg("--tmpfs")
                    .arg("/tmp");
                cmd.arg("--bind").arg(&self.root).arg(&self.root);
                // The harness's own store stays out of reach of sandboxed code.
                let state = self.root.join(".sim_harn");
                if state.exists() {
                    cmd.arg("--ro-bind").arg(&state).arg(&state);
                }
                cmd.arg("--chdir").arg(cwd);
                cmd.arg("--clearenv")
                    .arg("--setenv")
                    .arg("PATH")
                    .arg(self.path_env());
                if let Some((cargo, rustup)) = self.toolchain_paths() {
                    cmd.arg("--setenv")
                        .arg("CARGO_HOME")
                        .arg(&cargo)
                        .arg("--setenv")
                        .arg("RUSTUP_HOME")
                        .arg(&rustup);
                }
                cmd.arg("--setenv")
                    .arg("HOME")
                    .arg("/tmp")
                    .arg("--setenv")
                    .arg("TERM")
                    .arg("dumb")
                    .arg("--setenv")
                    .arg("LANG")
                    .arg("C.UTF-8")
                    .arg("--setenv")
                    .arg("HARNESS")
                    .arg("1");
                cmd.arg("--").arg("/bin/sh");
                cmd
            }
            Backend::Restricted => {
                let mut cmd = std::process::Command::new("/bin/sh");
                cmd.current_dir(cwd)
                    .env_clear()
                    .env("PATH", self.path_env())
                    .env("HOME", "/tmp")
                    .env("TERM", "dumb")
                    .env("HARNESS", "1");
                cmd
            }
        };

        // Limits are set inside the shell so the command and its children
        // inherit them; a limit on bwrap itself would only bound bwrap.
        let script = format!(
            "ulimit -t {}; ulimit -v {}; ulimit -f {}; ulimit -c 0; exec /bin/sh -c \"$1\"",
            self.cfg.cpu_seconds,
            self.cfg.memory_mb * 1024,
            self.cfg.max_file_mb * 1024
        );
        cmd.arg("-c").arg(script).arg("harness").arg(command);
        cmd
    }

    fn toolchain_paths(&self) -> Option<(PathBuf, PathBuf)> {
        if !self.cfg.toolchain {
            return None;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let cargo = home.join(".cargo");
        cargo.is_dir().then(|| (cargo, home.join(".rustup")))
    }

    fn path_env(&self) -> String {
        match self.toolchain_paths() {
            Some((cargo, _)) => format!("{}/bin:/usr/bin:/bin", cargo.display()),
            None => "/usr/bin:/bin".into(),
        }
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
