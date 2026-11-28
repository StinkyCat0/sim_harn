//! Shell tool: everything runs inside the sandbox.
//!
//! Limits, namespace isolation, and the wall-clock kill belong to
//! `harness-sandbox`; this module maps arguments and formats the result. A
//! non-zero exit is a result, not a tool failure.

use std::time::Duration;

use harness_sandbox::Sandbox;

use crate::argument_validation::Args;
use crate::dispatch::{ToolFailure, Workspace};

pub fn run(
    sandbox: &Sandbox,
    workspace: &Workspace,
    args: &Args,
) -> Result<(String, Option<i32>), ToolFailure> {
    let command = args.str("command");
    if command.trim().is_empty() {
        return Err(ToolFailure::InvalidArgs {
            pointer: "command".into(),
            message: "must not be empty".into(),
        });
    }
    let cwd = workspace.resolve(args.opt_str("cwd").unwrap_or("."))?;
    if !cwd.is_dir() {
        return Err(ToolFailure::Failed {
            message: "cwd is not a directory".into(),
        });
    }
    let timeout = args.int_or("timeout_s", 30).clamp(1, 120);

    let exec = sandbox.run_in(
        command,
        Some(&cwd),
        Some(Duration::from_secs(timeout)),
    );

    if let Some(error) = exec.error {
        return Err(ToolFailure::Failed { message: error });
    }
    if exec.timed_out {
        return Err(ToolFailure::Timeout { seconds: timeout });
    }

    let status = exec
        .exit
        .map(|code| code.to_string())
        .unwrap_or_else(|| "signal".into());
    let mut out = format!("exit={status} in {} ms · {}", exec.duration_ms, exec.backend);
    if exec.over_quota {
        out.push_str(&format!(
            "\nwarning: workspace is {} bytes, over quota",
            exec.workspace_bytes
        ));
    }

    let stdout = exec.stdout.trim_end();
    let stderr = exec.stderr.trim_end();
    out.push_str("\n--- stdout ---\n");
    out.push_str(if stdout.is_empty() { "(empty)" } else { stdout });
    out.push_str("\n--- stderr ---\n");
    out.push_str(if stderr.is_empty() { "(empty)" } else { stderr });
    Ok((out, exec.exit))
}
