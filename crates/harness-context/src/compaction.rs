//! Compaction proposals.
//!
//! `compile` never invents a summary. When the plan is over budget, the
//! runtime asks for the next `Compact` event, appends it, and recompiles. Same
//! log and config produce the same proposal, and the summary is visible in the
//! trace before it is used.

use harness_core::{Config, Event, LoggedEvent, Seq};
use harness_schema::{Priority, Source};

use crate::plan_compile::{compile, first_line};
use crate::segment::source_label;
use crate::token_estimate;

pub fn next_compaction(events: &[LoggedEvent], cfg: &Config) -> Option<Event> {
    let plan = compile(events, cfg);
    if plan.used_tokens <= plan.effective_tokens {
        return None;
    }

    let batch = cfg.summarize_batch.max(2);
    let mut covers: Vec<Seq> = Vec::with_capacity(batch);
    let mut lines = String::new();
    let mut tokens = 0u32;
    for segment in &plan.segments {
        if !segment.included() || segment.priority != Priority::Normal {
            continue;
        }
        if matches!(segment.source, Source::Summary | Source::Scratchpad) {
            continue;
        }
        let Some(seq) = segment.seq else {
            continue;
        };
        covers.push(seq);
        tokens += segment.tokens;
        lines.push_str("- ");
        lines.push_str(source_label(segment.source));
        lines.push_str(": ");
        lines.push_str(&first_line(&segment.text, 170));
        lines.push('\n');
        if covers.len() >= batch {
            break;
        }
    }

    if covers.is_empty() || tokens <= cfg.summary_max_tokens + 40 {
        return None;
    }

    let trimmed = lines.trim_end();
    let capped = token_estimate::prefix_fit(trimmed, cfg.summary_max_tokens.saturating_sub(6));
    let summary = if capped.len() == trimmed.len() {
        format!("{trimmed}\n")
    } else {
        format!("{}\n…", capped.trim_end())
    };
    Some(Event::Compact { covers, summary })
}
