//! `(event log, config) -> Plan`.
//!
//! The plan is a pure function of its inputs. Compaction is not a hidden
//! rewrite: the runtime appends a `Compact` event and the assembler honours it.
//! That keeps history append-only, every summary inspectable, and the prompt
//! prefix stable as new turns arrive.

use std::collections::HashMap;
use std::time::Instant;

use harness_core::{Config, Event, LoggedEvent, Seq};
use harness_schema::{Fate, HarnessDigest, PlanStats, Priority, RunId, Source};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::budget;
use crate::segment::{source_label, Segment};
use crate::token_estimate::{self, count};

/// A valid sentinel so `compile` can exist without inventing a run id. Callers
/// that have a real run use `compile_at`.
const DEFAULT_RUN_ID: &str = "run-0000000000000-000000";

#[derive(Clone, Debug)]
pub struct PlanHead {
    pub run_id: RunId,
    pub turn: u32,
}

impl Default for PlanHead {
    fn default() -> Self {
        Self {
            run_id: RunId::parse(DEFAULT_RUN_ID).expect("sentinel is valid"),
            turn: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub run_id: RunId,
    pub turn: u32,
    pub budget_tokens: u32,
    pub reserve_tokens: u32,
    pub effective_tokens: u32,
    pub used_tokens: u32,
    pub prompt_digest: HarnessDigest,
    pub segments: Vec<Segment>,
    pub stats: PlanStats,
    pub compile_micros: u64,
    /// Exactly what the model receives. Not serialized: the plan records
    /// decisions, the trace records the digest.
    pub prompt: String,
    pub over_budget: bool,
}

impl Serialize for Plan {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PlanWire {
            v: 1,
            run_id: &self.run_id,
            turn: self.turn,
            budget_tokens: self.budget_tokens,
            reserve_tokens: self.reserve_tokens,
            effective_tokens: self.effective_tokens,
            used_tokens: self.used_tokens,
            prompt_digest: &self.prompt_digest,
            segments: self.segments.iter().map(Segment::wire).collect(),
            stats: &self.stats,
            compile_micros: self.compile_micros,
        }
        .serialize(serializer)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlanWire<'a> {
    v: u32,
    run_id: &'a RunId,
    turn: u32,
    budget_tokens: u32,
    reserve_tokens: u32,
    effective_tokens: u32,
    used_tokens: u32,
    prompt_digest: &'a HarnessDigest,
    segments: Vec<harness_schema::Segment>,
    stats: &'a PlanStats,
    compile_micros: u64,
}

pub fn compile(events: &[LoggedEvent], cfg: &Config) -> Plan {
    compile_at(events, cfg, &PlanHead::default())
}

pub fn compile_at(events: &[LoggedEvent], cfg: &Config, head: &PlanHead) -> Plan {
    let started = Instant::now();
    let effective = cfg.effective_budget();
    let mut segs: Vec<Segment> = Vec::with_capacity(events.len() + 8);

    if !cfg.system_prompt.trim().is_empty() {
        segs.push(Segment::new(
            "sys",
            Source::System,
            "system",
            &cfg.system_prompt,
            Priority::Pinned,
        ));
    }
    for rule in &cfg.rules {
        segs.push(Segment::new(
            format!("rules:{}", rule.name),
            Source::Rules,
            format!("rules · {}", rule.name),
            &rule.text,
            Priority::Pinned,
        ));
    }
    if !cfg.task.trim().is_empty() {
        segs.push(Segment::new(
            "task",
            Source::Task,
            "task",
            &cfg.task,
            Priority::Pinned,
        ));
    }

    let by_seq: HashMap<Seq, &LoggedEvent> =
        events.iter().map(|event| (event.seq, event)).collect();

    // Summaries first, in recorded order. A pinned step inside a span
    // invalidates that record: the step and its neighbours return verbatim
    // rather than being silently dropped or duplicated.
    let mut covered: HashMap<Seq, String> = HashMap::new();
    for logged in events {
        let Event::Compact { covers, .. } = &logged.event else {
            continue;
        };
        if covers.iter().any(|seq| cfg.is_pinned(*seq)) {
            continue;
        }
        let id = summary_id(covers);
        for seq in covers {
            covered.insert(*seq, id.clone());
        }
    }

    for logged in events {
        let Event::Compact { covers, summary } = &logged.event else {
            continue;
        };
        let id = summary_id(covers);
        let label = format!("compacted {} steps", covers.len());
        let mut summary_segment = Segment::new(
            id.clone(),
            Source::Summary,
            label,
            summary,
            Priority::Normal,
        );
        if covers.iter().any(|seq| cfg.is_pinned(*seq)) {
            summary_segment.fate = Fate::Dropped {
                reason: "invalidated: a pinned step is inside this span".into(),
            };
            segs.push(summary_segment);
            continue;
        }
        segs.push(summary_segment);
        for seq in covers {
            if let Some(original) = by_seq.get(seq) {
                if let Some(mut segment) = segment_for(original) {
                    segment.seq = Some(*seq);
                    segment.fate = Fate::Summarized { into: id.clone() };
                    segs.push(segment);
                }
            }
        }
    }

    // Live history.
    let newest_scratch = events
        .iter()
        .rev()
        .find(|event| matches!(event.event, Event::Scratchpad { .. }))
        .map(|event| event.seq);

    let mut history: Vec<usize> = Vec::new();
    for logged in events {
        if matches!(logged.event, Event::Compact { .. }) || covered.contains_key(&logged.seq) {
            continue;
        }
        if matches!(logged.event, Event::Scratchpad { .. }) && Some(logged.seq) != newest_scratch {
            continue;
        }
        let Some(mut segment) = segment_for(logged) else {
            continue;
        };
        segment.seq = Some(logged.seq);
        history.push(segs.len());
        segs.push(segment);
    }

    // Recency ladder: newest turns protected, stale tool output cheapest, an
    // unanswered user message pinned.
    let n = history.len();
    let last = events.last();
    let last_is_user = matches!(last.map(|event| &event.event), Some(Event::User { .. }));
    for (index, &segment_index) in history.iter().enumerate() {
        let from_end = n - index;
        let segment = &mut segs[segment_index];
        segment.priority = if last_is_user && segment.seq == last.map(|event| event.seq) {
            Priority::Pinned
        } else if from_end <= cfg.keep_recent.max(1) {
            Priority::Recent
        } else if segment.source == Source::ToolResult {
            Priority::Low
        } else {
            Priority::Normal
        };
    }

    for segment in &mut segs {
        if let Some(seq) = segment.seq {
            if cfg.is_pinned(seq) {
                segment.priority = Priority::Pinned;
            }
        }
    }

    // 1. Truncate oversize tool output before spending any drops on it.
    if cfg.max_tool_tokens > 0 {
        for segment in &mut segs {
            if segment.source == Source::ToolResult && segment.tokens > cfg.max_tool_tokens {
                let original = segment.tokens;
                segment.text = token_estimate::truncate_middle(&segment.text, cfg.max_tool_tokens);
                segment.tokens = count(&segment.text);
                segment.fate = Fate::Truncated {
                    dropped: original.saturating_sub(segment.tokens),
                };
            }
        }
    }

    // 2. Under pressure, stale tool output goes first. Anything else is the
    //    runtime's call via `next_compaction`, never a hidden rewrite.
    while budget::used(&segs) > effective
        && budget::drop_oldest(&mut segs, Priority::Low, "budget: stale tool output")
    {}

    let used_tokens = budget::used(&segs);
    let prompt = render(&segs);
    let stats = stats(events.len(), &segs);

    Plan {
        run_id: head.run_id.clone(),
        turn: head.turn,
        budget_tokens: cfg.budget_tokens,
        reserve_tokens: cfg.reserve_tokens,
        effective_tokens: effective,
        used_tokens,
        prompt_digest: digest_prompt(&prompt),
        segments: segs,
        stats,
        compile_micros: started.elapsed().as_micros() as u64,
        over_budget: used_tokens > effective,
        prompt,
    }
}

fn stats(events: usize, segments: &[Segment]) -> PlanStats {
    PlanStats {
        events: events as u32,
        included: segments.iter().filter(|segment| segment.included()).count() as u32,
        dropped: segments
            .iter()
            .filter(|segment| matches!(segment.fate, Fate::Dropped { .. }))
            .count() as u32,
        truncated: segments
            .iter()
            .filter(|segment| matches!(segment.fate, Fate::Truncated { .. }))
            .count() as u32,
        compacted: segments
            .iter()
            .filter(|segment| matches!(segment.fate, Fate::Summarized { .. }))
            .count() as u32,
    }
}

fn digest_prompt(prompt: &str) -> HarnessDigest {
    let mut hasher = Sha256::new();
    hasher.update(prompt.as_bytes());
    let bytes = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    HarnessDigest::parse(&format!("sha256:{hex}")).expect("digest format")
}

pub fn summary_id(covers: &[Seq]) -> String {
    format!(
        "sum:{}-{}",
        covers.first().copied().unwrap_or(0),
        covers.last().copied().unwrap_or(0)
    )
}

fn segment_for(logged: &LoggedEvent) -> Option<Segment> {
    let seq = logged.seq;
    Some(match &logged.event {
        Event::User { text } => Segment::new(
            format!("ev:{seq}"),
            Source::User,
            "user",
            text,
            Priority::Normal,
        ),
        Event::Assistant { text } => Segment::new(
            format!("ev:{seq}"),
            Source::Assistant,
            "assistant",
            text,
            Priority::Normal,
        ),
        Event::ToolCall { name, input } => Segment::new(
            format!("ev:{seq}"),
            Source::ToolCall,
            format!("call · {name}"),
            input,
            Priority::Normal,
        ),
        Event::ToolResult { name, text } => Segment::new(
            format!("ev:{seq}"),
            Source::ToolResult,
            format!("result · {name}"),
            text,
            Priority::Normal,
        ),
        Event::Scratchpad { text } => Segment::new(
            format!("ev:{seq}"),
            Source::Scratchpad,
            "scratchpad",
            text,
            Priority::Recent,
        ),
        Event::Memo { text, tags } => {
            let label = if tags.is_empty() {
                "memory".to_string()
            } else {
                format!("memory · {}", tags.join(", "))
            };
            Segment::new(
                format!("ev:{seq}"),
                Source::Memo,
                label,
                text,
                Priority::Normal,
            )
        }
        Event::Compact { .. } => return None,
    })
}

fn render(segments: &[Segment]) -> String {
    let mut out = String::new();
    for segment in segments.iter().filter(|segment| segment.included()) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("--- ");
        out.push_str(&segment.label);
        out.push_str(" ---\n");
        out.push_str(&segment.text);
    }
    out
}

/// First line, whitespace-collapsed, for compaction summaries.
pub fn first_line(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()));
    let mut last_was_space = false;
    for c in text.chars() {
        let c = if c.is_whitespace() { ' ' } else { c };
        if c == ' ' {
            if last_was_space {
                continue;
            }
            last_was_space = true;
        } else {
            last_was_space = false;
        }
        if c == '.' && out.chars().count() > 40 {
            break;
        }
        if out.chars().count() >= max_chars {
            break;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// Helper for tests and diagnostics: the rendered label of an included segment.
pub fn label_of(segment: &Segment) -> String {
    format!("{} ({})", segment.label, source_label(segment.source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::NamedText;
    use harness_schema::{schema_document, validate};

    fn ev(seq: u64, event: Event) -> LoggedEvent {
        LoggedEvent { seq, at: 0, event }
    }

    fn base_cfg() -> Config {
        Config {
            system_prompt: "SYSTEM RULES".into(),
            task: "TASK BRIEF".into(),
            rules: vec![NamedText {
                name: "AGENTS.md".into(),
                text: "RULES BODY".into(),
            }],
            budget_tokens: 10_000,
            reserve_tokens: 0,
            keep_recent: 2,
            ..Config::default()
        }
    }

    fn conversation(turns: usize) -> Vec<LoggedEvent> {
        let mut out = Vec::new();
        let mut seq = 1;
        for i in 0..turns {
            out.push(ev(
                seq,
                Event::User {
                    text: format!("question {i}: {}", "detail ".repeat(20)),
                },
            ));
            seq += 1;
            out.push(ev(
                seq,
                Event::Assistant {
                    text: format!("answer {i}: {}", "analysis ".repeat(30)),
                },
            ));
            seq += 1;
            out.push(ev(
                seq,
                Event::ToolResult {
                    name: "cargo test".into(),
                    text: format!("log line {i} {}\n", "ok ".repeat(80)),
                },
            ));
            seq += 1;
        }
        out
    }

    fn settle(mut events: Vec<LoggedEvent>, cfg: &Config) -> (Vec<LoggedEvent>, Plan) {
        let mut plan = compile(&events, cfg);
        for _ in 0..64 {
            if plan.used_tokens <= plan.effective_tokens {
                break;
            }
            let Some(event) = crate::compaction::next_compaction(&events, cfg) else {
                break;
            };
            let seq = events.last().map(|event| event.seq + 1).unwrap_or(1);
            events.push(LoggedEvent { seq, at: 0, event });
            plan = compile(&events, cfg);
        }
        (events, plan)
    }

    #[test]
    fn compile_is_deterministic_and_digested() {
        let events = conversation(6);
        let a = compile(&events, &base_cfg());
        let b = compile(&events, &base_cfg());
        assert_eq!(a.prompt_digest, b.prompt_digest);
        assert_eq!(a.prompt, b.prompt);
        assert_eq!(a.used_tokens, b.used_tokens);
        assert!(a.prompt_digest.as_str().starts_with("sha256:"));
    }

    #[test]
    fn digest_tracks_content() {
        let cfg = base_cfg();
        let mut events = conversation(3);
        let before = compile(&events, &cfg).prompt_digest;
        if let Event::Assistant { text } = &mut events[1].event {
            text.push_str(" changed");
        }
        assert_ne!(before, compile(&events, &cfg).prompt_digest);
    }

    #[test]
    fn pinned_content_is_never_lost() {
        let mut cfg = base_cfg();
        cfg.system_prompt = "S".repeat(400);
        cfg.budget_tokens = 10;
        let plan = compile(&conversation(4), &cfg);
        assert!(plan.over_budget);
        for segment in plan
            .segments
            .iter()
            .filter(|segment| segment.priority == Priority::Pinned)
        {
            assert!(
                segment.included(),
                "{} was {:?}",
                segment.label,
                segment.fate
            );
        }
    }

    #[test]
    fn oversize_tool_output_is_truncated_but_keeps_ends() {
        let mut cfg = base_cfg();
        cfg.max_tool_tokens = 120;
        let text = format!("START{}END", "y".repeat(30_000));
        let events = vec![ev(
            1,
            Event::ToolResult {
                name: "cat".into(),
                text: text.clone(),
            },
        )];
        let plan = compile(&events, &cfg);
        let segment = plan
            .segments
            .iter()
            .find(|segment| segment.source == Source::ToolResult)
            .expect("tool result segment");
        assert!(matches!(segment.fate, Fate::Truncated { .. }));
        assert!(segment.tokens <= 120);
        assert!(segment.original_tokens > 1000);
        assert!(segment.text.starts_with("START"));
        assert!(segment.text.ends_with("END"));
        assert!(segment.included());
    }

    #[test]
    fn recorded_compaction_fits_and_is_visible() {
        let mut cfg = base_cfg();
        cfg.budget_tokens = 1400;
        cfg.summarize_batch = 4;
        cfg.summary_max_tokens = 120;
        let (events, plan) = settle(conversation(14), &cfg);

        assert!(events
            .iter()
            .any(|event| matches!(event.event, Event::Compact { .. })));
        assert!(plan.stats.compacted >= 4, "{:?}", plan.stats);
        assert!(plan.used_tokens <= plan.effective_tokens);
        assert!(!plan.over_budget);
        assert!(crate::compaction::next_compaction(&events, &cfg).is_none());

        for segment in &plan.segments {
            if let Fate::Summarized { into } = &segment.fate {
                assert!(
                    plan.segments
                        .iter()
                        .any(|candidate| &candidate.id == into && candidate.included()),
                    "summary {into} missing"
                );
            }
        }
    }

    #[test]
    fn a_new_turn_does_not_unsummarize_history() {
        let mut cfg = base_cfg();
        cfg.budget_tokens = 900;
        cfg.summarize_batch = 4;
        cfg.summary_max_tokens = 120;
        let (mut events, plan) = settle(conversation(10), &cfg);
        let summarized: Vec<String> = plan
            .segments
            .iter()
            .filter(|segment| matches!(segment.fate, Fate::Summarized { .. }))
            .map(|segment| segment.id.clone())
            .collect();
        assert!(!summarized.is_empty());

        let seq = events.last().unwrap().seq + 1;
        events.push(ev(
            seq,
            Event::User {
                text: "one more question".into(),
            },
        ));
        let after = compile(&events, &cfg);
        for id in summarized {
            let segment = after
                .segments
                .iter()
                .find(|segment| segment.id == id)
                .expect("kept");
            assert!(
                matches!(segment.fate, Fate::Summarized { .. }),
                "{id} was resurrected: {:?}",
                segment.fate
            );
        }
    }

    #[test]
    fn newest_user_message_survives_compaction() {
        let mut cfg = base_cfg();
        cfg.budget_tokens = 900;
        let mut events = conversation(10);
        events.push(ev(
            999,
            Event::User {
                text: "LATEST INSTRUCTION".into(),
            },
        ));
        let plan = compile(&events, &cfg);
        assert!(plan.prompt.contains("LATEST INSTRUCTION"));
        let segment = plan
            .segments
            .iter()
            .find(|segment| segment.text == "LATEST INSTRUCTION")
            .expect("segment exists");
        assert_eq!(segment.priority, Priority::Pinned);
        assert!(segment.included());
    }

    #[test]
    fn order_is_system_task_history() {
        let plan = compile(&conversation(3), &base_cfg());
        let system = plan.prompt.find("SYSTEM RULES").unwrap();
        let task = plan.prompt.find("TASK BRIEF").unwrap();
        let first = plan.prompt.find("question 0").unwrap();
        assert!(system < task && task < first);
    }

    #[test]
    fn serialized_plan_validates_against_the_schema() {
        let plan = compile(&conversation(2), &base_cfg());
        let encoded = serde_json::to_value(&plan).expect("plan serializes");
        let schema = schema_document::document("harness/context-plan.schema.json").unwrap();
        validate(&schema, &encoded).unwrap_or_else(|errors| panic!("{errors:?}\n{encoded}"));
        assert!(
            encoded.get("prompt").is_none(),
            "prompt bytes stay off the wire"
        );
        assert!(encoded["segments"].as_array().unwrap()[0]
            .get("text")
            .is_none());
    }
}
