//! `sim_harn chat`: full-screen on a terminal, a plain line REPL when stdin or
//! stdout is piped. Slash commands and turn summaries are shared by both.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use harness_daemon::{ChatError, ChatOutcome};

use harness_schema::ids::CaseId;
use harness_schema::SimRecord;

use crate::rich::{ratio_tone, Palette, Rich, Tone};
use crate::{chat_tui, cwd, flag, RUN_FAILED};

/// Newest entries kept in `<root>/.sim_harn/chat_history`.
const HISTORY_CAP: usize = 500;

/// Input history persisted at `<root>/.sim_harn/chat_history`.
pub struct History {
    path: PathBuf,
    entries: Vec<String>,
}

impl History {
    /// One entry per line; blank lines are skipped and only the newest
    /// `HISTORY_CAP` are kept. A missing or unreadable file is an empty history.
    pub fn load(root: &Path) -> Self {
        let path = root.join(".sim_harn").join("chat_history");
        let mut entries: Vec<String> = std::fs::read_to_string(&path)
            .map(|text| {
                text.lines()
                    .filter(|line| !line.trim().is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if entries.len() > HISTORY_CAP {
            entries.drain(..entries.len() - HISTORY_CAP);
        }
        Self { path, entries }
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Resolve `!!`/`!N` (Err(message) when the entry is missing); any other
    /// input is appended and persisted. Inputs starting with `!` are never
    /// appended. Returns the text to run.
    pub fn expand(&mut self, raw: &str) -> Result<String, String> {
        if raw == "!!" {
            return self
                .entries
                .last()
                .cloned()
                .ok_or_else(|| "no previous input".to_string());
        }
        if let Some(index) = raw
            .strip_prefix('!')
            .and_then(|value| value.parse::<usize>().ok())
        {
            return index
                .checked_sub(1)
                .and_then(|index| self.entries.get(index))
                .cloned()
                .ok_or_else(|| format!("history entry {index} does not exist"));
        }
        if !raw.starts_with('!') {
            self.entries.push(raw.to_string());
            if self.entries.len() > HISTORY_CAP {
                self.entries.drain(..self.entries.len() - HISTORY_CAP);
            }
            self.save();
        }
        Ok(raw.to_string())
    }

    /// Best effort: a history that cannot be written must not break chat.
    fn save(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut text = self.entries.join("\n");
        text.push('\n');
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let Ok(mut file) = options.open(&self.path) else {
            return;
        };
        if file.write_all(text.as_bytes()).is_ok() {
            // `mode` only applies on creation; tighten a pre-existing file too.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}

/// Front-end state both REPLs carry between turns.
pub struct ChatState {
    pub session: Option<String>,
    /// Files the last turn changed; `/undo` and `/new` clear it.
    pub last_files: Vec<String>,
    pub history: History,
}

impl ChatState {
    pub fn new(root: &Path, session: Option<String>) -> Self {
        Self {
            session,
            last_files: Vec::new(),
            history: History::load(root),
        }
    }
}

/// One slash command as listed by `/help` and offered by autocomplete.
pub struct CommandSpec {
    /// Including the slash, e.g. "/sim".
    pub name: &'static str,
    /// Usage hint for args, e.g. "[id]", or "" when none.
    pub args: &'static str,
    /// One-line description.
    pub about: &'static str,
    /// True when the optional argument is a SIM ledger id.
    pub takes_sim_id: bool,
}

/// Every slash command, in display order. `/quit` is an unlisted alias of `/exit`.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/help",
        args: "",
        about: "show commands",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/new",
        args: "",
        about: "start a fresh session",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/session",
        args: "",
        about: "show the current session id",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/model",
        args: "",
        about: "show provider, model, endpoint",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/sim",
        args: "[id]",
        about: "SIM ledger overview",
        takes_sim_id: true,
    },
    CommandSpec {
        name: "/sim-attempts",
        args: "[id]",
        about: "every attempt with predicted/fixed/missed and provenance",
        takes_sim_id: true,
    },
    CommandSpec {
        name: "/sim-list",
        args: "",
        about: "list SIM ledgers on disk",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/history",
        args: "",
        about: "show recent inputs (`!!`, `!N` repeat them)",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/approve",
        args: "<prefix>",
        about: "grant a tool or command prefix for this session",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/undo",
        args: "",
        about: "restore the snapshot taken before the last turn",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/files",
        args: "",
        about: "files the last turn changed",
        takes_sim_id: false,
    },
    CommandSpec {
        name: "/exit",
        args: "",
        about: "leave chat",
        takes_sim_id: false,
    },
];

/// `/help` text generated from `COMMANDS`.
fn help_text() -> Rich {
    let usage = |spec: &CommandSpec| {
        if spec.args.is_empty() {
            spec.name.len()
        } else {
            spec.name.len() + 1 + spec.args.len()
        }
    };
    let column = COMMANDS.iter().map(usage).max().unwrap_or(0);
    let mut out = Rich::default();
    out.push(Tone::Heading, "commands:");
    for spec in COMMANDS {
        out.newline()
            .push(Tone::Plain, "  ")
            .push(Tone::Accent, spec.name);
        if !spec.args.is_empty() {
            out.push(Tone::Plain, " ").push(Tone::Dim, spec.args);
        }
        out.push(Tone::Plain, " ".repeat(column - usage(spec) + 2))
            .push(Tone::Plain, spec.about);
    }
    out.newline().push(
        Tone::Dim,
        "`!!` repeats the last input and `!N` repeats history entry N.\n\
         anything else is sent to the agent with tools enabled.",
    );
    out
}

/// One span of output in `tone`.
fn says(tone: Tone, text: impl AsRef<str>) -> Rich {
    let mut out = Rich::default();
    out.push(tone, text);
    out
}

fn sim_dir(root: &Path) -> PathBuf {
    root.join(".sim_harn").join("sim")
}

/// SIM ledger ids available under `<root>/.sim_harn/sim/*.json` (file stems), newest-modified first.
pub fn sim_ids(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(sim_dir(root)) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "json" || !entry.file_type().ok()?.is_file() {
                return None;
            }
            let stem = path.file_stem()?.to_str()?.to_string();
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, stem))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, id)| id).collect()
}

pub fn run(args: &[String]) -> ExitCode {
    let harness = flag(args, "--harness").map(str::to_string);
    let session = flag(args, "--session").map(str::to_string);
    let root = match cwd() {
        Ok(root) => root,
        Err(code) => return code,
    };
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        return chat_tui::run(root, harness, session);
    }
    line_repl(&root, harness.as_deref(), session)
}

pub enum Command {
    Exit,
    NewSession,
    Output(Rich),
    /// Not a command: send it to the agent.
    Prompt,
}

/// Parses `"/name arg"` (split on the first whitespace run); anything that is
/// not a known command is a prompt. `/new` resets `state.session` and
/// `state.last_files` itself and returns `Command::NewSession`.
pub fn command(input: &str, root: &Path, state: &mut ChatState) -> Command {
    let input = input.trim();
    let (name, arg) = match input.split_once(char::is_whitespace) {
        Some((name, rest)) => (name, Some(rest.trim()).filter(|rest| !rest.is_empty())),
        None => (input, None),
    };
    match name {
        "/exit" | "/quit" => Command::Exit,
        "/help" => Command::Output(help_text()),
        "/new" => {
            state.session = None;
            state.last_files.clear();
            Command::NewSession
        }
        "/session" => Command::Output(match state.session.as_deref() {
            Some(id) => says(Tone::Id, id),
            None => says(Tone::Dim, "(not started)"),
        }),
        "/sim" | "/sim-attempts" => {
            let Some(id) = arg.or(state.session.as_deref()) else {
                return Command::Output(says(
                    Tone::Warn,
                    "no session yet; pass a ledger id (see /sim-list)",
                ));
            };
            if id.contains('/') || id.contains('\\') || id.contains("..") {
                return Command::Output(says(Tone::Bad, format!("invalid ledger id `{id}`")));
            }
            let path = sim_dir(root).join(format!("{id}.json"));
            Command::Output(match harness_sim::load_record(&path) {
                Ok(record) if name == "/sim" => sim_overview(id, &record),
                Ok(record) => sim_attempts(id, &record),
                Err(error) => says(Tone::Bad, format!("no SIM ledger `{id}`: {error}")),
            })
        }
        "/sim-list" => Command::Output(sim_list(root, state.session.as_deref())),
        "/history" => {
            let entries = state.history.entries();
            let start = entries.len().saturating_sub(20);
            let mut out = Rich::default();
            for (index, entry) in entries.iter().enumerate().skip(start) {
                if index > start {
                    out.newline();
                }
                out.push(Tone::Dim, format!("{:>4}  ", index + 1));
                out.push(
                    if entry.starts_with('/') {
                        Tone::Accent
                    } else {
                        Tone::Plain
                    },
                    entry,
                );
            }
            Command::Output(out)
        }
        "/approve" => {
            let Some(id) = state.session.as_deref() else {
                return Command::Output(says(Tone::Warn, "no session yet"));
            };
            let Some(prefix) = arg else {
                return Command::Output(says(
                    Tone::Warn,
                    "usage: /approve <tool name or command prefix>",
                ));
            };
            Command::Output(
                match harness_daemon::chat::approve_session(root, id, prefix) {
                    Ok(grants) => {
                        let mut out = says(Tone::Good, "approved ");
                        out.push(Tone::Code, format!("{prefix:?}"))
                            .push(Tone::Dim, "; grants: ")
                            .push(Tone::Code, format!("{grants:?}"))
                            .newline()
                            .push(Tone::Dim, "resend the request to use the grant");
                        out
                    }
                    Err(error) => says(Tone::Bad, format!("approve failed: {error}")),
                },
            )
        }
        "/undo" => {
            let Some(id) = state.session.as_deref() else {
                return Command::Output(says(Tone::Warn, "no session yet"));
            };
            match harness_daemon::chat::undo_session(root, id) {
                Ok(snapshot) => {
                    state.last_files.clear();
                    let mut out = says(Tone::Good, "restored snapshot ");
                    out.push(Tone::Id, snapshot);
                    Command::Output(out)
                }
                Err(error) => Command::Output(says(Tone::Bad, format!("undo failed: {error}"))),
            }
        }
        "/files" => Command::Output(if state.last_files.is_empty() {
            says(Tone::Dim, "no file changes recorded in the last turn")
        } else {
            says(Tone::Code, state.last_files.join("\n"))
        }),
        "/model" => Command::Output(match harness_provider::resolve() {
            Some(resolved) => {
                let mut out = says(Tone::Accent, format!("{:?}", resolved.config.kind));
                out.sep()
                    .push(Tone::Plain, &resolved.config.model)
                    .sep()
                    .push(Tone::Dim, &resolved.config.base_url);
                out
            }
            None => says(Tone::Warn, "no provider configured"),
        }),
        _ => Command::Prompt,
    }
}

/// Store a finished turn's session id and changed files.
pub fn record_turn(state: &mut ChatState, outcome: &ChatOutcome) {
    state.session = Some(outcome.session_id.clone());
    state.last_files = outcome.files_changed.clone();
}

fn verdict(accepted: bool) -> &'static str {
    if accepted {
        "accepted"
    } else {
        "rejected"
    }
}

fn verdict_tone(accepted: bool) -> Tone {
    if accepted {
        Tone::Good
    } else {
        Tone::Bad
    }
}

/// `/sim`: counts, carry-over, aliases, and one line per problem.
fn sim_overview(id: &str, record: &SimRecord) -> Rich {
    let mut out = says(Tone::Heading, "SIM ");
    out.push(Tone::Id, id).newline();
    out.push(Tone::Label, "nextId ")
        .push(Tone::Plain, record.next_id.to_string())
        .sep()
        .push(Tone::Plain, format!("{} problem(s)", record.problems.len()))
        .sep()
        .push(Tone::Plain, format!("{} alias(es)", record.aliases.len()));
    if let Some(carried) = &record.carried_from {
        out.newline()
            .push(Tone::Label, "carried from: ")
            .push(Tone::Plain, format!("arm {}", carried.arm))
            .sep()
            .push(Tone::Plain, format!("domain {}", carried.domain))
            .push(Tone::Dim, " → ")
            .push(Tone::Id, carried.into.to_string());
    }
    if !record.aliases.is_empty() {
        out.newline().push(Tone::Label, "aliases: ");
        for (index, (from, to)) in record.aliases.iter().enumerate() {
            if index > 0 {
                out.sep();
            }
            out.push(Tone::Id, from.to_string())
                .push(Tone::Dim, " → ")
                .push(Tone::Id, to.to_string());
        }
    }
    if record.problems.is_empty() {
        out.newline().push(Tone::Dim, "no problems recorded");
        return out;
    }
    for problem in &record.problems {
        out.newline()
            .push(Tone::Id, problem.id.as_str())
            .push(Tone::Plain, format!("  {}", problem.name))
            .push(
                Tone::Dim,
                format!(
                    "  (opened round {}) · {} attempt(s)",
                    problem.opened_round,
                    problem.attempts.len()
                ),
            );
        if let Some(latest) = problem.attempts.last() {
            out.push(Tone::Dim, " · latest: ")
                .push(verdict_tone(latest.accepted), verdict(latest.accepted))
                .push(Tone::Plain, " ")
                .push(
                    ratio_tone(latest.passed, latest.total),
                    format!("{}/{}", latest.passed, latest.total),
                );
        }
    }
    out
}

/// Longest `what:` line `/sim-attempts` prints, in chars, including the `…`.
const WHAT_MAX_CHARS: usize = 160;

/// Collapses every whitespace run (newlines included) to one space and cuts
/// at `max` chars, ending in `…` when cut. Chat replies stored as `what` are
/// whole multi-line markdown answers; a listing needs one line.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let mut cut: String = collapsed.chars().take(max.saturating_sub(1)).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// `/sim-attempts`: every attempt of every problem with its evidence and provenance.
fn sim_attempts(id: &str, record: &SimRecord) -> Rich {
    let mut out = says(Tone::Heading, "SIM ");
    out.push(Tone::Id, id);
    if record.problems.is_empty() {
        out.newline().push(Tone::Dim, "no problems recorded");
        return out;
    }
    for problem in &record.problems {
        out.newline()
            .push(Tone::Id, problem.id.as_str())
            .push(Tone::Plain, format!("  {}", problem.name))
            .push(
                Tone::Dim,
                format!("  (opened round {})", problem.opened_round),
            );
        for attempt in &problem.attempts {
            out.newline()
                .push(Tone::Plain, "  ")
                .push(Tone::Id, attempt.attempt_id.as_str())
                .push(
                    Tone::Dim,
                    format!("  round {} · sample {} · ", attempt.round, attempt.sample),
                )
                .push(verdict_tone(attempt.accepted), verdict(attempt.accepted));
            if attempt.backfilled {
                out.sep().push(Tone::Warn, "backfilled");
            }
            out.push(Tone::Dim, " · passed ")
                .push(
                    ratio_tone(attempt.passed, attempt.total),
                    format!("{}/{}", attempt.passed, attempt.total),
                )
                .push(Tone::Dim, " · domain ")
                .push(Tone::Plain, &attempt.domain);
            for (label, ids, tone) in [
                ("predicted", &attempt.predicted, Tone::Id),
                ("fixed", &attempt.fixed, Tone::Good),
                ("missed", &attempt.missed, Tone::Bad),
            ] {
                if !ids.is_empty() {
                    let ids: Vec<&str> = ids.iter().map(CaseId::as_str).collect();
                    out.newline()
                        .push(Tone::Label, format!("    {label}: "))
                        .push(tone, ids.join(", "));
                }
            }
            let what = one_line(&attempt.what, WHAT_MAX_CHARS);
            if !what.is_empty() {
                out.newline()
                    .push(Tone::Label, "    what: ")
                    .push(Tone::Plain, what);
            }
            if !attempt.files.is_empty() {
                out.newline()
                    .push(Tone::Label, "    files: ")
                    .push(Tone::Code, attempt.files.join(", "));
            }
            let provenance = &attempt.provenance;
            out.newline()
                .push(Tone::Label, "    run: ")
                .push(Tone::Id, provenance.run_id.as_str())
                .push(
                    Tone::Dim,
                    format!(
                        " · {}/{} · round {}",
                        provenance.policy.provider, provenance.policy.model, provenance.round
                    ),
                );
        }
    }
    out
}

/// `/sim-list`: every ledger on disk with problem and attempt counts.
fn sim_list(root: &Path, session: Option<&str>) -> Rich {
    let ids = sim_ids(root);
    if ids.is_empty() {
        return says(Tone::Dim, "no SIM ledgers yet under .sim_harn/sim");
    }
    let mut out = Rich::default();
    for (index, id) in ids.iter().enumerate() {
        if index > 0 {
            out.newline();
        }
        out.push(Tone::Id, id);
        match harness_sim::load_record(&sim_dir(root).join(format!("{id}.json"))) {
            Ok(record) => {
                let attempts: usize = record.problems.iter().map(|p| p.attempts.len()).sum();
                out.push(
                    Tone::Dim,
                    format!(
                        " · {} problem(s) · {attempts} attempt(s)",
                        record.problems.len()
                    ),
                );
            }
            Err(_) => {
                out.push(Tone::Bad, " (unreadable)");
            }
        }
        if session == Some(id.as_str()) {
            out.push(Tone::Accent, " (this session)");
        }
    }
    out
}

/// Most failed steps and changed files a turn summary names before `+N more`.
const SUMMARY_LIST: usize = 3;

/// `1 turn`, `2 turns`.
fn plural(count: impl Into<u64>, word: &str) -> String {
    match count.into() {
        1 => format!("1 {word}"),
        count => format!("{count} {word}s"),
    }
}

/// `a, b, c +2 more` in `tone`.
fn short_list<S: AsRef<str>>(out: &mut Rich, items: &[S], tone: Tone) {
    for (index, item) in items.iter().take(SUMMARY_LIST).enumerate() {
        if index > 0 {
            out.push(Tone::Dim, ", ");
        }
        out.push(tone, item);
    }
    if items.len() > SUMMARY_LIST {
        out.push(Tone::Dim, format!(" +{} more", items.len() - SUMMARY_LIST));
    }
}

/// `sha256:7cd4fec2…` → `7cd4fec`.
fn short_digest(digest: &str) -> &str {
    let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
    hex.get(..7).unwrap_or(hex)
}

/// A finished turn in a few lines: outcome, failed steps, changed files, and
/// what the session SIM recorded, including whether the harness changed.
pub fn turn_summary(outcome: &ChatOutcome) -> Rich {
    let ledger = harness_sim::load_record(Path::new(&outcome.sim_path)).ok();
    summarize_turn(outcome, ledger.as_ref())
}

fn summarize_turn(outcome: &ChatOutcome, ledger: Option<&SimRecord>) -> Rich {
    let (mark, tone) = match outcome.status.as_str() {
        "completed" => ("✓", Tone::Good),
        "error" => ("✗", Tone::Bad),
        _ => ("■", Tone::Warn),
    };
    let mut out = says(tone, format!("{mark} {}", outcome.status.replace('_', " ")));
    let seconds = outcome.duration_ms as f64 / 1000.0;
    out.push(
        Tone::Dim,
        format!(
            " · {} · {} · {seconds:.1}s",
            plural(outcome.turns, "turn"),
            plural(outcome.tool_calls, "tool call")
        ),
    );
    let failed: Vec<_> = outcome
        .steps
        .iter()
        .filter(|step| !step.ok && matches!(step.kind.as_str(), "tool" | "guard" | "verify"))
        .collect();
    if !failed.is_empty() {
        out.sep()
            .push(Tone::Bad, format!("{} failed", failed.len()));
    }
    if outcome.blocked > 0 {
        out.sep()
            .push(Tone::Warn, format!("{} blocked", outcome.blocked));
    }
    if outcome.approvals_required > 0 {
        out.sep()
            .push(
                Tone::Warn,
                format!("{} awaiting approval ", outcome.approvals_required),
            )
            .push(Tone::Accent, "/approve");
    }
    for step in failed.iter().take(SUMMARY_LIST) {
        out.newline()
            .push(Tone::Bad, "✗ ")
            .push(Tone::Label, &step.label);
        let detail = one_line(&step.detail, 80);
        if !detail.is_empty() {
            out.push(Tone::Dim, format!("  {detail}"));
        }
    }
    if failed.len() > SUMMARY_LIST {
        out.newline().push(
            Tone::Dim,
            format!("  +{} more failed", failed.len() - SUMMARY_LIST),
        );
    }
    let (harness_files, other_files): (Vec<&String>, Vec<&String>) = outcome
        .files_changed
        .iter()
        .partition(|file| file.starts_with("harness/"));
    if !other_files.is_empty() {
        out.newline().push(Tone::Label, "changed ");
        short_list(&mut out, &other_files, Tone::Code);
        out.sep().push(Tone::Accent, "/undo");
    }
    out.newline();
    sim_line(&mut out, outcome, ledger);
    if !harness_files.is_empty() {
        out.newline().push(Tone::Warn, "harness edited this turn: ");
        short_list(&mut out, &harness_files, Tone::Code);
        out.push(Tone::Dim, " · the next round runs on it · ")
            .push(Tone::Accent, "/undo");
    }
    out
}

/// This turn's session SIM attempt and the harness it ran on, against the
/// previous round's harness digest.
fn sim_line(out: &mut Rich, outcome: &ChatOutcome, ledger: Option<&SimRecord>) {
    out.push(Tone::Label, "SIM ");
    let found = ledger.and_then(|record| {
        record.problems.iter().find_map(|problem| {
            let index = problem
                .attempts
                .iter()
                .position(|attempt| attempt.provenance.run_id == outcome.run_id)?;
            Some((problem, index))
        })
    });
    let Some((problem, index)) = found else {
        out.push(Tone::Code, &outcome.sim_path)
            .push(Tone::Dim, " (no attempt recorded for this turn)");
        return;
    };
    let attempt = &problem.attempts[index];
    let digest = attempt.provenance.harness_digest.as_str();
    out.push(Tone::Id, attempt.attempt_id.as_str())
        .push(Tone::Dim, format!(" round {}", attempt.round))
        .sep()
        .push(
            ratio_tone(attempt.passed, attempt.total),
            format!("{}/{}", attempt.passed, attempt.total),
        )
        .push(Tone::Dim, " tool steps ok")
        .sep();
    match index
        .checked_sub(1)
        .map(|previous| &problem.attempts[previous])
    {
        None => {
            out.push(Tone::Dim, "harness ")
                .push(Tone::Id, short_digest(digest))
                .push(Tone::Dim, " is this session's baseline");
        }
        Some(previous) if previous.provenance.harness_digest.as_str() == digest => {
            out.push(
                Tone::Dim,
                format!("harness unchanged since round {} ", previous.round),
            )
            .push(Tone::Id, short_digest(digest));
        }
        Some(previous) => {
            out.push(
                Tone::Warn,
                format!("harness changed since round {}: ", previous.round),
            )
            .push(
                Tone::Id,
                short_digest(previous.provenance.harness_digest.as_str()),
            )
            .push(Tone::Dim, " → ")
            .push(Tone::Id, short_digest(digest));
        }
    }
}

fn line_repl(root: &Path, harness: Option<&str>, session: Option<String>) -> ExitCode {
    let mut state = ChatState::new(root, session);
    let palette = Palette::stdout();
    match harness_provider::resolve() {
        Some(resolved) => println!(
            "sim_harn chat · {:?} · {} · /help for commands",
            resolved.config.kind, resolved.config.model
        ),
        None => println!(
            "sim_harn chat · no provider configured · save a key in the Provider tab, export OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY, or run `sim_harn login anthropic|openai`"
        ),
    }
    if !root.join("harness").is_dir() {
        println!("no harness yet; the first turn creates harness/coding-default");
    }

    loop {
        print!("you> ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("\nsim_harn chat: {error}");
                return ExitCode::from(RUN_FAILED);
            }
        }
        let raw = line.trim();
        if raw.is_empty() {
            continue;
        }
        let prompt = match state.history.expand(raw) {
            Ok(prompt) => prompt,
            Err(message) => {
                println!("{message}");
                continue;
            }
        };
        match command(&prompt, root, &mut state) {
            Command::Exit => break,
            Command::NewSession => {
                println!("new session");
                continue;
            }
            Command::Output(text) => {
                println!("{}", text.ansi(&palette));
                continue;
            }
            Command::Prompt => {}
        }

        match harness_daemon::chat_once(root, &prompt, state.session.as_deref(), harness, true) {
            Ok(outcome) => {
                record_turn(&mut state, &outcome);
                println!("\n{}\n", outcome.text.as_deref().unwrap_or(&outcome.reason));
                for line in turn_summary(&outcome).ansi(&palette).lines() {
                    println!("  {line}");
                }
                println!();
            }
            Err(ChatError::NoProvider) => {
                eprintln!("sim_harn chat: no provider configured");
                return ExitCode::from(RUN_FAILED);
            }
            Err(error) => eprintln!("sim_harn chat: {error}"),
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_schema::ids::{AttemptId, HarnessDigest, ProblemId, RunId};
    use harness_schema::{Attempt, PolicyRef, Problem, Provenance};
    use std::path::PathBuf;

    /// A unique scratch root, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let root = std::env::temp_dir().join(format!(
                "sim_harn-chat-{tag}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(sim_dir(&root)).expect("create scratch dir");
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn output(command: Command) -> String {
        match command {
            Command::Output(text) => text.text(),
            _ => panic!("expected output"),
        }
    }

    fn state(root: &Path, session: Option<&str>) -> ChatState {
        ChatState::new(root, session.map(str::to_string))
    }

    fn record() -> SimRecord {
        let mut record = SimRecord::empty();
        record.next_id = 2;
        record.problems.push(Problem {
            id: ProblemId::parse("P1").expect("id"),
            name: "flaky parser".into(),
            opened_round: 1,
            attempts: vec![Attempt {
                attempt_id: AttemptId::parse("P1:a1").expect("id"),
                round: 1,
                sample: 0,
                accepted: true,
                backfilled: false,
                what: "fix it".into(),
                files: vec!["src/lib.rs".into()],
                predicted: Vec::new(),
                fixed: Vec::new(),
                missed: Vec::new(),
                passed: 3,
                total: 4,
                domain: "code".into(),
                provenance: Provenance {
                    run_id: RunId::parse("run-0000000000001-abcdef").expect("id"),
                    domain: "code".into(),
                    benchmark: "bench".into(),
                    policy: PolicyRef {
                        provider: "openai".into(),
                        model: "m".into(),
                    },
                    harness_digest: HarnessDigest::parse(&format!("sha256:{}", "0".repeat(64)))
                        .expect("digest"),
                    round: 1,
                },
            }],
        });
        record
    }

    #[test]
    fn parses_name_and_trimmed_arg() {
        let scratch = Scratch::new("args");
        assert!(matches!(
            command("/exit now", &scratch.0, &mut state(&scratch.0, None)),
            Command::Exit
        ));
        let text = output(command(
            "/sim  abc ",
            &scratch.0,
            &mut state(&scratch.0, Some("other")),
        ));
        assert!(text.starts_with("no SIM ledger `abc`"), "{text}");
        assert!(matches!(
            command("/nope", &scratch.0, &mut state(&scratch.0, None)),
            Command::Prompt
        ));
    }

    #[test]
    fn rejects_path_traversal_ids() {
        let scratch = Scratch::new("traversal");
        for id in ["../x", "a/b", "a\\b", ".."] {
            let text = output(command(
                &format!("/sim {id}"),
                &scratch.0,
                &mut state(&scratch.0, None),
            ));
            assert!(text.starts_with("invalid ledger id"), "{text}");
        }
    }

    #[test]
    fn sim_overview_from_disk() {
        let scratch = Scratch::new("overview");
        let json = serde_json::to_string(&record()).expect("serialize");
        std::fs::write(sim_dir(&scratch.0).join("s1.json"), json).expect("write");
        let text = output(command(
            "/sim",
            &scratch.0,
            &mut state(&scratch.0, Some("s1")),
        ));
        assert_eq!(
            text,
            "SIM s1\nnextId 2 · 1 problem(s) · 0 alias(es)\n\
             P1  flaky parser  (opened round 1) · 1 attempt(s) · latest: accepted 3/4"
        );
        let attempts = output(command(
            "/sim-attempts s1",
            &scratch.0,
            &mut state(&scratch.0, None),
        ));
        assert!(attempts.contains("    run: run-0000000000001-abcdef · openai/m · round 1"));
        assert!(!attempts.contains("predicted:"));
    }

    #[test]
    fn sim_ids_newest_first_and_empty() {
        let scratch = Scratch::new("ids");
        assert!(sim_ids(&scratch.0).is_empty());
        assert!(sim_ids(&scratch.0.join("missing")).is_empty());
        let dir = sim_dir(&scratch.0);
        std::fs::write(dir.join("old.json"), "{}").expect("write");
        std::fs::write(dir.join("notes.txt"), "").expect("write");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("new.json"), "{}").expect("write");
        assert_eq!(
            sim_ids(&scratch.0),
            vec!["new".to_string(), "old".to_string()]
        );
    }

    #[test]
    fn history_bang_expansion() {
        let scratch = Scratch::new("bang");
        let mut history = History::load(&scratch.0);
        assert_eq!(history.expand("!!"), Err("no previous input".to_string()));
        assert_eq!(
            history.expand("!1"),
            Err("history entry 1 does not exist".to_string())
        );
        assert_eq!(
            history.expand("!0"),
            Err("history entry 0 does not exist".to_string())
        );
        assert_eq!(history.expand("first").as_deref(), Ok("first"));
        assert_eq!(history.expand("/help").as_deref(), Ok("/help"));
        assert_eq!(history.expand("!!").as_deref(), Ok("/help"));
        assert_eq!(history.expand("!2").as_deref(), Ok("/help"));
        assert_eq!(history.expand("!1").as_deref(), Ok("first"));
        assert_eq!(
            history.expand("!3"),
            Err("history entry 3 does not exist".to_string())
        );
        // Other `!` inputs run as-is but are not recorded either.
        assert_eq!(history.expand("!ls").as_deref(), Ok("!ls"));
        assert_eq!(
            history.entries(),
            ["first".to_string(), "/help".to_string()]
        );
    }

    #[test]
    fn history_caps_and_persists() {
        let scratch = Scratch::new("persist");
        // No `.sim_harn` yet: saving must create the parent directory.
        let root = scratch.0.join("fresh");
        let mut history = History::load(&root);
        assert!(history.entries().is_empty());
        for n in 0..HISTORY_CAP + 5 {
            history.expand(&format!("entry {n}")).expect("plain input");
        }
        assert_eq!(history.entries().len(), HISTORY_CAP);
        assert_eq!(history.entries()[0], "entry 5");

        let path = root.join(".sim_harn").join("chat_history");
        let mut text = std::fs::read_to_string(&path).expect("history file");
        text.push_str("\n   \n\n");
        std::fs::write(&path, text).expect("append blanks");
        let reloaded = History::load(&root);
        assert_eq!(reloaded.entries(), history.entries());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn session_commands_need_a_session() {
        let scratch = Scratch::new("nosession");
        let mut chat = state(&scratch.0, None);
        assert_eq!(
            output(command("/approve git", &scratch.0, &mut chat)),
            "no session yet"
        );
        assert_eq!(
            output(command("/undo", &scratch.0, &mut chat)),
            "no session yet"
        );
        let mut chat = state(&scratch.0, Some("s1"));
        assert_eq!(
            output(command("/approve   ", &scratch.0, &mut chat)),
            "usage: /approve <tool name or command prefix>"
        );
    }

    #[test]
    fn files_and_new_reset_state() {
        let scratch = Scratch::new("files");
        let mut chat = state(&scratch.0, Some("s1"));
        assert_eq!(
            output(command("/files", &scratch.0, &mut chat)),
            "no file changes recorded in the last turn"
        );
        chat.last_files = vec!["a.rs".into(), "b.rs".into()];
        assert_eq!(
            output(command("/files", &scratch.0, &mut chat)),
            "a.rs\nb.rs"
        );
        assert!(matches!(
            command("/new", &scratch.0, &mut chat),
            Command::NewSession
        ));
        assert!(chat.session.is_none());
        assert!(chat.last_files.is_empty());
    }

    #[test]
    fn history_command_lists_last_twenty() {
        let scratch = Scratch::new("historycmd");
        let mut chat = state(&scratch.0, None);
        for n in 1..=25 {
            chat.history.expand(&format!("p{n}")).expect("plain input");
        }
        let text = output(command("/history", &scratch.0, &mut chat));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 20);
        assert_eq!(lines[0], "   6  p6");
        assert_eq!(lines[19], "  25  p25");
        assert!(help_text().text().contains(
            "`!!` repeats the last input and `!N` repeats history entry N.\nanything else"
        ));
    }

    #[test]
    fn sim_attempts_renders_what_on_one_line() {
        let mut record = record();
        record.problems[0].attempts[0].what =
            "## Fix\n\n```rust\nfn a() {}\n```\n| a | b |\n|---|---|\n\tdone  ".into();
        let text = sim_attempts("s1", &record).text();
        assert!(
            text.contains("    what: ## Fix ```rust fn a() {} ``` | a | b | |---|---| done\n"),
            "{text}"
        );

        assert_eq!(one_line(" \n\t ", 160), "");
        assert_eq!(one_line("short", 160), "short");
        // Multi-byte chars count once and are never split.
        let long = "é".repeat(200);
        let cut = one_line(&long, 160);
        assert_eq!(cut.chars().count(), 160);
        assert!(cut.ends_with("é…"));
        // Exactly at the limit stays uncut.
        assert_eq!(one_line(&"x".repeat(160), 160), "x".repeat(160));
    }

    fn outcome(run: &str, files: &[&str]) -> ChatOutcome {
        ChatOutcome {
            session_id: "s1".into(),
            run_id: RunId::parse(run).expect("id"),
            status: "completed".into(),
            text: None,
            reason: String::new(),
            steps: Vec::new(),
            turns: 1,
            tool_calls: 4,
            duration_ms: 1500,
            context_tokens: 0,
            context_window: 0,
            tokens_in: 0,
            tokens_out: 0,
            estimated_cost_usd: 0.0,
            blocked: 0,
            approvals_required: 0,
            pending_approvals: Vec::new(),
            trace_path: String::new(),
            sim_path: "missing.json".into(),
            snapshot: None,
            files_changed: files.iter().map(|file| file.to_string()).collect(),
        }
    }

    #[test]
    fn turn_summary_compares_the_harness_with_the_previous_round() {
        let mut record = record();
        let first = "run-0000000000001-abcdef";
        let text = summarize_turn(&outcome(first, &[]), Some(&record)).text();
        assert!(text.contains("SIM P1:a1 round 1"), "{text}");
        assert!(
            text.contains("harness 0000000 is this session's baseline"),
            "{text}"
        );

        let second = "run-0000000000002-abcdef";
        let mut attempt = record.problems[0].attempts[0].clone();
        attempt.attempt_id = AttemptId::parse("P1:a2").expect("id");
        attempt.round = 2;
        attempt.provenance.run_id = RunId::parse(second).expect("id");
        record.problems[0].attempts.push(attempt.clone());
        let text = summarize_turn(&outcome(second, &["src/a.rs"]), Some(&record)).text();
        assert!(
            text.contains("harness unchanged since round 1 0000000"),
            "{text}"
        );
        assert!(text.contains("changed src/a.rs · /undo"), "{text}");

        attempt.provenance.harness_digest =
            HarnessDigest::parse(&format!("sha256:abcdef1{}", "0".repeat(57))).expect("digest");
        *record.problems[0].attempts.last_mut().expect("attempt") = attempt;
        let edited = "harness/coding-default/prompts/system.md";
        let text = summarize_turn(&outcome(second, &[edited]), Some(&record)).text();
        assert!(
            text.contains("harness changed since round 1: 0000000 → abcdef1"),
            "{text}"
        );
        assert!(
            text.contains(&format!("harness edited this turn: {edited}")),
            "{text}"
        );
        assert!(!text.contains("changed harness/"), "{text}");

        let text = summarize_turn(&outcome(second, &[]), None).text();
        assert!(
            text.ends_with("SIM missing.json (no attempt recorded for this turn)"),
            "{text}"
        );
    }
}
