//! Fixture session: a realistic debugging run that exercises truncation,
//! stale-tool dropping, and summarization at the default budget.

use harness_core::{Config, Event, LoggedEvent, NamedText};

const SYSTEM: &str = "You are a coding agent working inside a repository on the user's machine. \
Read the code before guessing. Make the smallest change that fixes the root cause, then prove it \
with the narrowest test that exercises it. Never claim a result you did not observe. When a tool \
output is truncated, re-run the command with a filter instead of re-reading it whole. Keep the \
user's scratchpad current.";

const TASK: &str = "Make crates/gateway/tests/stream.rs deterministic under CI load. Do not weaken \
the assertions. If the test itself is wrong, say why with evidence from a run.";

const RULES: &str = "cargo test -p gateway --test stream        # target test\n\
cargo clippy --all-targets -- -D warnings  # must be clean\n\
Rust 2021. No new dependencies without asking. No unsafe.\n\
Comments explain why, not what. Commit subjects: imperative, one line.";

const READ_STREAM: &str = "1  use std::time::Duration;\n2  \n3  use gateway::stream::{ChannelWriter, Frame};\n4  use tokio::sync::mpsc;\n5  \n6  #[tokio::test(flavor = \"multi_thread\", worker_threads = 2)]\n7  async fn writer_closes_after_final_frame() {\n8      let (tx, mut rx) = mpsc::channel::<Frame>(4);\n9      let writer = ChannelWriter::new(tx, Duration::from_millis(25));\n10 \n11     writer.send(Frame::data(\"hello\")).await.unwrap();\n12     writer.send(Frame::data(\"world\")).await.unwrap();\n13     writer.finish().await.unwrap();\n14 \n15     let mut seen = 0;\n16     while let Some(frame) = rx.recv().await {\n17         assert!(!frame.is_close(), \"closed before final frame was read\");\n18         seen += 1;\n19     }\n20     assert_eq!(seen, 2);\n21 }\n22 \n23 // the backpressure test asserts the writer never drops under a slow reader\n24 #[tokio::test(flavor = \"multi_thread\", worker_threads = 2)]\n25 async fn backpressure_waits_for_slow_consumer() {\n26     let (tx, mut rx) = mpsc::channel::<Frame>(1);\n27     let writer = ChannelWriter::new(tx, Duration::from_millis(200));\n28 \n29     let slow = tokio::spawn(async move {\n30         tokio::time::sleep(Duration::from_millis(40)).await;\n31         rx.recv().await\n32     });\n33 \n34     for i in 0..8 {\n35         writer\n36             .send(Frame::data(format!(\"chunk-{i}\")))\n37             .await\n38             .expect(\"writer must wait, not drop\");\n39     }\n40     assert!(slow.await.unwrap().is_some());\n41 }\n";

/// Deterministic, grep-able test output. Large enough that the default tool cap
/// has to cut it down.
pub fn test_log(seed: usize, lines: usize) -> String {
    let mut out = String::with_capacity(lines * 52);
    for i in 0..lines {
        let ms = (i * 17 + seed * 13) % 900;
        match (i + seed) % 41 {
            0 => out.push_str(&format!("test stream::flush_order_{i:04} ... FAILED\n")),
            7 => out.push_str(&format!(
                "thread 'main' panicked at crates/gateway/tests/stream.rs:{}: receiver closed before final flush ({} ms)\n",
                40 + i % 40,
                ms
            )),
            _ => out.push_str(&format!(
                "test stream::case_{i:04} ... ok ({} ms)\n",
                ms
            )),
        }
    }
    out.push_str(
        "\nfailures:\n    stream::flush_order_0000\n\ntest result: FAILED. 41 passed; 1 failed; finished in 4.21s\n",
    );
    out
}

pub fn seed() -> (Config, Vec<LoggedEvent>) {
    let mut config = Config {
        model: "claude-sonnet-4.5".into(),
        system_prompt: SYSTEM.into(),
        task: TASK.into(),
        rules: vec![NamedText {
            name: "AGENTS.md".into(),
            text: RULES.into(),
        }],
        ..Config::default()
    };

    let events = vec![
        Event::User {
            text: "CI is red about 30% of the time, only on crates/gateway/tests/stream.rs. It passes locally every time. A failing run is attached."
                .into(),
        },
        Event::Assistant {
            text: "Reading the test and the writer's shutdown path before touching anything. The interesting question is who observes the close: the channel, the writer task, or the test's recv loop."
                .into(),
        },
        Event::ToolCall {
            name: "read".into(),
            input: "crates/gateway/tests/stream.rs".into(),
        },
        Event::ToolResult {
            name: "read".into(),
            text: READ_STREAM.into(),
        },
        Event::Assistant {
            text: "The test spins until the channel reports closed and asserts that it never saw a close frame before the payload was read. Under load the writer can finish and drop the sender while a frame is still buffered, so recv() yields the remaining frames and then Closed in the same poll batch. That is not a test bug yet, but the assertion cannot distinguish 'closed early' from 'drained at the end'. Reproducing 30x to get the distribution."
                .into(),
        },
        Event::ToolCall {
            name: "cargo test".into(),
            input: "for i in $(seq 30); do cargo test -p gateway --test stream -- --nocapture || echo FAIL; done"
                .into(),
        },
        Event::ToolResult {
            name: "cargo test".into(),
            text: test_log(7, 420),
        },
        Event::Assistant {
            text: "Nine of thirty runs failed, all with the same panic at the same address, all after a 4.2s plateau that smells like a 2 vCPU runner losing a race. The frames are not lost; the close is observed before the final flush is acknowledged. Next I want to see the writer's finish path before deciding whether this is a fix or a test correction."
                .into(),
        },
        Event::Memo {
            text: "CI runners for this repo are 2 vCPU, 8 GiB. The gateway uses tokio 1.44 with a 4-slot bounded channel for frames."
                .into(),
            tags: vec!["repo".into(), "infra".into()],
        },
        Event::Assistant {
            text: "Read the finish path: it sends Close, then awaits a flush on the shared sink. The bug is that the flush future is polled under the same select as the timeout, so a timeout branch can win the race even when the flush is ready. The fix is to await the flush outside the select and only then signal completion, which also makes the backpressure test meaningful."
                .into(),
        },
        Event::User {
            text: "The retry layer wraps this writer too. Does it inherit the same race, or does it cancel the inner future before the flush can land?"
                .into(),
        },
        Event::Assistant {
            text: "It inherits it, and worse. Retry owns a cloned sink, so a cancelled attempt drops its in-flight flush while the clone still holds the close. The next attempt then writes into a sink the test already believes is closed: that is the second close frame in the failing trace, four milliseconds after the first. A fix at the call site would leave this path broken, so the assertion has to sit at the boundary the retry shares, not inside one attempt."
                .into(),
        },
        Event::User {
            text: "Then the fix has to own the ordering at the sink. Does backpressure still hold if the sink is shared across attempts?"
                .into(),
        },
        Event::Assistant {
            text: "The sink already serialises writes behind a mutex, so byte order survives sharing. What is missing is that close is a separate message which can overtake a queued flush. If close carries the flush sequence number and the sink refuses anything after it, both paths collapse into one guarantee, and the test can assert that ordering deterministically instead of race-sampling a timing window. That is the smallest edit that covers retry, backpressure, and the plain writer."
                .into(),
        },
        Event::User {
            text: "If close carries the sequence number, what happens to the 25 ms timeout in the test? I don't want a test that passes only because the select arm got lucky."
                .into(),
        },
        Event::Assistant {
            text: "The timeout stays, but as a liveness bound rather than the ordering mechanism. The assertion becomes: every frame whose sequence is below the close's sequence was received before it. That is a property of the sink and holds however long the select waits. Keep 25 ms so a wedged sink fails fast instead of hanging CI; if it fires, the test fails on the missing sequence, not on a spurious close."
                .into(),
        },
        Event::User {
            text: "And the retry test? It should cover the shared sink without duplicating the ordering assertions."
                .into(),
        },
        Event::Assistant {
            text: "One test owns ordering, the other owns cancellation. Retry cancels an attempt mid-flush, then asserts that the next attempt cannot observe a closed sink until the cancelled flush is accounted for: no close outlives its flush across attempts. Different property, same helper, still under a second on the 2 vCPU runner."
                .into(),
        },
        Event::User {
            text: "Good. Does the fix hold when the consumer is slower than the writer? Run the backpressure suite too, and tell me whether the timeout still has any role."
                .into(),
        },
        Event::ToolCall {
            name: "cargo test".into(),
            input: "cargo test -p gateway --test backpressure --release".into(),
        },
        Event::ToolResult {
            name: "cargo test".into(),
            text: test_log(11, 380),
        },
        Event::Scratchpad {
            text: "- [x] read stream.rs\n- [x] reproduce 30x (9/30 failed)\n- [x] inspect finish/flush ordering\n- [ ] write failing unit test for flush-before-close\n- [ ] backpressure suite\n- [ ] clippy\n"
                .into(),
        },
        Event::User {
            text: "Before you change anything, write the failing test first and show me the failure. Then make it pass with the smallest edit that survives both suites."
                .into(),
        },
    ];

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let n = events.len() as i64;
    let logged = events
        .into_iter()
        .enumerate()
        .map(|(i, event)| LoggedEvent {
            seq: i as u64 + 1,
            at: now - (n - i as i64) * 9,
            event,
        })
        .collect();

    config.pins.sort_unstable();
    (config, logged)
}
