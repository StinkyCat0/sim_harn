use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use harness_guard::Guardrails;
use harness_loop::{Limits, Policy, PolicyContext, Runner, ScriptedPolicy, Status, Step};
use harness_tools::Router;
use serde_json::json;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("harness-loop-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("README.md"), "# demo\nbudget_tokens lives here\n").unwrap();
        Self(dir)
    }

    fn router(&self) -> Arc<Router> {
        Arc::new(Router::new(self.0.clone()).unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn list() -> Step {
    Step::Call {
        name: "list_dir".into(),
        args: json!({"path": "."}),
    }
}

#[test]
fn completes_and_feeds_tool_output_back() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![list(), Step::Finish("surveyed the tree".into())],
    )));

    let report = runner.run("lead", "survey the workspace");
    assert_eq!(report.status, Status::Completed);
    assert_eq!(report.turns, 2);
    assert_eq!(report.tool_calls, 1);
    assert!(report.final_text.unwrap().contains("surveyed"));
    assert!(report.tokens > 0);
    let tool = report.steps.iter().find(|s| s.kind == "tool").unwrap();
    assert!(tool.ok);
    assert!(tool.detail.contains("src/"), "{}", tool.detail);
}

#[test]
fn context_prompt_reaches_the_policy() {
    struct Capture(Arc<Mutex<String>>);
    impl Policy for Capture {
        fn name(&self) -> &str {
            "lead"
        }
        fn next(&mut self, ctx: &PolicyContext) -> Step {
            *self.0.lock().unwrap() = ctx.prompt.to_string();
            Step::Finish("done".into())
        }
    }

    let temp = Temp::new();
    let seen = Arc::new(Mutex::new(String::new()));
    let mut runner = Runner::new(temp.router()).agent(Box::new(Capture(seen.clone())));
    let report = runner.run("lead", "inspect the context");
    assert_eq!(report.status, Status::Completed);
    let prompt = seen.lock().unwrap().clone();
    assert!(prompt.starts_with("--- system ---"), "{}", &prompt[..40.min(prompt.len())]);
    assert!(prompt.contains("inspect the context"));
    assert!(prompt.contains("--- user ---"));
}

#[test]
fn max_turns_stops_a_chatty_policy() {
    let temp = Temp::new();
    let steps = (0..10).map(|i| Step::Say(format!("thought {i}"))).collect();
    let mut runner = Runner::new(temp.router())
        .limits(Limits {
            max_turns: 3,
            ..Limits::default()
        })
        .agent(Box::new(ScriptedPolicy::new("lead", steps)));

    let report = runner.run("lead", "ramble");
    assert_eq!(report.status, Status::MaxTurns);
    assert_eq!(report.turns, 3);
    assert!(report.reason.contains("3 turns"));
}

#[test]
fn identical_calls_trip_the_stall_breaker() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .limits(Limits {
            stall_after: 2,
            ..Limits::default()
        })
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![list(), list(), list(), Step::Finish("never".into())],
        )));

    let report = runner.run("lead", "loop forever");
    assert_eq!(report.status, Status::Stall);
    assert_eq!(report.tool_calls, 1, "the repeat is refused, not executed");
    assert!(report.reason.contains("repeated 2 times"));
}

#[test]
fn token_ceiling_stops_the_run() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .limits(Limits {
            max_total_tokens: 10,
            ..Limits::default()
        })
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![Step::Say("x".repeat(200)), Step::Finish("done".into())],
        )));

    let report = runner.run("lead", "burn tokens");
    assert_eq!(report.status, Status::TokenBudget);
    assert_eq!(report.turns, 1);
    assert!(report.total_tokens > 10);
}

#[test]
fn delegation_runs_a_child_with_its_own_transcript() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Delegate {
                    agent: "reviewer".into(),
                    task: "read the readme".into(),
                },
                Step::Finish("delegated".into()),
            ],
        )))
        .agent(Box::new(ScriptedPolicy::new(
            "reviewer",
            vec![
                Step::Call {
                    name: "read_file".into(),
                    args: json!({"path": "README.md"}),
                },
                Step::Finish("readme is short".into()),
            ],
        )));

    let report = runner.run("lead", "survey");
    assert_eq!(report.status, Status::Completed);
    assert_eq!(report.children.len(), 1);
    let child = &report.children[0];
    assert_eq!(child.agent, "reviewer");
    assert_eq!(child.status, Status::Completed);
    assert_eq!(child.tool_calls, 1);
    assert!(child.summary.contains("short"));
    assert!(child.tokens > 0);

    let step = report.steps.iter().find(|s| s.kind == "delegate").unwrap();
    assert!(step.ok);

    // The child's policy is back in the registry, so a second run works.
    let again = runner.run("lead", "survey again");
    assert_eq!(again.status, Status::Completed);
}

#[test]
fn delegation_depth_is_bounded() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .limits(Limits {
            max_depth: 1,
            ..Limits::default()
        })
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Delegate {
                    agent: "child".into(),
                    task: "go deeper".into(),
                },
                Step::Finish("done".into()),
            ],
        )))
        .agent(Box::new(ScriptedPolicy::new(
            "child",
            vec![
                Step::Delegate {
                    agent: "grand".into(),
                    task: "too deep".into(),
                },
                Step::Finish("stopped at the limit".into()),
            ],
        )))
        .agent(Box::new(ScriptedPolicy::new(
            "grand",
            vec![Step::Finish("never reached".into())],
        )));

    let report = runner.run("lead", "survey");
    assert_eq!(report.status, Status::Completed);
    assert_eq!(report.children.len(), 1);
    let child = &report.children[0];
    assert_eq!(child.status, Status::Completed);
    assert!(child.summary.contains("limit"));
    assert!(child.children.is_empty());
}

#[test]
fn tool_errors_are_fed_back_not_fatal() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![
            Step::Call {
                name: "read_file".into(),
                args: json!({"path": "missing.rs"}),
            },
            Step::Finish("recovered".into()),
        ],
    )));

    let report = runner.run("lead", "read a missing file");
    assert_eq!(report.status, Status::Completed);
    let tool = report.steps.iter().find(|s| s.kind == "tool").unwrap();
    assert!(!tool.ok);
    assert!(!tool.detail.is_empty());
}

#[test]
fn unknown_agent_is_refused_and_the_run_continues() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![
            Step::Delegate {
                agent: "ghost".into(),
                task: "x".into(),
            },
            Step::Finish("carried on".into()),
        ],
    )));

    let report = runner.run("lead", "delegate to nobody");
    assert_eq!(report.status, Status::Completed);
    let step = report.steps.iter().find(|s| s.kind == "delegate").unwrap();
    assert!(!step.ok);
    assert!(step.detail.contains("unknown agent"));
    assert!(report.children.is_empty());
}

#[test]
fn unknown_lead_is_an_error_report() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router());
    let report = runner.run("nobody", "task");
    assert_eq!(report.status, Status::Error);
    assert!(report.reason.contains("unknown agent"));
}

#[test]
fn guarded_commands_never_execute_and_the_run_continues() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![
            Step::Call {
                name: "shell".into(),
                args: json!({"command": "rm -rf /"}),
            },
            Step::Finish("refused".into()),
        ],
    )));

    let report = runner.run("lead", "try to break the host");
    assert_eq!(report.status, Status::Completed);
    assert_eq!(report.blocked, 1);
    assert_eq!(report.tool_calls, 0, "a blocked call must not execute");
    let step = report.steps.iter().find(|s| s.kind == "guard").unwrap();
    assert!(!step.ok);
    assert!(step.detail.contains("filesystem root"), "{}", step.detail);
}

#[test]
fn an_approval_grant_unblocks_a_soft_command() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .guards(Guardrails {
            approved: vec!["rm".into()],
            allow_destructive: false,
        })
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Call {
                    name: "shell".into(),
                    args: json!({"command": "rm -rf target"}),
                },
                Step::Finish("ran it".into()),
            ],
        )));

    let report = runner.run("lead", "clean the build dir");
    assert_eq!(report.blocked, 0);
    assert_eq!(report.tool_calls, 1);
    assert!(report.steps.iter().any(|s| s.kind == "tool" && s.ok));
}

#[test]
fn verifiers_run_after_a_mutation_and_feed_back() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .verifiers(vec!["printf verified".into()])
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Call {
                    name: "write_file".into(),
                    args: json!({"path": "target/note.txt", "content": "x"}),
                },
                Step::Finish("done".into()),
            ],
        )));

    let report = runner.run("lead", "write a note");
    assert_eq!(report.status, Status::Completed);
    assert_eq!(report.verifications.len(), 1);
    assert!(report.verifications[0].ok, "{:?}", report.verifications[0]);
    assert!(report.verifications[0].output.contains("verified"));
    let step = report.steps.iter().find(|s| s.kind == "verify").unwrap();
    assert!(step.ok);
}

#[test]
fn failing_verifiers_are_reported_but_not_fatal() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router())
        .verifiers(vec!["exit 2".into()])
        .agent(Box::new(ScriptedPolicy::new(
            "lead",
            vec![
                Step::Call {
                    name: "write_file".into(),
                    args: json!({"path": "target/note.txt", "content": "x"}),
                },
                Step::Finish("done anyway".into()),
            ],
        )));

    let report = runner.run("lead", "write and verify");
    assert_eq!(report.status, Status::Completed);
    assert!(!report.verifications[0].ok);
    assert_eq!(report.verifications[0].exit, Some(2));
    assert!(!report.steps.iter().find(|s| s.kind == "verify").unwrap().ok);
}

#[test]
fn prompts_are_redacted_before_the_policy_sees_them() {
    struct Capture(Arc<Mutex<String>>);
    impl Policy for Capture {
        fn name(&self) -> &str {
            "lead"
        }
        fn next(&mut self, ctx: &PolicyContext) -> Step {
            *self.0.lock().unwrap() = ctx.prompt.to_string();
            Step::Finish("done".into())
        }
    }

    let temp = Temp::new();
    let seen = Arc::new(Mutex::new(String::new()));
    let mut runner = Runner::new(temp.router()).agent(Box::new(Capture(seen.clone())));
    let report = runner.run("lead", "use key sk-abcdefghijklmnopqrstuvwx now");

    assert!(report.redactions >= 1, "{}", report.redactions);
    let prompt = seen.lock().unwrap().clone();
    assert!(!prompt.contains("sk-abcdefghijklmnopqrstuvwx"), "{prompt}");
    assert!(prompt.contains("[redacted key]"));
}

#[test]
fn traces_capture_prompts_diffs_and_outcomes() {
    let temp = Temp::new();
    let mut runner = Runner::new(temp.router()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![
            Step::Call {
                name: "write_file".into(),
                args: json!({"path": "target/note.txt", "content": "x"}),
            },
            Step::Finish("wrote".into()),
        ],
    )));

    let report = runner.run("lead", "write a note");
    let id = report.trace_id.clone().expect("trace id");
    let path = temp
        .0
        .join(".sim_harn")
        .join("traces")
        .join(format!("{id}.jsonl"));
    let trace = std::fs::read_to_string(&path).expect("trace file");
    assert!(trace.contains("\"type\":\"start\""), "{trace}");
    assert!(trace.contains("\"type\":\"context\""));
    assert!(trace.contains("\"type\":\"tool\""));
    assert!(trace.contains("+x"), "{trace}");
    assert!(trace.contains("\"type\":\"run\""));

    let step = report.steps.iter().find(|s| s.kind == "tool").unwrap();
    assert!(step.detail.contains("--- diff ---"), "{}", step.detail);
    assert!(step.detail.contains("+x"));
}

#[test]
fn cancellation_stops_between_turns() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Cancel(Arc<AtomicBool>);
    impl Policy for Cancel {
        fn name(&self) -> &str {
            "lead"
        }
        fn next(&mut self, _ctx: &PolicyContext) -> Step {
            self.0.store(true, Ordering::Relaxed);
            Step::Say("thinking".into())
        }
    }

    let temp = Temp::new();
    let flag = Arc::new(AtomicBool::new(false));
    let mut runner = Runner::new(temp.router())
        .cancel(flag.clone())
        .agent(Box::new(Cancel(flag)));
    let report = runner.run("lead", "work");
    assert_eq!(report.status, Status::Cancelled);
    assert_eq!(report.turns, 1);
    assert!(report.reason.contains("cancelled"));
}

#[test]
fn history_seeds_follow_up_prompts() {
    let temp = Temp::new();
    let router = temp.router();
    let mut first = Runner::new(router.clone()).agent(Box::new(ScriptedPolicy::new(
        "lead",
        vec![Step::Say("remembered fact".into())],
    )));
    let first_report = first.run("lead", "first task");
    let transcript = first_report.transcript.clone();
    assert!(transcript.len() >= 2, "{}", transcript.len());

    struct Capture(Arc<Mutex<String>>);
    impl Policy for Capture {
        fn name(&self) -> &str {
            "lead"
        }
        fn next(&mut self, ctx: &PolicyContext) -> Step {
            *self.0.lock().unwrap() = ctx.prompt.to_string();
            Step::Finish("ok".into())
        }
    }

    let seen = Arc::new(Mutex::new(String::new()));
    let mut second = Runner::new(router)
        .history(transcript)
        .agent(Box::new(Capture(seen.clone())));
    let report = second.run("lead", "second task");
    assert_eq!(report.status, Status::Completed);
    let prompt = seen.lock().unwrap().clone();
    assert!(prompt.contains("remembered fact"), "{prompt}");
    assert!(prompt.contains("second task"));
    assert!(report.transcript.len() > 2);
}
