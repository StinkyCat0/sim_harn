//! Context assembly: `(event log, config) -> Plan`.
//!
//! The plan is a pure function of its inputs. Compaction is not a hidden
//! rewriting pass: the runtime appends a `Compact` record to the log and the
//! assembler honours it. That keeps history append-only, makes every summary
//! inspectable, and keeps the assembled prefix stable as new turns arrive
//! (important for prompt caching and for not confusing the operator).

use std::collections::HashMap;
use std::time::Instant;

use harness_core::{Config, Event, LoggedEvent, Seq};
use serde::Serialize;

pub mod token;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    System,
    Rules,
    Task,
    Memo,
    Scratchpad,
    User,
    Assistant,
    ToolCall,
    ToolResult,
    Summary,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::System => "system",
            Source::Rules => "rules",
            Source::Task => "task",
            Source::Memo => "memory",
            Source::Scratchpad => "scratchpad",
            Source::User => "user",
            Source::Assistant => "assistant",
            Source::ToolCall => "tool call",
            Source::ToolResult => "tool result",
            Source::Summary => "compacted",
        }
    }
}

/// Lower is stickier. Drops happen from the end of this ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Never truncated, summarized, or dropped. If this exceeds the budget the
    /// plan reports `over_budget` instead of silently losing it.
    Pinned,
    /// Newest history. Immune to compaction.
    Recent,
    /// Older history. The only thing compaction may summarize.
    Normal,
    /// Stale tool output. First to go.
    Low,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum Fate {
    Included,
    /// Included, but a single oversize segment was cut down head+tail.
    Truncated { dropped: u32 },
    Dropped { reason: String },
    /// Replaced by a recorded summary; the original text stays visible here.
    Summarized { into: String },
}

impl Fate {
    pub fn included(&self) -> bool {
        matches!(self, Fate::Included | Fate::Truncated { .. })
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub id: String,
    pub seq: Option<Seq>,
    pub source: Source,
    pub label: String,
    pub text: String,
    pub tokens: u32,
    /// Tokens before head/tail truncation, for "6104 → 1200" display.
    pub original_tokens: u32,
    pub priority: Priority,
    pub fate: Fate,
}

impl Segment {
    fn new(
        id: impl Into<String>,
        source: Source,
        label: impl Into<String>,
        text: &str,
        priority: Priority,
    ) -> Self {
        let tokens = token::count(text);
        Self {
            id: id.into(),
            seq: None,
            source,
            label: label.into(),
            text: text.to_string(),
            tokens,
            original_tokens: tokens,
            priority,
            fate: Fate::Included,
        }
    }

    fn included(&self) -> bool {
        self.fate.included()
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub events: usize,
    pub included: usize,
    pub dropped: usize,
    pub truncated: usize,
    pub compacted: usize,
    pub summaries: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// Seq of the newest event this plan was built from.
    pub seq: Seq,
    pub budget: u32,
    pub reserve: u32,
    pub effective: u32,
    pub used: u32,
    pub over_budget: bool,
    /// Content hash over included segments, in order.
    pub fingerprint: String,
    pub segments: Vec<Segment>,
    /// Exactly what the model receives.
    pub prompt: String,
    pub stats: Stats,
    pub compile_us: u64,
}

pub fn compile(events: &[LoggedEvent], cfg: &Config) -> Plan {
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

    let by_seq: HashMap<Seq, &LoggedEvent> = events.iter().map(|e| (e.seq, e)).collect();

    // Summaries first, in the order they were recorded. A pinned step inside a
    // span invalidates that record: the step and its neighbours return verbatim
    // rather than being silently dropped or duplicated.
    let mut covered: HashMap<Seq, String> = HashMap::new();
    for logged in events {
        let Event::Compact { covers, .. } = &logged.event else {
            continue;
        };
        if covers.iter().any(|s| cfg.is_pinned(*s)) {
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
        let mut sum = Segment::new(id.clone(), Source::Summary, label, summary, Priority::Normal);
        if covers.iter().any(|s| cfg.is_pinned(*s)) {
            sum.fate = Fate::Dropped {
                reason: "invalidated: a pinned step is inside this span".into(),
            };
            segs.push(sum);
            continue;
        }
        segs.push(sum);
        for seq in covers {
            if let Some(original) = by_seq.get(seq) {
                if let Some(mut seg) = segment_for(original) {
                    seg.seq = Some(*seq);
                    seg.fate = Fate::Summarized { into: id.clone() };
                    segs.push(seg);
                }
            }
        }
    }

    // Live history.
    let newest_scratch = events
        .iter()
        .rev()
        .find(|e| matches!(e.event, Event::Scratchpad { .. }))
        .map(|e| e.seq);

    let mut history: Vec<usize> = Vec::new();
    for logged in events {
        if matches!(logged.event, Event::Compact { .. }) || covered.contains_key(&logged.seq) {
            continue;
        }
        // Dead state: only the newest checklist is context.
        if matches!(logged.event, Event::Scratchpad { .. }) && Some(logged.seq) != newest_scratch {
            continue;
        }
        let Some(mut seg) = segment_for(logged) else {
            continue;
        };
        seg.seq = Some(logged.seq);
        history.push(segs.len());
        segs.push(seg);
    }

    // Recency ladder: the newest turns are protected, stale tool output is the
    // cheapest thing to cut, and an unanswered user message is pinned.
    let n = history.len();
    let last = events.last();
    let last_is_user = matches!(last.map(|e| &e.event), Some(Event::User { .. }));
    for (k, &i) in history.iter().enumerate() {
        let from_end = n - k;
        let seg = &mut segs[i];
        seg.priority = if last_is_user && seg.seq == last.map(|e| e.seq) {
            Priority::Pinned
        } else if from_end <= cfg.keep_recent.max(1) {
            Priority::Recent
        } else if seg.source == Source::ToolResult {
            Priority::Low
        } else {
            Priority::Normal
        };
    }

    for seg in &mut segs {
        if let Some(seq) = seg.seq {
            if cfg.is_pinned(seq) {
                seg.priority = Priority::Pinned;
            }
        }
    }

    // 1. Truncate oversize tool output before spending any drops on it.
    if cfg.max_tool_tokens > 0 {
        for seg in &mut segs {
            if seg.source == Source::ToolResult && seg.tokens > cfg.max_tool_tokens {
                let original = seg.tokens;
                seg.text = token::truncate_middle(&seg.text, cfg.max_tool_tokens);
                seg.tokens = token::count(&seg.text);
                seg.fate = Fate::Truncated {
                    dropped: original.saturating_sub(seg.tokens),
                };
            }
        }
    }

    // 2. Under pressure, stale tool output goes first. Anything else is the
    //    runtime's call via `next_compaction`, never a hidden rewrite.
    while used(&segs) > effective
        && drop_oldest(&mut segs, Priority::Low, "budget: stale tool output")
    {}

    let used_tokens = used(&segs);
    let prompt = render(&segs);
    let stats = Stats {
        events: events.len(),
        included: segs.iter().filter(|s| s.included()).count(),
        dropped: segs
            .iter()
            .filter(|s| matches!(s.fate, Fate::Dropped { .. }))
            .count(),
        truncated: segs
            .iter()
            .filter(|s| matches!(s.fate, Fate::Truncated { .. }))
            .count(),
        compacted: segs
            .iter()
            .filter(|s| matches!(s.fate, Fate::Summarized { .. }))
            .count(),
        summaries: segs
            .iter()
            .filter(|s| s.included() && s.source == Source::Summary)
            .count(),
    };

    Plan {
        seq: events.last().map(|e| e.seq).unwrap_or(0),
        budget: cfg.budget_tokens,
        reserve: cfg.reserve_tokens,
        effective,
        used: used_tokens,
        over_budget: used_tokens > effective,
        fingerprint: fingerprint(&segs),
        segments: segs,
        prompt,
        stats,
        compile_us: started.elapsed().as_micros() as u64,
    }
}

/// Propose the next compaction record, or `None` when nothing useful is left.
///
/// Only live, unpinned, normal-priority history is eligible. The runtime
/// appends the returned event and recompiles; `compile` itself never invents
/// summaries. Deterministic: same log and config, same proposal.
pub fn next_compaction(events: &[LoggedEvent], cfg: &Config) -> Option<Event> {
    let plan = compile(events, cfg);
    if plan.used <= plan.effective {
        return None;
    }

    let batch = cfg.summarize_batch.max(2);
    let mut covers: Vec<Seq> = Vec::with_capacity(batch);
    let mut lines = String::new();
    let mut tokens = 0u32;
    for seg in &plan.segments {
        if !seg.included() || seg.priority != Priority::Normal {
            continue;
        }
        if matches!(seg.source, Source::Summary | Source::Scratchpad) {
            continue;
        }
        let Some(seq) = seg.seq else {
            continue;
        };
        covers.push(seq);
        tokens += seg.tokens;
        lines.push_str("- ");
        lines.push_str(seg.source.label());
        lines.push_str(": ");
        lines.push_str(&first_line(&seg.text, 170));
        lines.push('\n');
        if covers.len() >= batch {
            break;
        }
    }

    if covers.is_empty() || tokens <= cfg.summary_max_tokens + 40 {
        return None;
    }

    let trimmed = lines.trim_end();
    let capped = token::prefix_fit(trimmed, cfg.summary_max_tokens.saturating_sub(6));
    let summary = if capped.len() == trimmed.len() {
        format!("{trimmed}\n")
    } else {
        format!("{}\n…", capped.trim_end())
    };
    Some(Event::Compact { covers, summary })
}

fn summary_id(covers: &[Seq]) -> String {
    format!(
        "sum:{}-{}",
        covers.first().copied().unwrap_or(0),
        covers.last().copied().unwrap_or(0)
    )
}

fn segment_for(logged: &LoggedEvent) -> Option<Segment> {
    let seq = logged.seq;
    Some(match &logged.event {
        Event::User { text } => {
            Segment::new(format!("ev:{seq}"), Source::User, "user", text, Priority::Normal)
        }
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
            Segment::new(format!("ev:{seq}"), Source::Memo, label, text, Priority::Normal)
        }
        Event::Compact { .. } => return None,
    })
}

fn used(segs: &[Segment]) -> u32 {
    segs.iter().filter(|s| s.included()).map(|s| s.tokens).sum()
}

fn drop_oldest(segs: &mut [Segment], priority: Priority, reason: &str) -> bool {
    for seg in segs.iter_mut() {
        if seg.included() && seg.priority == priority {
            seg.fate = Fate::Dropped {
                reason: reason.to_string(),
            };
            return true;
        }
    }
    false
}

fn first_line(text: &str, max_chars: usize) -> String {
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

fn render(segs: &[Segment]) -> String {
    let mut out = String::new();
    for seg in segs.iter().filter(|s| s.included()) {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("--- ");
        out.push_str(&seg.label);
        out.push_str(" ---\n");
        out.push_str(&seg.text);
    }
    out
}

fn fingerprint(segs: &[Segment]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fn mix(h: &mut u64, byte: u8) {
        *h ^= byte as u64;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for seg in segs.iter().filter(|s| s.included()) {
        for b in seg.source.label().bytes() {
            mix(&mut h, b);
        }
        mix(&mut h, 0x1f);
        for b in seg.text.as_bytes() {
            mix(&mut h, *b);
        }
        mix(&mut h, 0x1e);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::NamedText;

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

    /// What the runtime does: append compaction records until the plan fits.
    fn settle(mut events: Vec<LoggedEvent>, cfg: &Config) -> (Vec<LoggedEvent>, Plan) {
        let mut plan = compile(&events, cfg);
        for _ in 0..64 {
            if plan.used <= plan.effective {
                break;
            }
            let Some(event) = next_compaction(&events, cfg) else {
                break;
            };
            let seq = events.last().map(|e| e.seq + 1).unwrap_or(1);
            events.push(LoggedEvent { seq, at: 0, event });
            plan = compile(&events, cfg);
        }
        (events, plan)
    }

    #[test]
    fn compile_is_deterministic() {
        let events = conversation(6);
        let a = compile(&events, &base_cfg());
        let b = compile(&events, &base_cfg());
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.prompt, b.prompt);
        assert_eq!(a.used, b.used);
    }

    #[test]
    fn fingerprint_tracks_content() {
        let cfg = base_cfg();
        let mut events = conversation(3);
        let before = compile(&events, &cfg).fingerprint;
        if let Event::Assistant { text } = &mut events[1].event {
            text.push_str(" changed");
        }
        assert_ne!(before, compile(&events, &cfg).fingerprint);
    }

    #[test]
    fn pinned_content_is_never_lost() {
        let mut cfg = base_cfg();
        cfg.system_prompt = "S".repeat(400);
        cfg.budget_tokens = 10;
        let plan = compile(&conversation(4), &cfg);
        assert!(plan.over_budget, "pinned floor exceeds budget");
        for seg in plan.segments.iter().filter(|s| s.priority == Priority::Pinned) {
            assert!(seg.included(), "{} was {:?}", seg.label, seg.fate);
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
        let seg = plan
            .segments
            .iter()
            .find(|s| s.source == Source::ToolResult)
            .expect("tool result segment");
        assert!(matches!(seg.fate, Fate::Truncated { .. }));
        assert!(seg.tokens <= 120);
        assert!(seg.original_tokens > 1000);
        assert!(seg.text.starts_with("START"));
        assert!(seg.text.ends_with("END"));
        assert!(seg.included());
    }

    #[test]
    fn recorded_compaction_fits_and_is_visible() {
        let mut cfg = base_cfg();
        cfg.budget_tokens = 1400;
        cfg.summarize_batch = 4;
        cfg.summary_max_tokens = 120;
        let (events, plan) = settle(conversation(14), &cfg);

        assert!(events.iter().any(|e| matches!(e.event, Event::Compact { .. })));
        assert!(plan.stats.compacted >= 4, "{:?}", plan.stats);
        assert!(plan.stats.summaries >= 1);
        assert!(plan.used <= plan.effective, "{} > {}", plan.used, plan.effective);
        assert!(!plan.over_budget);
        assert!(next_compaction(&events, &cfg).is_none(), "settled plan still proposes work");

        for seg in &plan.segments {
            if let Fate::Summarized { into } = &seg.fate {
                assert!(
                    plan.segments.iter().any(|s| &s.id == into && s.included()),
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
            .filter(|s| matches!(s.fate, Fate::Summarized { .. }))
            .map(|s| s.id.clone())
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
            let seg = after.segments.iter().find(|s| s.id == id).expect("kept");
            assert!(
                matches!(seg.fate, Fate::Summarized { .. }),
                "{id} was resurrected: {:?}",
                seg.fate
            );
        }
    }

    #[test]
    fn pinning_inside_a_summary_invalidates_it() {
        let mut cfg = base_cfg();
        cfg.budget_tokens = 900;
        cfg.summarize_batch = 4;
        cfg.summary_max_tokens = 120;
        let (events, plan) = settle(conversation(10), &cfg);
        let target = plan
            .segments
            .iter()
            .find_map(|s| match s.fate {
                Fate::Summarized { .. } => s.seq,
                _ => None,
            })
            .expect("a summarized event");

        cfg.pins.push(target);
        cfg.pins.sort_unstable();
        let pinned = compile(&events, &cfg);
        let seg = pinned
            .segments
            .iter()
            .find(|s| s.seq == Some(target))
            .expect("segment");
        assert!(seg.included(), "pinned step must return verbatim");
        assert_eq!(seg.priority, Priority::Pinned);
        assert!(pinned
            .segments
            .iter()
            .any(|s| s.source == Source::Summary
                && matches!(s.fate, Fate::Dropped { .. })));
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
        let seg = plan
            .segments
            .iter()
            .find(|s| s.text == "LATEST INSTRUCTION")
            .expect("segment exists");
        assert_eq!(seg.priority, Priority::Pinned);
        assert!(seg.included());
    }

    #[test]
    fn order_is_system_task_history() {
        let plan = compile(&conversation(3), &base_cfg());
        let sys = plan.prompt.find("SYSTEM RULES").unwrap();
        let task = plan.prompt.find("TASK BRIEF").unwrap();
        let first = plan.prompt.find("question 0").unwrap();
        assert!(sys < task && task < first);
    }

    #[test]
    fn dropped_segments_carry_a_reason() {
        let mut cfg = base_cfg();
        cfg.budget_tokens = 800;
        cfg.max_tool_tokens = 4000;
        let plan = compile(&conversation(12), &cfg);
        let dropped: Vec<_> = plan
            .segments
            .iter()
            .filter_map(|s| match &s.fate {
                Fate::Dropped { reason } => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        assert!(!dropped.is_empty());
        assert!(dropped.iter().all(|r| !r.is_empty()));
    }
}
