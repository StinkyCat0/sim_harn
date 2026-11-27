use std::path::{Path, PathBuf};
use std::time::Duration;

use harness_sandbox::{detect, Backend, Config, Sandbox};

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harness-sandbox-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sandbox(temp: &Temp) -> Sandbox {
    Sandbox::new(Config::new(temp.0.clone())).expect("sandbox")
}

fn restricted(temp: &Temp) -> Sandbox {
    Sandbox::with_backend(Config::new(temp.0.clone()), Backend::Restricted).expect("sandbox")
}

#[test]
fn capabilities_match_the_backend() {
    let temp = Temp::new();
    let sandbox = sandbox(&temp);
    let caps = sandbox.capabilities();
    let isolating = matches!(detect(), Backend::Bubblewrap { .. });
    assert_eq!(caps.filesystem_isolated, isolating);
    assert_eq!(caps.pid_isolated, isolating);
    assert_eq!(caps.network_isolated, isolating && !caps.network_allowed);
    assert_eq!(
        caps.workspace,
        temp.path().canonicalize().unwrap().display().to_string()
    );
    assert!(caps.limits.memory_mb > 0);
}

#[test]
fn writes_stay_inside_the_workspace() {
    let temp = Temp::new();
    let exec = sandbox(&temp).run("touch in.txt; touch /usr/escape; echo done");
    assert!(exec.stdout.contains("done"), "{}", exec.stderr);
    assert!(
        temp.path().join("in.txt").exists(),
        "workspace write did not reach the host"
    );
    if matches!(detect(), Backend::Bubblewrap { .. }) {
        assert!(
            exec.stderr.contains("Read-only file system"),
            "expected a read-only /usr, got: {:?}",
            exec.stderr
        );
    }
}

#[test]
fn network_namespace_has_no_routes() {
    if !matches!(detect(), Backend::Bubblewrap { .. }) {
        return;
    }
    let temp = Temp::new();
    let exec = sandbox(&temp).run("wc -l < /proc/net/route");
    assert_eq!(exec.stdout.trim(), "1", "route table: {:?}", exec.stdout);

    let sys = sandbox(&temp).run("ls /sys 2>&1");
    assert!(
        !sys.stdout.contains("class"),
        "/sys should not be mounted in the sandbox"
    );
}

#[test]
fn timeout_kills_the_run() {
    let temp = Temp::new();
    let exec = sandbox(&temp).run_in("sleep 5", None, Some(Duration::from_secs(1)));
    assert!(exec.timed_out);
    assert!(exec.duration_ms < 3_000, "took {}ms", exec.duration_ms);
}

#[test]
fn restricted_backend_still_runs_commands() {
    let temp = Temp::new();
    let sandbox = restricted(&temp);
    let exec = sandbox.run("printf hi");
    assert_eq!(exec.stdout, "hi");
    assert!(exec.error.is_none());
    assert!(!sandbox.capabilities().filesystem_isolated);
}

#[test]
fn file_size_limit_is_enforced() {
    let temp = Temp::new();
    let mut config = Config::new(temp.0.clone());
    config.max_file_mb = 8;
    let sandbox = Sandbox::new(config).expect("sandbox");
    let exec = sandbox.run("dd if=/dev/zero of=big.bin bs=1M count=64 2>&1 | tail -2");
    let size = std::fs::metadata(temp.path().join("big.bin"))
        .map(|m| m.len())
        .unwrap_or(0);
    assert!(
        size <= 10 * 1024 * 1024,
        "wrote {size} bytes despite the 8 MiB cap; exec: {exec:?}"
    );
}

#[test]
fn snapshot_then_restore_returns_the_workspace() {
    let temp = Temp::new();
    let sandbox = restricted(&temp);
    let snap = sandbox.snapshot("before edits").expect("snapshot");
    assert_eq!(snap.files, 2);
    assert!(snap.bytes > 0);

    std::fs::write(temp.path().join("src/main.rs"), "changed\n").unwrap();
    std::fs::remove_file(temp.path().join("README.md")).unwrap();
    std::fs::write(temp.path().join("new.txt"), "new\n").unwrap();

    let report = sandbox.restore(&snap.id).expect("restore");
    assert_eq!(report.files_written, 2);
    assert_eq!(report.files_removed, 1);
    assert_eq!(
        std::fs::read_to_string(temp.path().join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert!(temp.path().join("README.md").exists());
    assert!(!temp.path().join("new.txt").exists());
}

#[test]
fn cleanup_drops_unreferenced_blobs() {
    let temp = Temp::new();
    let sandbox = restricted(&temp);
    let first = sandbox.snapshot("one").expect("snapshot");
    std::fs::write(temp.path().join("src/main.rs"), "second version\n").unwrap();
    let second = sandbox.snapshot("two").expect("snapshot");

    let clean = sandbox.cleanup().expect("cleanup");
    assert_eq!(clean.snapshots, 2);
    assert_eq!(clean.blobs_removed, 0, "both versions are still referenced");
    assert_eq!(sandbox.snapshots().len(), 2);

    sandbox.drop_snapshot(&first.id).expect("drop");
    sandbox.drop_snapshot(&second.id).expect("drop");
    let clean = sandbox.cleanup().expect("cleanup");
    assert!(clean.blobs_removed >= 2, "{clean:?}");
    assert!(clean.bytes_freed > 0);
    assert!(sandbox.snapshots().is_empty());
}

#[test]
fn snapshot_requires_a_real_id() {
    let temp = Temp::new();
    let sandbox = restricted(&temp);
    assert!(sandbox.restore("../../etc").is_err());
    assert!(sandbox.restore("missing").is_err());
}
