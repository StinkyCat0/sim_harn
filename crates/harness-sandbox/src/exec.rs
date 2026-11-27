//! Spawn with drained pipes and a wall-clock kill.
//!
//! Both pipes are always drained so a chatty child cannot block on a full
//! buffer; only the first `PIPE_KEEP` bytes are kept.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const PIPE_KEEP: usize = 64 * 1024;

pub struct Raw {
    pub exit: Option<i32>,
    pub signal: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub duration: Duration,
}

pub fn run(mut cmd: Command, timeout: Duration) -> std::io::Result<Raw> {
    let started = Instant::now();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_thread = std::thread::spawn(move || read_capped(stdout));
    let err_thread = std::thread::spawn(move || read_capped(stderr));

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
                let _ = kill_group(&mut child);
                return Err(e);
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            let _ = kill_group(&mut child);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();

    Ok(Raw {
        exit: status.and_then(|s| s.code()),
        signal: status.map(|s| s.code().is_none()).unwrap_or(false),
        stdout,
        stderr,
        timed_out,
        duration: started.elapsed(),
    })
}

/// `tune` put the child in its own session, so the negative pid is its group.
fn kill_group(child: &mut std::process::Child) -> std::io::Result<()> {
    let pid = child.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}

fn read_capped(mut pipe: impl Read) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if kept.len() < PIPE_KEEP {
                    let take = n.min(PIPE_KEEP - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
            Err(_) => break,
        }
    }
    kept
}
