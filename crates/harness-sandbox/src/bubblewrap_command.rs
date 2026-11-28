//! Command construction for both backends.
//!
//! `build` produces the full `Command` for one [`crate::Sandbox::run_in`] call:
//! backend-specific mounts/environment, then a shell prelude that applies
//! rlimits and `exec`s the requested command.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::backend_detection::Backend;
use crate::limits;
use crate::Config;

/// Build the command for `command` running in `cwd` under `backend`.
///
/// Both backends run `/bin/sh -c <prelude> harness <command>` so the same
/// rlimits apply regardless of isolation.
pub fn build(backend: &Backend, cfg: &Config, root: &Path, cwd: &Path, command: &str) -> Command {
    let mut cmd = match backend {
        Backend::Bubblewrap { .. } => bubblewrap(cfg, root, cwd),
        Backend::Restricted => restricted(cfg, cwd),
    };
    cmd.arg("-c")
        .arg(limits::shell_prelude(cfg))
        .arg("harness")
        .arg(command);
    cmd
}

/// A bubblewrap invocation with the workspace bound writable at its own path.
fn bubblewrap(cfg: &Config, root: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new("bwrap");
    cmd.arg("--die-with-parent")
        .arg("--new-session")
        .arg("--unshare-all");
    if cfg.network {
        // `--unshare-all` otherwise drops the network namespace.
        cmd.arg("--share-net");
    }
    cmd.arg("--cap-drop").arg("ALL");

    cmd.arg("--ro-bind").arg("/usr").arg("/usr");
    for path in &cfg.ro_binds {
        if path.exists() {
            cmd.arg("--ro-bind").arg(path).arg(path);
        }
    }

    // The dynamic loader lives behind /bin -> usr/bin and /lib64 -> usr/lib64,
    // so these links are load bearing, not cosmetics.
    for (link, target) in [
        ("/bin", "usr/bin"),
        ("/lib", "usr/lib"),
        ("/lib64", "usr/lib64"),
    ] {
        let path = Path::new(link);
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            cmd.arg("--symlink").arg(target).arg(link);
        } else {
            cmd.arg("--ro-bind").arg(link).arg(link);
        }
    }

    if let Some((cargo, rustup)) = toolchain_paths(cfg) {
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
        .arg((cfg.tmp_mb * 1024 * 1024).to_string())
        .arg("--tmpfs")
        .arg("/tmp");

    cmd.arg("--bind").arg(root).arg(root);
    // The harness's own store stays out of reach of sandboxed code.
    let state = root.join(".sim_harn");
    if state.exists() {
        cmd.arg("--ro-bind").arg(&state).arg(&state);
    }

    cmd.arg("--chdir").arg(cwd);
    cmd.arg("--clearenv")
        .arg("--setenv")
        .arg("PATH")
        .arg(path_env(cfg));
    if let Some((cargo, rustup)) = toolchain_paths(cfg) {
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

/// The restricted backend isolates nothing; it runs a scrubbed shell in the
/// workspace and relies on rlimits plus the wall clock.
fn restricted(cfg: &Config, cwd: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.current_dir(cwd)
        .env_clear()
        .env("PATH", path_env(cfg))
        .env("HOME", "/tmp")
        .env("TERM", "dumb")
        .env("LANG", "C.UTF-8")
        .env("HARNESS", "1");
    cmd
}

/// `~/.cargo` (writable, for registry locks and build caches) and `~/.rustup`
/// (read-only), when the toolchain mount is enabled and `~/.cargo` exists.
pub(crate) fn toolchain_paths(cfg: &Config) -> Option<(PathBuf, PathBuf)> {
    if !cfg.toolchain {
        return None;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let cargo = home.join(".cargo");
    cargo.is_dir().then(|| (cargo, home.join(".rustup")))
}

fn path_env(cfg: &Config) -> String {
    match toolchain_paths(cfg) {
        Some((cargo, _)) => format!("{}/bin:/usr/bin:/bin", cargo.display()),
        None => "/usr/bin:/bin".into(),
    }
}
