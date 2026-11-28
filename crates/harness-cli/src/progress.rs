//! Live progress for long model runs (`improve`, model `eval`): a line per
//! finished case and around the proposer call, so minutes of agent sessions
//! never look frozen. On a terminal the running case shows until it finishes;
//! piped output gets only the finished lines.

use std::io::{IsTerminal, Write as _};
use std::time::Instant;

use harness_eval::CaseEvent;
use harness_schema::CaseResult;
use harness_sim::{Candidate, ProposeContext, Proposer, ProposerError};

use crate::rich::{Palette, Rich, Tone};

pub struct Progress {
    palette: Palette,
    /// Stdout is a terminal: the running case can be shown and overwritten.
    live: bool,
}

impl Progress {
    pub fn stdout() -> Self {
        Self {
            palette: Palette::stdout(),
            live: std::io::stdout().is_terminal(),
        }
    }

    pub fn line(&self, rich: &Rich) {
        println!("{}", rich.ansi(&self.palette));
    }

    /// Observer for `harness_eval::run_split_observed`.
    pub fn case(&self, event: CaseEvent<'_>) {
        match event {
            CaseEvent::Started { index, total, id } => {
                if self.live {
                    let mut out = counter(index, total);
                    out.push(Tone::Id, id.as_str())
                        .push(Tone::Dim, "  running…");
                    print!("{}", out.ansi(&self.palette));
                    let _ = std::io::stdout().flush();
                }
            }
            CaseEvent::Finished {
                index,
                total,
                result,
            } => {
                if self.live {
                    print!("\r\x1b[2K");
                }
                self.line(&case_line(index, total, result));
            }
        }
    }
}

/// `  [2/6] `
fn counter(index: usize, total: usize) -> Rich {
    let mut out = Rich::default();
    out.push(Tone::Dim, format!("  [{}/{total}] ", index + 1));
    out
}

/// `  [2/6] case_id  ✗ 18s · 8 turns · max turns · failed completed`
fn case_line(index: usize, total: usize, result: &CaseResult) -> Rich {
    let mut out = counter(index, total);
    out.push(Tone::Id, result.id.as_str())
        .push(Tone::Plain, "  ");
    if result.passed {
        out.push(Tone::Good, "✓");
    } else {
        out.push(Tone::Bad, "✗");
    }
    out.push(
        Tone::Dim,
        format!(
            " {:.0}s · {} turn{}",
            result.duration_ms as f64 / 1000.0,
            result.turns,
            if result.turns == 1 { "" } else { "s" }
        ),
    );
    if result.status != "completed" {
        out.sep().push(Tone::Warn, result.status.replace('_', " "));
    }
    let failed: Vec<&str> = result
        .checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| check.id.as_str())
        .collect();
    if !failed.is_empty() {
        out.sep()
            .push(Tone::Bad, format!("failed {}", failed.join(", ")));
    }
    out
}

/// Wraps a proposer to announce the call, which is the longest quiet stretch
/// of a round, and to list the candidates that came back.
pub struct ProgressProposer<'a, P> {
    pub inner: P,
    pub progress: &'a Progress,
}

impl<P: Proposer> Proposer for ProgressProposer<'_, P> {
    fn propose(&self, context: &ProposeContext<'_>) -> Result<Vec<Candidate>, ProposerError> {
        let mut out = Rich::default();
        out.push(
            Tone::Dim,
            format!("  asking the proposer for up to {} candidates…", context.k),
        );
        self.progress.line(&out);
        let started = Instant::now();
        let candidates = self.inner.propose(context)?;
        let shown = candidates.len().min(context.k);
        let mut out = Rich::default();
        out.push(
            Tone::Dim,
            format!(
                "  proposer replied in {:.0}s with {shown} candidate(s)",
                started.elapsed().as_secs_f64()
            ),
        );
        for (index, candidate) in candidates.iter().take(context.k).enumerate() {
            let files: Vec<&str> = candidate
                .diffs
                .iter()
                .map(|edit| edit.path.as_str())
                .collect();
            out.newline()
                .push(Tone::Dim, format!("    #{index} "))
                .push(Tone::Plain, &candidate.new_problem_name)
                .sep()
                .push(Tone::Code, files.join(", "));
            if !candidate.predicted_fixes.is_empty() {
                let fixes: Vec<&str> = candidate
                    .predicted_fixes
                    .iter()
                    .map(|case| case.as_str())
                    .collect();
                out.sep()
                    .push(Tone::Dim, "predicts ")
                    .push(Tone::Id, fixes.join(", "));
            }
        }
        self.progress.line(&out);
        Ok(candidates)
    }
}
