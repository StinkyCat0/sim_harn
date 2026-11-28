//! Built-in dispatch against a real temporary workspace.

use serde_json::json;

use crate::dispatch::BuiltinProvider;

fn workspace(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "harness-tools-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn file_tools_round_trip_through_dispatch() {
    let dir = workspace("files");
    let provider = BuiltinProvider::new(&dir).unwrap();

    let written = provider.dispatch(
        "write_file",
        &json!({"path": "notes/a.txt", "content": "hello\n"}),
    );
    assert!(!written.is_error, "{written:?}");

    let read = provider.dispatch("read_file", &json!({"path": "notes/a.txt"}));
    assert!(!read.is_error);
    assert!(text(&read).contains("hello"));

    let edited = provider.dispatch(
        "edit_file",
        &json!({"path": "notes/a.txt", "old": "hello", "new": "goodbye"}),
    );
    assert!(!edited.is_error, "{edited:?}");
    assert!(std::fs::read_to_string(dir.join("notes/a.txt"))
        .unwrap()
        .contains("goodbye"));

    let listed = provider.dispatch("list_dir", &json!({"path": ".", "depth": 2}));
    assert!(!listed.is_error);
    assert!(text(&listed).contains("a.txt"));

    let found = provider.dispatch("search", &json!({"pattern": "goodbye"}));
    assert!(!found.is_error);
    assert!(text(&found).contains("notes/a.txt"));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn escaping_the_workspace_is_refused() {
    let dir = workspace("escape");
    let provider = BuiltinProvider::new(&dir).unwrap();
    for path in ["../secret", "/etc/passwd", "a/../../secret"] {
        let outcome = provider.dispatch("read_file", &json!({"path": path}));
        assert!(outcome.is_error, "{path} was not refused");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn shell_requires_isolation_and_says_so() {
    let dir = workspace("shell");
    let provider = BuiltinProvider::new(&dir).unwrap();
    let isolated = provider.sandbox_arc().capabilities().filesystem_isolated;
    let outcome = provider.dispatch("shell", &json!({"command": "printf hi"}));
    if isolated {
        assert!(!outcome.is_error, "{outcome:?}");
        assert!(text(&outcome).contains("hi"), "{}", text(&outcome));
    } else {
        assert!(outcome.refusal.is_some(), "{outcome:?}");
        assert!(text(&outcome).contains("sandbox unavailable"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_arguments_fail_before_the_handler() {
    let dir = workspace("args");
    let provider = BuiltinProvider::new(&dir).unwrap();
    let outcome = provider.dispatch("read_file", &json!({"path": 7}));
    assert!(outcome.is_error);
    assert!(text(&outcome).contains("type"));
    std::fs::remove_dir_all(dir).unwrap();
}

fn text(outcome: &harness_protocol::ToolCallOutcome) -> String {
    outcome
        .content
        .iter()
        .map(|block| match block {
            harness_schema::ContentBlock::Text { text } => text.clone(),
            harness_schema::ContentBlock::Json { json } => json.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_provider_level_guard_blocks_a_direct_shell_call() {
    let dir = workspace("guard");
    let provider = BuiltinProvider::new(&dir)
        .unwrap()
        .with_guard(harness_guard::GuardRules::default());
    let outcome = provider.dispatch("shell", &json!({"command": "rm -rf /"}));
    assert!(outcome.is_error);
    assert!(matches!(
        outcome.refusal,
        Some(harness_protocol::tool_server::Refusal::GuardDenied(_))
    ));
    let ok = provider.dispatch("list_dir", &json!({"path": "."}));
    assert!(!ok.is_error);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn glob_matches_recursive_paths() {
    let dir = workspace("glob");
    std::fs::create_dir_all(dir.join("src/nested")).unwrap();
    std::fs::write(dir.join("src/nested/main.rs"), "fn main() {}\n").unwrap();
    let provider = BuiltinProvider::new(&dir).unwrap();
    let found = provider.dispatch("glob", &json!({"pattern": "src/**/*.rs"}));
    assert!(!found.is_error, "{found:?}");
    assert!(
        text(&found).contains("src/nested/main.rs"),
        "{}",
        text(&found)
    );
    std::fs::remove_dir_all(dir).unwrap();
}
