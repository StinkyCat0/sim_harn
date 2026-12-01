//! Compact, UI-facing summaries of session and SIM JSON.
//!
//! The desktop app receives these documents as strings. Parsing lives here so
//! the widgets stay free of `serde_json` details and the formatting rules are
//! covered by unit tests.

use harness_schema::SimRecord;
use serde_json::Value;

/// One row of the session picker.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub description: String,
    pub events: usize,
    pub tools: usize,
}

/// The last eight characters of `id`, or the whole id when it is shorter.
pub fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 8 {
        id.to_string()
    } else {
        chars[chars.len() - 8..].iter().collect()
    }
}

/// Describe a session document. Returns `None` when the JSON is malformed.
///
/// The description is the text of the first `user` event, whitespace-collapsed
/// and capped at 64 characters. Events without text are still counted.
pub fn describe(id: &str, session_json: &str) -> Option<SessionSummary> {
    let root: Value = serde_json::from_str(session_json).ok()?;
    let events = root.get("events").and_then(Value::as_array);

    let mut description = String::new();
    let mut tools = 0;
    let mut have_description = false;

    for item in events.into_iter().flatten() {
        let event = item.get("event").unwrap_or(item);
        let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "tool_call" {
            tools += 1;
        }
        if !have_description && kind == "user" {
            if let Some(text) = event.get("text").and_then(Value::as_str) {
                description = collapse(text, 64);
                have_description = true;
            }
        }
    }

    Some(SessionSummary {
        id: id.to_string(),
        description,
        events: events.map_or(0, |events| events.len()),
        tools,
    })
}

/// The last `limit` attempts across every problem, ordered by round and
/// attempt id. Each line is `round N · what · passed/total`.
pub fn sim_tail(sim_json: &str, limit: usize) -> Vec<String> {
    let mut attempts = Vec::new();
    if let Ok(record) = serde_json::from_str::<SimRecord>(sim_json) {
        for problem in record.problems {
            for attempt in problem.attempts {
                attempts.push((
                    attempt.round,
                    attempt.attempt_id.as_str().to_string(),
                    attempt.what,
                    attempt.passed,
                    attempt.total,
                ));
            }
        }
    } else if let Ok(root) = serde_json::from_str::<Value>(sim_json) {
        collect_value_attempts(&root, &mut attempts);
    }

    attempts.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let start = attempts.len().saturating_sub(limit);
    attempts[start..]
        .iter()
        .map(|(round, _, what, passed, total)| {
            format!("round {round} · {} · {passed}/{total}", collapse(what, 60))
        })
        .collect()
}

/// Human age label: `now`, `3m ago`, `2h ago`, or `4d ago`.
pub fn age_label(now_ms: i64, then_ms: i64) -> String {
    let delta = now_ms.saturating_sub(then_ms);
    if delta <= 0 {
        return "now".to_string();
    }

    let minutes = delta / 60_000;
    if minutes < 1 {
        return "now".to_string();
    }
    if minutes < 60 {
        return format!("{minutes}m ago");
    }

    let hours = delta / 3_600_000;
    if hours < 24 {
        return format!("{hours}h ago");
    }

    format!("{}d ago", delta / 86_400_000)
}

fn collect_value_attempts(root: &Value, out: &mut Vec<(u32, String, String, u32, u32)>) {
    let Some(problems) = root.get("problems").and_then(Value::as_array) else {
        return;
    };
    for problem in problems {
        let Some(attempts) = problem.get("attempts").and_then(Value::as_array) else {
            continue;
        };
        for attempt in attempts {
            let round = attempt.get("round").and_then(Value::as_u64).unwrap_or(0);
            let attempt_id = attempt
                .get("attemptId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let what = attempt
                .get("what")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let passed = attempt.get("passed").and_then(Value::as_u64).unwrap_or(0);
            let total = attempt.get("total").and_then(Value::as_u64).unwrap_or(0);
            out.push((round as u32, attempt_id, what, passed as u32, total as u32));
        }
    }
}

/// Collapse whitespace runs to single spaces and cap the result at `max`
/// characters, appending an ellipsis when truncated.
fn collapse(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let mut shortened: String = flat.chars().take(max).collect();
        shortened.push('…');
        shortened
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = r#"{
        "id": "s-1795887200131-000003",
        "updatedAt": 1795903451808,
        "events": [
            {"seq": 1, "at": 0, "event": {"type": "user", "text": "  build   a tiny\n app  "}},
            {"seq": 2, "at": 0, "event": {"type": "tool_call", "name": "shell"}},
            {"seq": 3, "at": 0, "event": {"type": "assistant", "text": "done"}}
        ]
    }"#;

    fn provenance(round: u32) -> String {
        format!(
            r#"{{"runId":"run-1700000000000-a1b2c3","domain":"coding","benchmark":"local_coding_v1","policy":{{"provider":"openai","model":"gpt-4o-mini"}},"harnessDigest":"sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","round":{round}}}"#
        )
    }

    fn attempt(id: &str, round: u32, what: &str, passed: u32, total: u32) -> String {
        format!(
            r#"{{"attemptId":"{id}","round":{round},"sample":0,"accepted":false,"backfilled":false,"what":"{what}","files":[],"predicted":[],"fixed":[],"missed":[],"passed":{passed},"total":{total},"domain":"coding","provenance":{}}}"#,
            provenance(round)
        )
    }

    #[test]
    fn describes_a_session() {
        let summary = describe("s-1795887200131-000003", SESSION).expect("valid session");
        assert_eq!(summary.id, "s-1795887200131-000003");
        assert_eq!(summary.description, "build a tiny app");
        assert_eq!(summary.events, 3);
        assert_eq!(summary.tools, 1);
    }

    #[test]
    fn caps_the_description_at_64_chars() {
        let text = "a".repeat(70);
        let json = format!(r#"{{"events":[{{"event":{{"type":"user","text":"{text}"}}}}]}}"#);
        let description = describe("id", &json).expect("valid session").description;
        assert_eq!(description.chars().count(), 65);
        assert!(description.ends_with('…'));
        assert_eq!(description.chars().filter(|c| *c == 'a').count(), 64);
    }

    #[test]
    fn rejects_bad_json() {
        assert!(describe("id", "not json").is_none());
    }

    #[test]
    fn sim_tail_returns_the_last_attempts_in_order() {
        let sim = format!(
            r#"{{"v":1,"nextId":3,"aliases":{{}},"problems":[
                {{"id":"P1","name":"one","openedRound":1,"attempts":[
                    {},
                    {}
                ]}},
                {{"id":"P2","name":"two","openedRound":1,"attempts":[
                    {}
                ]}}
            ]}}"#,
            attempt("P1:a2", 2, "second fix", 2, 2),
            attempt("P1:a1", 1, "first fix", 1, 2),
            attempt("P2:a1", 1, "other   problem", 0, 1),
        );

        assert_eq!(
            sim_tail(&sim, 2),
            vec![
                "round 1 · other problem · 0/1".to_string(),
                "round 2 · second fix · 2/2".to_string(),
            ]
        );
        assert_eq!(sim_tail(&sim, 10).len(), 3);
        assert!(sim_tail(&sim, 0).is_empty());
    }

    #[test]
    fn sim_tail_reads_a_generic_value() {
        let sim = r#"{"problems":[{"attempts":[
            {"attemptId":"P1:a1","round":1,"what":"only","passed":3,"total":4}
        ]}]}"#;
        assert_eq!(sim_tail(sim, 1), vec!["round 1 · only · 3/4"]);
    }

    #[test]
    fn age_labels_cover_the_boundaries() {
        assert_eq!(age_label(1_000, 1_000), "now");
        assert_eq!(age_label(1_000, 2_000), "now");
        assert_eq!(age_label(59_999, 0), "now");
        assert_eq!(age_label(60_000, 0), "1m ago");
        assert_eq!(age_label(3_600_000 - 1, 0), "59m ago");
        assert_eq!(age_label(3_600_000, 0), "1h ago");
        assert_eq!(age_label(86_400_000 - 1, 0), "23h ago");
        assert_eq!(age_label(86_400_000, 0), "1d ago");
        assert_eq!(age_label(4 * 86_400_000, 0), "4d ago");
    }

    #[test]
    fn short_id_keeps_the_last_eight_chars() {
        assert_eq!(short_id("s-1795887200131-000003"), "1-000003");
        assert_eq!(short_id("short"), "short");
    }
}
