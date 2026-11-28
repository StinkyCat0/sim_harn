//! `sim_harn chat`: full-screen on a terminal, a plain line REPL when stdin or
//! stdout is piped. Slash commands and turn summaries are shared by both.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use harness_daemon::{ChatError, ChatOutcome};

use harness_schema::ids::CaseId;
use harness_schema::SimRecord;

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
fn help_text() -> String {
    use std::fmt::Write as _;
    let usage = |spec: &CommandSpec| {
        if spec.args.is_empty() {
            spec.name.to_string()
        } else {
            format!("{} {}", spec.name, spec.args)
        }
    };
    let column = COMMANDS
        .iter()
        .map(|spec| usage(spec).len())
        .max()
        .unwrap_or(0);
    let mut out = String::from("commands:\n");
    for spec in COMMANDS {
        let _ = writeln!(out, "  {:<column$}  {}", usage(spec), spec.about);
    }
    out.push_str("`!!` repeats the last input and `!N` repeats history entry N.\n");
    out.push_str("anything else is sent to the agent with tools enabled.");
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
    Output(String),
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
        "/session" => Command::Output(state.session.as_deref().unwrap_or("(not started)").into()),
        "/sim" | "/sim-attempts" => {
            let Some(id) = arg.or(state.session.as_deref()) else {
                return Command::Output("no session yet; pass a ledger id (see /sim-list)".into());
            };
            if id.contains('/') || id.contains('\\') || id.contains("..") {
                return Command::Output(format!("invalid ledger id `{id}`"));
            }
            let path = sim_dir(root).join(format!("{id}.json"));
            Command::Output(match harness_sim::load_record(&path) {
                Ok(record) if name == "/sim" => sim_overview(id, &record),
                Ok(record) => sim_attempts(id, &record),
                Err(error) => format!("no SIM ledger `{id}`: {error}"),
            })
        }
        "/sim-list" => Command::Output(sim_list(root, state.session.as_deref())),
        "/history" => {
            use std::fmt::Write as _;
            let entries = state.history.entries();
            let start = entries.len().saturating_sub(20);
            let mut out = String::new();
            for (index, entry) in entries.iter().enumerate().skip(start) {
                let _ = writeln!(out, "{:>4}  {entry}", index + 1);
            }
            Command::Output(out.trim_end_matches('\n').to_string())
        }
        "/approve" => {
            let Some(id) = state.session.as_deref() else {
                return Command::Output("no session yet".into());
            };
            let Some(prefix) = arg else {
                return Command::Output("usage: /approve <tool name or command prefix>".into());
            };
            Command::Output(
                match harness_daemon::chat::approve_session(root, id, prefix) {
                    Ok(grants) => format!(
                    "approved {prefix:?}; grants: {grants:?}\nresend the request to use the grant"
                ),
                    Err(error) => format!("approve failed: {error}"),
                },
            )
        }
        "/undo" => {
            let Some(id) = state.session.as_deref() else {
                return Command::Output("no session yet".into());
            };
            match harness_daemon::chat::undo_session(root, id) {
                Ok(snapshot) => {
                    state.last_files.clear();
                    Command::Output(format!("restored snapshot {snapshot}"))
                }
                Err(error) => Command::Output(format!("undo failed: {error}")),
            }
        }
        "/files" => Command::Output(if state.last_files.is_empty() {
            "no file changes recorded in the last turn".into()
        } else {
            state.last_files.join("\n")
        }),
        "/model" => Command::Output(match harness_provider::resolve() {
            Some(resolved) => format!(
                "{:?} · {} · {}",
                resolved.config.kind, resolved.config.model, resolved.config.base_url
            ),
            None => "no provider configured".into(),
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

/// `/sim`: counts, carry-over, aliases, and one line per problem.
fn sim_overview(id: &str, record: &SimRecord) -> String {
    use std::fmt::Write as _;
    let mut out = format!("SIM {id}\n");
    let _ = writeln!(
        out,
        "nextId {} · {} problem(s) · {} alias(es)",
        record.next_id,
        record.problems.len(),
        record.aliases.len()
    );
    if let Some(carried) = &record.carried_from {
        let _ = writeln!(
            out,
            "carried from: arm {} · domain {} → {}",
            carried.arm, carried.domain, carried.into
        );
    }
    if !record.aliases.is_empty() {
        let aliases: Vec<String> = record
            .aliases
            .iter()
            .map(|(from, to)| format!("{from} → {to}"))
            .collect();
        let _ = writeln!(out, "aliases: {}", aliases.join(" · "));
    }
    if record.problems.is_empty() {
        out.push_str("no problems recorded");
        return out;
    }
    for problem in &record.problems {
        let _ = write!(
            out,
            "{}  {}  (opened round {}) · {} attempt(s)",
            problem.id,
            problem.name,
            problem.opened_round,
            problem.attempts.len()
        );
        if let Some(latest) = problem.attempts.last() {
            let _ = write!(
                out,
                " · latest: {} {}/{}",
                verdict(latest.accepted),
                latest.passed,
                latest.total
            );
        }
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// Longest `what:` line `/sim-attempts` prints, in chars, including the `…`.
const WHAT_MAX_CHARS: usize = 160;

/// Collapses every whitespace run (newlines included) to one space and cuts
/// at `max` chars, ending in `…` when cut. Chat replies stored as `what` are
/// whole multi-line markdown answers; a listing needs one line.
fn one_line(text: &str, max: usize) -> String {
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
fn sim_attempts(id: &str, record: &SimRecord) -> String {
    use std::fmt::Write as _;
    let mut out = format!("SIM {id}\n");
    if record.problems.is_empty() {
        out.push_str("no problems recorded");
        return out;
    }
    for problem in &record.problems {
        let _ = writeln!(
            out,
            "{}  {}  (opened round {})",
            problem.id, problem.name, problem.opened_round
        );
        for attempt in &problem.attempts {
            let backfilled = if attempt.backfilled {
                " · backfilled"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "  {}  round {} · sample {} · {}{backfilled} · passed {}/{} · domain {}",
                attempt.attempt_id,
                attempt.round,
                attempt.sample,
                verdict(attempt.accepted),
                attempt.passed,
                attempt.total,
                attempt.domain
            );
            let cases = |label: &str, ids: &[CaseId], out: &mut String| {
                if !ids.is_empty() {
                    let ids: Vec<&str> = ids.iter().map(CaseId::as_str).collect();
                    let _ = writeln!(out, "    {label}: {}", ids.join(", "));
                }
            };
            cases("predicted", &attempt.predicted, &mut out);
            cases("fixed", &attempt.fixed, &mut out);
            cases("missed", &attempt.missed, &mut out);
            let what = one_line(&attempt.what, WHAT_MAX_CHARS);
            if !what.is_empty() {
                let _ = writeln!(out, "    what: {what}");
            }
            if !attempt.files.is_empty() {
                let _ = writeln!(out, "    files: {}", attempt.files.join(", "));
            }
            let provenance = &attempt.provenance;
            let _ = writeln!(
                out,
                "    run: {} · {}/{} · round {}",
                provenance.run_id,
                provenance.policy.provider,
                provenance.policy.model,
                provenance.round
            );
        }
    }
    out.trim_end().to_string()
}

/// `/sim-list`: every ledger on disk with problem and attempt counts.
fn sim_list(root: &Path, session: Option<&str>) -> String {
    use std::fmt::Write as _;
    let ids = sim_ids(root);
    if ids.is_empty() {
        return "no SIM ledgers yet under .sim_harn/sim".into();
    }
    let mut out = String::new();
    for id in &ids {
        let mine = if session == Some(id.as_str()) {
            " (this session)"
        } else {
            ""
        };
        match harness_sim::load_record(&sim_dir(root).join(format!("{id}.json"))) {
            Ok(record) => {
                let attempts: usize = record.problems.iter().map(|p| p.attempts.len()).sum();
                let _ = writeln!(
                    out,
                    "{id} · {} problem(s) · {attempts} attempt(s){mine}",
                    record.problems.len()
                );
            }
            Err(_) => {
                let _ = writeln!(out, "{id} (unreadable){mine}");
            }
        }
    }
    out.trim_end().to_string()
}

/// Status, counts, guarded steps, and where the trace and SIM landed.
pub fn turn_summary(outcome: &ChatOutcome) -> Vec<String> {
    let failed = outcome.steps.iter().filter(|step| !step.ok).count();
    let mut lines = vec![format!(
        "[{} · {} turn(s) · {} tool call(s) · {} step(s){}]",
        outcome.status,
        outcome.turns,
        outcome.tool_calls,
        outcome.steps.len(),
        if failed == 0 {
            String::new()
        } else {
            format!(" · {failed} failed")
        }
    )];
    for step in &outcome.steps {
        if matches!(step.kind.as_str(), "tool" | "guard" | "verify") {
            lines.push(format!(
                "  {:<6} {:<8} {}",
                if step.ok { "ok" } else { "FAIL" },
                step.kind,
                step.label
            ));
        }
    }
    lines.push(format!("trace: {}", outcome.trace_path));
    lines.push(format!("sim:   {}", outcome.sim_path));
    if !outcome.files_changed.is_empty() {
        lines.push(format!("changed: {}", outcome.files_changed.join(", ")));
    }
    if let Some(snapshot) = &outcome.snapshot {
        lines.push(format!("undo: /undo (snapshot {snapshot})"));
    }
    lines
}

fn line_repl(root: &Path, harness: Option<&str>, session: Option<String>) -> ExitCode {
    let mut state = ChatState::new(root, session);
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
                println!("{text}");
                continue;
            }
            Command::Prompt => {}
        }

        match harness_daemon::chat_once(root, &prompt, state.session.as_deref(), harness, true) {
            Ok(outcome) => {
                record_turn(&mut state, &outcome);
                println!("\n{}\n", outcome.text.as_deref().unwrap_or(&outcome.reason));
                for line in turn_summary(&outcome) {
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
            Command::Output(text) => text,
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
        assert!(help_text().contains(
            "`!!` repeats the last input and `!N` repeats history entry N.\nanything else"
        ));
    }

    #[test]
    fn sim_attempts_renders_what_on_one_line() {
        let mut record = record();
        record.problems[0].attempts[0].what =
            "## Fix\n\n```rust\nfn a() {}\n```\n| a | b |\n|---|---|\n\tdone  ".into();
        let text = sim_attempts("s1", &record);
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
}
