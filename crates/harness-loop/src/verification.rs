//! Harness-owned verification: after a write, run the narrowest command that
//! can falsify the change. The result is fed back into context, not hidden.

use std::time::Duration;

use harness_sandbox::Sandbox;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    pub command: String,
    pub ok: bool,
    pub exit: Option<i32>,
    pub duration_ms: u64,
    pub output: String,
}

pub fn needs_verification(tool: &str) -> bool {
    matches!(tool, "write_file" | "edit_file")
}

pub fn run_command(sandbox: &Sandbox, command: &str) -> Verification {
    let exec = sandbox.run_in(command, None, Some(Duration::from_secs(120)));
    let mut text = String::new();
    if let Some(error) = &exec.error {
        text.push_str(error);
        text.push('\n');
    }
    text.push_str(&format!(
        "exit={}\n{}{}",
        exec.exit
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".into()),
        exec.stdout.trim_end(),
        exec.stderr.trim_end()
    ));
    let ok = exec.error.is_none() && !exec.timed_out && exec.exit == Some(0);
    Verification {
        command: command.to_string(),
        ok,
        exit: exec.exit,
        duration_ms: exec.duration_ms,
        output: text,
    }
}
