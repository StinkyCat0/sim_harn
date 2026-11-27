//! Shell execution with a wall-clock kill and drained, capped output.
//!
//! A non-zero exit is a result, not a tool failure: the model needs the status
//! and the output to decide what to do next.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::{rel, Args, Router, ToolError};

const KEEP_BYTES: usize = 256 * 1024;

pub fn run(router: &Router, args: &Args) -> Result<String, ToolError> {
    let command = args.str("command");
    if command.trim().is_empty() {
        return Err(ToolError::InvalidArgs {
            field: "command".into(),
            message: "must not be empty".into(),
        });
    }
    let cwd = router.resolve(args.opt_str("cwd").unwrap_or("."))?;
    if !cwd.is_dir() {
        return Err(ToolError::Failed {
            message: format!("cwd {} is not a directory", rel(router, &cwd)),
        });
    }
    let timeout = args.int_or("timeout_s", 30).clamp(1, 120);

    let started = Instant::now();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(&cwd)
        .env("HARNESS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ToolError::Failed {
            message: format!("spawn failed: {e}"),
        })?;

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_thread = std::thread::spawn(move || read_capped(stdout));
    let err_thread = std::thread::spawn(move || read_capped(stderr));

    let deadline = started + Duration::from_secs(timeout);
    let mut status = None;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(exited)) => {
                status = Some(exited);
                break;
            }
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ToolError::Failed {
                    message: format!("wait failed: {e}"),
                });
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(12));
    }

    let out = out_thread.join().unwrap_or_default();
    let err = err_thread.join().unwrap_or_default();
    let elapsed = started.elapsed();

    if timed_out {
        return Err(ToolError::Timeout { seconds: timeout });
    }

    let code = status
        .and_then(|s| s.code())
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".into());
    let stdout = String::from_utf8_lossy(&out);
    let stderr = String::from_utf8_lossy(&err);

    Ok(format!(
        "exit={code} in {} ms\n--- stdout ---\n{}\n--- stderr ---\n{}",
        elapsed.as_millis(),
        or_empty(stdout.trim_end()),
        or_empty(stderr.trim_end())
    ))
}

fn or_empty(text: &str) -> &str {
    if text.is_empty() {
        "(empty)"
    } else {
        text
    }
}

/// Always drain the pipe so the child cannot block on a full buffer; keep only
/// the first `KEEP_BYTES`.
fn read_capped(mut pipe: impl Read) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if kept.len() < KEEP_BYTES {
                    let take = n.min(KEEP_BYTES - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    kept
}
