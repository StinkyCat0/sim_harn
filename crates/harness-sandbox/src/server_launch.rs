//! Launching long-lived server processes under the sandbox.
//!
//! `sandboxed_server_command` returns a [`std::process::Command`] only; the
//! caller owns stdio. When the sandbox has no filesystem isolation the command
//! is plain — and `Capabilities` already says so.

use std::path::Path;
use std::process::Command;

use crate::Capabilities;

/// Build the command that starts `program` with `args` inside/beside the
/// sandbox defined by `caps`, with `workspace` bound read-write at its own
/// absolute path.
pub fn sandboxed_server_command(
    caps: &Capabilities,
    program: &str,
    args: &[String],
    workspace: &Path,
) -> Command {
    if !caps.filesystem_isolated {
        let mut cmd = Command::new(program);
        cmd.args(args);
        return cmd;
    }

    let mut cmd = Command::new("bwrap");
    cmd.arg("--die-with-parent")
        .arg("--new-session")
        .arg("--unshare-all");
    if caps.network_allowed {
        cmd.arg("--share-net");
    }
    cmd.arg("--cap-drop").arg("ALL");

    cmd.arg("--ro-bind").arg("/usr").arg("/usr");
    if Path::new("/etc").exists() {
        cmd.arg("--ro-bind").arg("/etc").arg("/etc");
    }
    // The dynamic loader lives behind these links; without them a server
    // binary cannot start.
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

    cmd.arg("--proc")
        .arg("/proc")
        .arg("--dev")
        .arg("/dev")
        .arg("--size")
        .arg((caps.limits.tmp_mb * 1024 * 1024).to_string())
        .arg("--tmpfs")
        .arg("/tmp");
    cmd.arg("--bind").arg(workspace).arg(workspace);
    cmd.arg("--chdir").arg(workspace);
    cmd.arg("--").arg(program).args(args);
    cmd
}
