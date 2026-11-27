use std::path::PathBuf;

use harness_tools::{RouteReport, Router, ToolError};

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harness-tools-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn main() {}\nconst BUDGET: u32 = 1;\n").unwrap();
        std::fs::write(dir.join("README.md"), "# demo\nbudget_tokens lives here\n").unwrap();
        Self(dir)
    }

    fn router(&self) -> Router {
        Router::new(&self.0).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fence(name: &str, args: &str) -> String {
    format!("```tool {name}\n{args}\n```")
}

fn assert_ok(report: &RouteReport) -> harness_tools::ToolOutcome {
    assert!(report.error.is_none(), "route error: {:?}", report.error);
    assert_eq!(report.outcomes.len(), 1);
    let outcome = &report.outcomes[0];
    assert!(outcome.ok, "{} failed: {:?}", outcome.name, outcome.error);
    outcome.clone()
}

#[test]
fn reads_a_file_with_line_numbers() {
    let temp = Temp::new();
    let router = temp.router();
    let report = router.route(&fence("read_file", r#"{"path":"src/a.rs"}"#));
    let out = assert_ok(&report);
    assert!(out.output.contains("const BUDGET"), "{}", out.output);
    assert!(out.output.contains("[2 lines]"));
    assert!(out.output.contains("     1\tfn main"));
}

#[test]
fn unknown_tool_is_reported() {
    let temp = Temp::new();
    let report = temp.router().route(&fence("rm_rf", "{}"));
    let outcome = &report.outcomes[0];
    assert!(!outcome.ok);
    assert!(matches!(
        outcome.error,
        Some(ToolError::UnknownTool { ref name }) if name == "rm_rf"
    ));
}

#[test]
fn invented_parameters_are_rejected() {
    let temp = Temp::new();
    let report = temp
        .router()
        .route(&fence("read_file", r#"{"path":"src/a.rs","verbose":true}"#));
    let outcome = &report.outcomes[0];
    assert!(!outcome.ok);
    assert!(matches!(
        outcome.error,
        Some(ToolError::InvalidArgs { ref field, .. }) if field == "verbose"
    ));
}

#[test]
fn absolute_and_parent_paths_are_denied() {
    let temp = Temp::new();
    let router = temp.router();
    for path in ["/etc/passwd", "../../etc/passwd", "src/../../escape"] {
        let report = router.route(&fence("read_file", &format!(r#"{{"path":"{path}"}}"#)));
        let outcome = &report.outcomes[0];
        assert!(!outcome.ok, "{path} should be denied");
        assert!(
            matches!(outcome.error, Some(ToolError::Denied { .. })),
            "{path}: {:?}",
            outcome.error
        );
    }
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_denied() {
    let temp = Temp::new();
    std::os::unix::fs::symlink("/etc", temp.0.join("link")).unwrap();
    let report = temp.router().route(&fence("read_file", r#"{"path":"link/passwd"}"#));
    let outcome = &report.outcomes[0];
    assert!(!outcome.ok);
    assert!(matches!(outcome.error, Some(ToolError::Denied { .. })));
}

#[test]
fn edit_requires_a_unique_match() {
    let temp = Temp::new();
    let router = temp.router();
    router.route(&fence(
        "write_file",
        r#"{"path":"dup.txt","content":"alpha\nalpha\nbeta\n"}"#,
    ));

    let ambiguous = router.route(&fence(
        "edit_file",
        r#"{"path":"dup.txt","old":"alpha","new":"omega"}"#,
    ));
    let outcome = &ambiguous.outcomes[0];
    assert!(!outcome.ok);
    assert!(outcome.error.as_ref().unwrap().message().contains("2 times"));

    let all = router.route(&fence(
        "edit_file",
        r#"{"path":"dup.txt","old":"alpha","new":"omega","replace_all":true}"#,
    ));
    assert_ok(&all);
    let read = assert_ok(&router.route(&fence("read_file", r#"{"path":"dup.txt"}"#)));
    assert_eq!(read.output.matches("omega").count(), 2);

    let missing = router.route(&fence(
        "edit_file",
        r#"{"path":"dup.txt","old":"gamma","new":"x"}"#,
    ));
    assert!(missing.outcomes[0].error.as_ref().unwrap().message().contains("not found"));
}

#[test]
fn write_then_read_round_trips() {
    let temp = Temp::new();
    let router = temp.router();
    let write = assert_ok(&router.route(&fence(
        "write_file",
        r#"{"path":"notes/todo.md","content":"- [x] ship\n"}"#,
    )));
    assert!(write.output.contains("wrote"));
    let read = assert_ok(&router.route(&fence("read_file", r#"{"path":"notes/todo.md"}"#)));
    assert!(read.output.contains("- [x] ship"));
}

#[test]
fn search_reports_line_numbers() {
    let temp = Temp::new();
    let report = temp
        .router()
        .route(&fence("search", r#"{"pattern":"budget_tokens"}"#));
    let out = assert_ok(&report);
    assert!(out.output.contains("README.md:2:"), "{}", out.output);
    assert!(out.output.contains("1 match in 1 file"), "{}", out.output);
}

#[test]
fn search_counts_files_even_when_the_hit_cap_truncates() {
    let temp = Temp::new();
    std::fs::write(temp.0.join("many.txt"), "hit one\nhit two\nhit three\n").unwrap();
    let report = temp
        .router()
        .route(&fence("search", r#"{"pattern":"hit","max_results":2}"#));
    let out = assert_ok(&report);
    assert!(out.output.starts_with("2 matches in 1 file"), "{}", out.output);
}

#[test]
fn list_dir_shows_the_tree() {
    let temp = Temp::new();
    let out = assert_ok(&temp.router().route(&fence(
        "list_dir",
        r#"{"path":".","depth":2}"#,
    )));
    assert!(out.output.contains("src/"));
    assert!(out.output.contains("a.rs"));
    assert!(out.output.contains("README.md"));
}

#[test]
fn shell_reports_exit_status_as_a_result() {
    let temp = Temp::new();
    let router = temp.router();
    let ok = assert_ok(&router.route(&fence("shell", r#"{"command":"printf hi"}"#)));
    assert!(ok.output.contains("exit=0"));
    assert!(ok.output.contains("hi"));
    assert!(ok.output.contains("bubblewrap") || ok.output.contains("restricted"));

    let failed = assert_ok(&router.route(&fence("shell", r#"{"command":"exit 3"}"#)));
    assert!(failed.output.contains("exit=3"), "{}", failed.output);
}

#[test]
fn shell_is_killed_at_the_timeout() {
    let temp = Temp::new();
    let report = temp.router().route(&fence(
        "shell",
        r#"{"command":"sleep 5","timeout_s":1}"#,
    ));
    let outcome = &report.outcomes[0];
    assert!(!outcome.ok);
    assert!(matches!(outcome.error, Some(ToolError::Timeout { seconds: 1 })));
}

#[test]
fn multiple_calls_run_in_order() {
    let temp = Temp::new();
    let router = temp.router();
    let text = format!(
        "{}\n{}",
        fence("write_file", r#"{"path":"order.txt","content":"one\n"}"#),
        fence("read_file", r#"{"path":"order.txt"}"#)
    );
    let report = router.route(&text);
    assert_eq!(report.calls.len(), 2);
    assert!(report.outcomes.iter().all(|o| o.ok));
    assert!(report.outcomes[1].output.contains("one"));
}

#[test]
fn output_without_calls_surfaces_the_parse_error() {
    let temp = Temp::new();
    let report = temp.router().route("just talking, no tools");
    assert!(report.outcomes.is_empty());
    assert!(matches!(report.error, Some(ToolError::Parse { .. })));
}
