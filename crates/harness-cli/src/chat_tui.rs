//! Full-screen chat: the transcript fills the terminal above a ruled prompt
//! box, with a status bar for model, project folder, git branch, and context
//! usage. Turns run on a worker thread so the screen stays live.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use harness_daemon::{ChatError, ChatOutcome};

use crate::chat::{self, Command, CommandSpec, COMMANDS};
use crate::markdown;
use crate::rich::{self, Rich, Tone};
use crate::term::{self, Key, KeyDecoder, Screen};
use crate::RUN_FAILED;

const MAX_INPUT_ROWS: usize = 8;
const WELCOME_WIDTH: usize = 72;
const SPINNER: [char; 6] = ['·', '✢', '✳', '✶', '✻', '✽'];
const QUIT_WINDOW: Duration = Duration::from_secs(2);
/// Most autocomplete rows shown at once; the popup scrolls past this.
const POPUP_ROWS: usize = 6;
const KEYS_HELP: &str = "keys: Enter send · Tab complete · Ctrl-J newline · ↑/↓ earlier inputs · \
PgUp/PgDn or Shift-↑/↓ scroll · Esc jump to bottom · Ctrl-L redraw · Ctrl-C twice to quit";

pub fn run(root: PathBuf, harness: Option<String>, session: Option<String>) -> ExitCode {
    let screen = match Screen::enter() {
        Ok(screen) => screen,
        Err(error) => {
            eprintln!("sim_harn chat: terminal: {error}");
            return ExitCode::from(RUN_FAILED);
        }
    };
    let result = App::new(root, harness, session).event_loop();
    drop(screen);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sim_harn chat: {error}");
            ExitCode::from(RUN_FAILED)
        }
    }
}

struct Theme {
    user: &'static str,
    assistant: &'static str,
    accent: &'static str,
    dim: &'static str,
    error: &'static str,
    warn: &'static str,
    ok: &'static str,
    bold: &'static str,
    italic: &'static str,
    /// Inline and fenced code in replies.
    code: &'static str,
    heading: &'static str,
    link: &'static str,
    reset: &'static str,
    /// Styles for command output and turn summaries.
    tones: rich::Palette,
}

impl Theme {
    /// `NO_COLOR` drops hues but keeps bold and dim so roles stay distinct.
    fn detect() -> Self {
        let no_color = rich::no_color();
        if no_color {
            return Self {
                user: "\x1b[1m",
                assistant: "",
                accent: "\x1b[1m",
                dim: "\x1b[2m",
                error: "\x1b[1m",
                warn: "",
                ok: "",
                bold: "\x1b[1m",
                italic: "\x1b[3m",
                code: "",
                heading: "\x1b[1m",
                link: "\x1b[4m",
                reset: "\x1b[0m",
                tones: rich::Palette::new(true),
            };
        }
        Self {
            user: "\x1b[36m",
            assistant: "\x1b[32m",
            accent: "\x1b[38;5;173m",
            dim: "\x1b[2m",
            error: "\x1b[31m",
            warn: "\x1b[33m",
            ok: "\x1b[32m",
            bold: "\x1b[1m",
            italic: "\x1b[3m",
            code: "\x1b[38;5;180m",
            heading: "\x1b[1;38;5;173m",
            link: "\x1b[4;36m",
            reset: "\x1b[0m",
            tones: rich::Palette::new(false),
        }
    }

    /// Styles for markdown in assistant replies; plain text keeps the
    /// assistant color.
    fn palette(&self) -> markdown::Palette {
        markdown::Palette {
            text: self.assistant,
            bold: self.bold,
            italic: self.italic,
            code: self.code,
            heading: self.heading,
            dim: self.dim,
            link: self.link,
            reset: self.reset,
        }
    }
}

enum Entry {
    Welcome(Vec<String>),
    User(String),
    Assistant(String),
    Note(String),
    /// Slash-command output.
    Output(Rich),
    Summary(Rich),
    Error(String),
}

/// Entries plus their wrapped rows. Rows are appended incrementally and
/// rebuilt only when the width changes.
#[derive(Default)]
struct Transcript {
    entries: Vec<Entry>,
    rows: Vec<String>,
    rendered: usize,
    width: usize,
}

impl Transcript {
    fn push(&mut self, entry: Entry) {
        self.entries.push(match entry {
            Entry::Welcome(lines) => Entry::Welcome(lines),
            Entry::User(text) => Entry::User(term::sanitize(&text)),
            Entry::Assistant(text) => Entry::Assistant(term::sanitize(text.trim())),
            Entry::Note(text) => Entry::Note(term::sanitize(&text)),
            // `Rich` sanitizes every span as it is built.
            Entry::Output(rich) => Entry::Output(rich),
            Entry::Summary(rich) => Entry::Summary(rich),
            Entry::Error(text) => Entry::Error(term::sanitize(&text)),
        });
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn rows(&mut self, width: usize, theme: &Theme) -> &[String] {
        if width != self.width {
            self.rows.clear();
            self.rendered = 0;
            self.width = width;
        }
        for entry in &self.entries[self.rendered..] {
            render_entry(entry, width, theme, &mut self.rows);
        }
        self.rendered = self.entries.len();
        &self.rows
    }
}

fn render_entry(entry: &Entry, width: usize, theme: &Theme, out: &mut Vec<String>) {
    let reset = theme.reset;
    match entry {
        Entry::Welcome(lines) => render_welcome(lines, width, theme, out),
        Entry::User(text) => {
            let marker = format!("{}{}> {reset}", theme.user, theme.bold);
            gutter(out, text, width, &marker, theme.user, reset);
        }
        Entry::Assistant(text) => {
            let marker = format!("{}● {reset}", theme.assistant);
            let body = width.saturating_sub(2).max(1);
            let rows = markdown::render(text, body, &theme.palette());
            if rows.is_empty() {
                out.push(marker.clone());
            }
            for (index, row) in rows.into_iter().enumerate() {
                let lead = if index == 0 { marker.as_str() } else { "  " };
                out.push(format!("{lead}{row}"));
            }
        }
        Entry::Note(text) => gutter(out, text, width, "  ", theme.dim, reset),
        Entry::Output(rich) => styled(out, rich, width, "  ", theme),
        Entry::Summary(rich) => {
            let marker = format!("{}  ⎿ {reset}", theme.dim);
            styled(out, rich, width, &marker, theme);
        }
        Entry::Error(text) => {
            let marker = format!("{}✗ {reset}", theme.error);
            gutter(out, text, width, &marker, theme.error, reset);
        }
    }
    out.push(String::new());
}

/// Wrap `text` beside a marker on its first row; later rows indent to match.
/// The marker's visible width is its text with escapes removed.
fn gutter(out: &mut Vec<String>, text: &str, width: usize, marker: &str, style: &str, reset: &str) {
    let marker_width = term::str_width(&strip_escapes(marker));
    let body = width.saturating_sub(marker_width).max(1);
    let indent = " ".repeat(marker_width);
    let mut first = true;
    for line in text.split('\n') {
        for row in term::wrap(line, body) {
            let lead = if first { marker } else { &indent };
            first = false;
            out.push(format!("{lead}{style}{row}{reset}"));
        }
    }
}

/// Styled rows beside a marker on the first row; later rows indent to match.
fn styled(out: &mut Vec<String>, rich: &Rich, width: usize, marker: &str, theme: &Theme) {
    let marker_width = term::str_width(&strip_escapes(marker));
    let body = width.saturating_sub(marker_width).max(1);
    let indent = " ".repeat(marker_width);
    let rows = rich.rows(body, &theme.tones);
    if rows.is_empty() {
        out.push(marker.to_string());
    }
    for (index, row) in rows.into_iter().enumerate() {
        let lead = if index == 0 { marker } else { &indent };
        out.push(format!("{lead}{row}"));
    }
}

fn strip_escapes(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn render_welcome(lines: &[String], width: usize, theme: &Theme, out: &mut Vec<String>) {
    let (accent, dim, bold, reset) = (theme.accent, theme.dim, theme.bold, theme.reset);
    if width < 12 {
        out.extend(lines.iter().map(|line| term::truncate(line, width)));
        return;
    }
    let inner = (width - 4).min(WELCOME_WIDTH);
    out.push(format!("{accent}╭{}╮{reset}", "─".repeat(inner + 2)));
    for (index, line) in lines.iter().enumerate() {
        let text = term::truncate(line, inner);
        let pad = " ".repeat(inner - term::str_width(&text));
        let style = if index == 0 {
            format!("{accent}{bold}")
        } else {
            dim.to_string()
        };
        out.push(format!(
            "{accent}│{reset} {style}{text}{reset}{pad} {accent}│{reset}"
        ));
    }
    out.push(format!("{accent}╰{}╯{reset}", "─".repeat(inner + 2)));
}

#[derive(Default)]
struct Input {
    text: Vec<char>,
    cursor: usize,
    /// Bumped on every text change so dependents know when to recompute.
    revision: u64,
}

impl Input {
    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += 1;
        self.revision += 1;
    }

    fn insert_text(&mut self, text: &str) {
        let text = term::sanitize(&text.replace("\r\n", "\n").replace('\r', "\n"));
        for c in text.chars() {
            self.insert(c);
        }
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.text.remove(self.cursor);
            self.revision += 1;
        }
    }

    fn delete(&mut self) {
        if self.cursor < self.text.len() {
            self.text.remove(self.cursor);
            self.revision += 1;
        }
    }

    fn delete_word(&mut self) {
        let end = self.cursor;
        while self.cursor > 0 && self.text[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        while self.cursor > 0 && !self.text[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        if self.cursor != end {
            self.text.drain(self.cursor..end);
            self.revision += 1;
        }
    }

    fn take(&mut self) -> String {
        self.cursor = 0;
        if !self.text.is_empty() {
            self.revision += 1;
        }
        std::mem::take(&mut self.text).into_iter().collect()
    }

    /// Replace the whole text and put the cursor at its end.
    fn set(&mut self, text: &str) {
        self.text = text.chars().collect();
        self.cursor = self.text.len();
        self.revision += 1;
    }

    fn string(&self) -> String {
        self.text.iter().collect()
    }

    /// Character-wrapped rows and the cursor's `(row, column)`.
    fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let mut rows = vec![String::new()];
        let mut column = 0;
        let mut cursor = (0, 0);
        for (index, &c) in self.text.iter().enumerate() {
            let w = term::char_width(c);
            if c != '\n' && column + w > width {
                rows.push(String::new());
                column = 0;
            }
            if index == self.cursor {
                cursor = (rows.len() - 1, column);
            }
            if c == '\n' {
                rows.push(String::new());
                column = 0;
            } else {
                rows.last_mut().expect("one row").push(c);
                column += w;
            }
        }
        if self.cursor == self.text.len() {
            if column >= width {
                rows.push(String::new());
                column = 0;
            }
            cursor = (rows.len() - 1, column);
        }
        (rows, cursor)
    }
}

/// ↑/↓ through earlier inputs, shell style. Editing a recalled entry makes it
/// the draft again.
#[derive(Default)]
struct Recall {
    /// History entry shown in the input; `None` while editing a draft.
    index: Option<usize>,
    /// What was typed before browsing; ↓ past the newest entry restores it.
    draft: String,
    /// `Input::revision` right after the last recall.
    revision: u64,
}

impl Recall {
    /// The history entry the input still shows unedited.
    fn showing(&self, revision: u64) -> Option<usize> {
        self.index.filter(|_| self.revision == revision)
    }
}

/// One autocomplete row.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Suggestion {
    /// The whole input after Tab picks this row.
    completion: String,
    /// Command name or SIM id, the popup's first column.
    name: String,
    args: &'static str,
    about: &'static str,
}

/// Autocomplete matches for `input`: commands while the first word is being
/// typed, SIM ids after a command that takes one. Only single-line `/` input
/// gets suggestions.
fn suggestions(input: &str, specs: &[CommandSpec], ids: &[String]) -> Vec<Suggestion> {
    if !input.starts_with('/') || input.contains('\n') {
        return Vec::new();
    }
    let Some((name, arg)) = input.split_once(char::is_whitespace) else {
        return specs
            .iter()
            .filter(|spec| spec.name.starts_with(input))
            .map(|spec| Suggestion {
                completion: if spec.args.is_empty() {
                    spec.name.to_string()
                } else {
                    format!("{} ", spec.name)
                },
                name: spec.name.to_string(),
                args: spec.args,
                about: spec.about,
            })
            .collect();
    };
    let arg = arg.trim_start();
    let takes_id = specs
        .iter()
        .any(|spec| spec.name == name && spec.takes_sim_id);
    if !takes_id || arg.contains(char::is_whitespace) {
        return Vec::new();
    }
    ids.iter()
        .filter(|id| id.starts_with(arg))
        .map(|id| Suggestion {
            completion: format!("{name} {id}"),
            name: id.clone(),
            args: "",
            about: "",
        })
        .collect()
}

/// Whether Enter with the popup open should take the selection before
/// submitting. A full command name, or a command with its argument typed,
/// submits as is.
fn enter_completes(input: &str, specs: &[CommandSpec]) -> bool {
    match input.split_once(char::is_whitespace) {
        None => !specs.iter().any(|spec| spec.name == input),
        Some((_, arg)) => arg.trim().is_empty(),
    }
}

/// Slash-command autocomplete state; `items` follows the input text.
#[derive(Default)]
struct Completion {
    items: Vec<Suggestion>,
    selected: usize,
    /// First item shown; the popup scrolls to keep `selected` visible.
    offset: usize,
    /// Esc hides the popup until the input text changes.
    dismissed: bool,
    /// SIM ids for argument completion; `None` until needed or once stale.
    ids: Option<Vec<String>>,
}

impl Completion {
    fn is_open(&self) -> bool {
        !self.dismissed && !self.items.is_empty()
    }

    /// Move the selection one row, wrapping at either end.
    fn step(&mut self, forward: bool) {
        let len = self.items.len();
        if len == 0 {
            return;
        }
        self.selected = if forward {
            (self.selected + 1) % len
        } else {
            (self.selected + len - 1) % len
        };
        if self.selected < self.offset {
            self.offset = self.selected;
        } else if self.selected >= self.offset + POPUP_ROWS {
            self.offset = self.selected + 1 - POPUP_ROWS;
        }
    }
}

/// `❯ /name  args  about`, padded into columns and cut to `cols` cells.
fn popup_row(
    item: &Suggestion,
    selected: bool,
    (name_width, args_width): (usize, usize),
    cols: usize,
    theme: &Theme,
) -> String {
    let pad = |text: &str, width: usize| {
        format!(
            "{text}{}",
            " ".repeat(width.saturating_sub(term::str_width(text)))
        )
    };
    let (marker, style) = if selected {
        ("❯ ", theme.accent)
    } else {
        ("  ", "")
    };
    let mut segments = vec![
        (marker.to_string(), style),
        (pad(&item.name, name_width), style),
    ];
    if args_width > 0 {
        segments.push((format!("  {}", pad(item.args, args_width)), theme.dim));
    }
    if !item.about.is_empty() {
        segments.push((format!("  {}", item.about), theme.dim));
    }
    let mut row = String::new();
    let mut room = cols;
    for (text, style) in segments {
        let text = term::truncate(&text, room);
        room -= term::str_width(&text);
        let _ = write!(row, "{style}{text}{}", theme.reset);
    }
    row
}

struct Status {
    model: Option<String>,
    folder: String,
    branch: Option<String>,
    /// Tokens used and the window of the last turn.
    context: Option<(u32, u32)>,
}

impl Status {
    fn refresh(&mut self, root: &Path) {
        self.model = harness_provider::resolve().map(|resolved| resolved.config.model);
        self.branch = git_branch(root);
    }
}

fn git_branch(root: &Path) -> Option<String> {
    let git = |args: &[&str]| {
        Process::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .filter(|text| !text.is_empty())
    };
    git(&["symbolic-ref", "--short", "-q", "HEAD"])
        .or_else(|| git(&["rev-parse", "--short", "HEAD"]).map(|sha| format!("detached {sha}")))
}

fn display_path(path: &Path) -> String {
    let full = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && full.starts_with(&home) => {
            format!("~{}", &full[home.len()..])
        }
        _ => full,
    }
}

fn tokens(count: u32) -> String {
    if count >= 1000 {
        format!("{:.1}k", f64::from(count) / 1000.0)
    } else {
        count.to_string()
    }
}

struct Worker {
    handle: JoinHandle<Result<ChatOutcome, ChatError>>,
    started: Instant,
}

#[derive(PartialEq, Eq)]
enum Flow {
    Continue,
    Quit,
}

struct App {
    root: PathBuf,
    harness: Option<String>,
    state: chat::ChatState,
    theme: Theme,
    transcript: Transcript,
    input: Input,
    /// Transcript rows hidden below the view; 0 follows the newest output.
    scroll: usize,
    view_height: usize,
    worker: Option<Worker>,
    status: Status,
    quit_armed: Option<Instant>,
    clear_screen: bool,
    completion: Completion,
    recall: Recall,
}

impl App {
    fn new(root: PathBuf, harness: Option<String>, session: Option<String>) -> Self {
        let mut status = Status {
            model: None,
            folder: display_path(&root),
            branch: None,
            context: None,
        };
        status.refresh(&root);
        let mut app = Self {
            root: root.clone(),
            harness,
            state: chat::ChatState::new(&root, session),
            theme: Theme::detect(),
            transcript: Transcript::default(),
            input: Input::default(),
            scroll: 0,
            view_height: 0,
            worker: None,
            status,
            quit_armed: None,
            clear_screen: false,
            completion: Completion::default(),
            recall: Recall::default(),
        };
        app.welcome();
        app
    }

    fn welcome(&mut self) {
        let mut lines = vec![
            "✻ sim_harn chat".to_string(),
            String::new(),
            "/help for commands · ↑ recalls earlier inputs · Ctrl-J for a newline".to_string(),
            format!("cwd: {}", self.status.folder),
        ];
        if self.status.model.is_none() {
            lines.push(
                "no provider: run `sim_harn login anthropic|openai` or export an API key".into(),
            );
        }
        if !self.root.join("harness").is_dir() {
            lines.push("no harness yet; the first turn creates harness/coding-default".into());
        }
        if let Some(session) = &self.state.session {
            lines.push(format!("resuming session {session}"));
        }
        self.transcript.push(Entry::Welcome(lines));
    }

    fn event_loop(&mut self) -> std::io::Result<()> {
        let mut decoder = KeyDecoder::default();
        let mut size = (0, 0);
        let mut dirty = true;
        loop {
            let current = term::size();
            if current != size {
                size = current;
                dirty = true;
            }
            if self.finish_turn() {
                dirty = true;
            }
            if self.quit_armed.is_some_and(|at| at.elapsed() > QUIT_WINDOW) {
                self.quit_armed = None;
                dirty = true;
            }
            if dirty || self.worker.is_some() {
                self.draw(size)?;
                dirty = false;
            }

            let timeout = if self.worker.is_some() { 100 } else { 250 };
            let bytes = match term::read_input(timeout) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
                Err(error) => return Err(error),
            };
            if bytes.is_empty() {
                if let Some(key) = decoder.flush_stale() {
                    if self.handle(key) == Flow::Quit {
                        return Ok(());
                    }
                    dirty = true;
                }
                continue;
            }
            decoder.feed(&bytes);
            while let Some(key) = decoder.next_key() {
                if self.handle(key) == Flow::Quit {
                    return Ok(());
                }
            }
            dirty = true;
        }
    }

    fn handle(&mut self, key: Key) -> Flow {
        let revision = self.input.revision;
        let flow = self.handle_key(key);
        if self.input.revision != revision {
            self.refresh_completion(true);
            // A recalled `/command` is history to send again, not a command
            // being typed: keep ↑/↓ on history rather than the popup.
            if self.recall.showing(self.input.revision).is_some() {
                self.completion.dismissed = true;
            }
        }
        flow
    }

    fn handle_key(&mut self, key: Key) -> Flow {
        if key != Key::Interrupt {
            self.quit_armed = None;
        }
        if self.completion.is_open() {
            match key {
                Key::Up | Key::BackTab => {
                    self.completion.step(false);
                    return Flow::Continue;
                }
                Key::Down => {
                    self.completion.step(true);
                    return Flow::Continue;
                }
                Key::Tab => {
                    self.accept_suggestion();
                    return Flow::Continue;
                }
                Key::Enter => {
                    if enter_completes(&self.input.string(), COMMANDS) {
                        self.accept_suggestion();
                    }
                    return self.submit();
                }
                Key::Escape => {
                    self.completion.dismissed = true;
                    return Flow::Continue;
                }
                _ => {}
            }
        }
        let page = self.view_height.saturating_sub(2).max(1);
        match key {
            Key::Char(c) => self.input.insert(c),
            Key::Paste(text) => self.input.insert_text(&text),
            Key::Enter => return self.submit(),
            Key::Newline => self.input.insert('\n'),
            Key::Backspace => self.input.backspace(),
            Key::Delete => self.input.delete(),
            Key::DeleteWord => self.input.delete_word(),
            Key::ClearLine => drop(self.input.take()),
            Key::Left => self.input.cursor = self.input.cursor.saturating_sub(1),
            Key::Right => self.input.cursor = (self.input.cursor + 1).min(self.input.text.len()),
            Key::Home => self.input.cursor = 0,
            Key::End => self.input.cursor = self.input.text.len(),
            Key::Up => self.recall(true),
            Key::Down => self.recall(false),
            Key::ScrollUp => self.scroll += 1,
            Key::ScrollDown => self.scroll = self.scroll.saturating_sub(1),
            Key::PageUp => self.scroll += page,
            Key::PageDown => self.scroll = self.scroll.saturating_sub(page),
            Key::Escape => self.scroll = 0,
            Key::Redraw => self.clear_screen = true,
            Key::Tab | Key::BackTab => {}
            Key::EndOfInput if self.input.is_empty() => return Flow::Quit,
            Key::EndOfInput => self.input.delete(),
            Key::Interrupt if !self.input.is_empty() => drop(self.input.take()),
            Key::Interrupt => {
                if self.quit_armed.is_some() {
                    return Flow::Quit;
                }
                self.quit_armed = Some(Instant::now());
            }
        }
        Flow::Continue
    }

    /// Replace the input with the selected suggestion's completion.
    fn accept_suggestion(&mut self) {
        if let Some(item) = self.completion.items.get(self.completion.selected) {
            let completion = item.completion.clone();
            self.input.set(&completion);
        }
    }

    /// Show the next older (or newer) history entry, skipping ones equal to
    /// the current input so repeats cost one key press. ↓ past the newest
    /// entry puts the draft back.
    fn recall(&mut self, older: bool) {
        let entries = self.state.history.entries();
        let browsing = self.recall.showing(self.input.revision);
        let current = self.input.string();
        let next = if older {
            (0..browsing.unwrap_or(entries.len()))
                .rev()
                .find(|&index| entries[index] != current)
        } else {
            let Some(index) = browsing else {
                return;
            };
            (index + 1..entries.len()).find(|&index| entries[index] != current)
        };
        match next {
            Some(index) => {
                if browsing.is_none() {
                    self.recall.draft = current;
                }
                self.recall.index = Some(index);
                self.input.set(&entries[index]);
            }
            None if older => return,
            None => {
                self.recall.index = None;
                let draft = std::mem::take(&mut self.recall.draft);
                self.input.set(&draft);
            }
        }
        self.recall.revision = self.input.revision;
    }

    /// Recompute suggestions for the current input. `reset` starts a fresh
    /// filter: first row selected and an Esc dismissal forgotten.
    fn refresh_completion(&mut self, reset: bool) {
        let text = self.input.string();
        let completion = &mut self.completion;
        if completion.ids.is_none() && text.starts_with('/') && text.contains(char::is_whitespace) {
            completion.ids = Some(chat::sim_ids(&self.root));
        }
        completion.items = suggestions(&text, COMMANDS, completion.ids.as_deref().unwrap_or(&[]));
        if reset || completion.selected >= completion.items.len() {
            completion.selected = 0;
            completion.offset = 0;
        }
        if reset {
            completion.dismissed = false;
        }
    }

    fn submit(&mut self) -> Flow {
        // One turn at a time: Enter keeps the draft until the agent replies.
        if self.worker.is_some() {
            return Flow::Continue;
        }
        let text = self.input.take();
        let raw = text.trim();
        if raw.is_empty() {
            return Flow::Continue;
        }
        self.recall = Recall::default();
        self.scroll = 0;
        let expanded = match self.state.history.expand(raw) {
            Ok(prompt) => prompt,
            Err(message) => {
                self.transcript.push(Entry::User(raw.to_string()));
                self.transcript.push(Entry::Note(message));
                return Flow::Continue;
            }
        };
        let prompt = expanded.as_str();
        // Commands may add or remove SIM records; reload ids when next needed.
        self.completion.ids = None;
        match chat::command(prompt, &self.root, &mut self.state) {
            Command::Exit => return Flow::Quit,
            Command::NewSession => {
                self.status.context = None;
                self.transcript.clear();
                self.welcome();
                self.transcript.push(Entry::Note("new session".into()));
            }
            Command::Output(mut output) => {
                self.transcript.push(Entry::User(prompt.to_string()));
                if prompt == "/help" {
                    output.newline().push(Tone::Dim, KEYS_HELP);
                }
                self.transcript.push(Entry::Output(output));
            }
            Command::Prompt => {
                self.transcript.push(Entry::User(prompt.to_string()));
                let root = self.root.clone();
                let harness = self.harness.clone();
                let session = self.state.session.clone();
                let prompt = prompt.to_string();
                let handle = std::thread::spawn(move || {
                    harness_daemon::chat_once(
                        &root,
                        &prompt,
                        session.as_deref(),
                        harness.as_deref(),
                        true,
                    )
                });
                self.worker = Some(Worker {
                    handle,
                    started: Instant::now(),
                });
            }
        }
        Flow::Continue
    }

    /// Collect a finished turn into the transcript. True when one landed.
    fn finish_turn(&mut self) -> bool {
        if !self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.handle.is_finished())
        {
            return false;
        }
        let worker = self.worker.take().expect("finished worker");
        match worker.handle.join() {
            Ok(Ok(outcome)) => {
                chat::record_turn(&mut self.state, &outcome);
                self.status.context = Some((outcome.context_tokens, outcome.context_window));
                match &outcome.text {
                    Some(text) => self.transcript.push(Entry::Assistant(text.clone())),
                    None => self.transcript.push(Entry::Note(outcome.reason.clone())),
                }
                self.transcript
                    .push(Entry::Summary(chat::turn_summary(&outcome)));
            }
            Ok(Err(error)) => self.transcript.push(Entry::Error(error.to_string())),
            Err(_) => self
                .transcript
                .push(Entry::Error("the chat turn panicked".into())),
        }
        self.status.refresh(&self.root);
        self.completion.ids = None;
        self.refresh_completion(false);
        self.scroll = 0;
        true
    }

    fn draw(&mut self, (cols, rows): (usize, usize)) -> std::io::Result<()> {
        let input_width = cols.saturating_sub(2).max(1);
        let (input_rows, (cursor_row, cursor_col)) = self.input.layout(input_width);
        let shown_input = input_rows.len().min(MAX_INPUT_ROWS);
        let input_start = (cursor_row + 1).saturating_sub(shown_input);
        let activity = self.activity_line();
        let popup = self.popup_lines(cols);
        let chrome = activity.is_some() as usize + 1 + shown_input + 1 + popup.len().max(1);
        let view = rows.saturating_sub(chrome);
        self.view_height = view;

        let mut frame = String::from("\x1b[?2026h\x1b[?25l");
        if std::mem::take(&mut self.clear_screen) {
            frame.push_str("\x1b[2J");
        }
        let mut row = 0;
        let mut put = |frame: &mut String, content: &str| {
            row += 1;
            if row <= rows {
                let _ = write!(frame, "\x1b[{row};1H\x1b[2K{content}\x1b[0m");
            }
        };

        let transcript = self.transcript.rows(cols, &self.theme);
        self.scroll = self.scroll.min(transcript.len().saturating_sub(view));
        let end = transcript.len() - self.scroll;
        let start = end.saturating_sub(view);
        let visible = &transcript[start..end];
        for index in 0..view {
            put(&mut frame, visible.get(index).map_or("", String::as_str));
        }

        let theme = &self.theme;
        if let Some(line) = &activity {
            put(&mut frame, line);
        }
        put(&mut frame, &self.rule(cols));
        let input_top = view + activity.is_some() as usize + 2;
        for (offset, text) in input_rows[input_start..input_start + shown_input]
            .iter()
            .enumerate()
        {
            let lead = if input_start + offset == 0 {
                format!("{}{}> {}", theme.user, theme.bold, theme.reset)
            } else {
                "  ".to_string()
            };
            let body = if self.input.is_empty() {
                let hint = if self.worker.is_some() {
                    "the agent is working; type your next message"
                } else {
                    "Ask the agent anything · /help for commands"
                };
                format!(
                    "{}{}{}",
                    theme.dim,
                    term::truncate(hint, input_width),
                    theme.reset
                )
            } else {
                format!("{}{text}{}", theme.user, theme.reset)
            };
            put(&mut frame, &format!("{lead}{body}"));
        }
        put(&mut frame, &format!("{}{}", theme.dim, "─".repeat(cols)));
        if popup.is_empty() {
            put(&mut frame, &self.status_line(cols));
        }
        for line in &popup {
            put(&mut frame, line);
        }

        let cursor_line = (input_top + cursor_row - input_start).min(rows);
        let _ = write!(
            frame,
            "\x1b[{cursor_line};{}H\x1b[?25h\x1b[?2026l",
            (cursor_col + 3).min(cols)
        );
        let mut out = std::io::stdout().lock();
        out.write_all(frame.as_bytes())?;
        out.flush()
    }

    fn activity_line(&self) -> Option<String> {
        let theme = &self.theme;
        let quit = self
            .quit_armed
            .map(|_| format!("{}Press Ctrl-C again to quit{}", theme.dim, theme.reset));
        let Some(worker) = &self.worker else {
            return quit;
        };
        let elapsed = worker.started.elapsed();
        let spin = SPINNER[(elapsed.as_millis() / 120) as usize % SPINNER.len()];
        let mut line = format!(
            "{}{spin} Working…{} {}{}s{}",
            theme.accent,
            theme.reset,
            theme.dim,
            elapsed.as_secs(),
            theme.reset
        );
        if let Some(quit) = quit {
            let _ = write!(line, " {}·{} {quit}", theme.dim, theme.reset);
        }
        Some(line)
    }

    /// The rule above the prompt; it says so when the view is scrolled up.
    fn rule(&self, cols: usize) -> String {
        let theme = &self.theme;
        if self.scroll == 0 {
            return format!("{}{}", theme.dim, "─".repeat(cols));
        }
        let label = format!(" ↓ {} more lines · PgDn or Esc ", self.scroll);
        let label = term::truncate(&label, cols.saturating_sub(4));
        let tail = cols.saturating_sub(2 + term::str_width(&label));
        format!(
            "{}──{}{label}{}{}{}",
            theme.dim,
            theme.warn,
            theme.reset,
            theme.dim,
            "─".repeat(tail)
        )
    }

    /// Autocomplete rows shown in place of the status bar; empty while the
    /// popup is closed.
    fn popup_lines(&self, cols: usize) -> Vec<String> {
        let completion = &self.completion;
        if !completion.is_open() {
            return Vec::new();
        }
        let column =
            |width: fn(&Suggestion) -> usize| completion.items.iter().map(width).max().unwrap_or(0);
        let widths = (
            column(|item| term::str_width(&item.name)),
            column(|item| term::str_width(item.args)),
        );
        completion
            .items
            .iter()
            .enumerate()
            .skip(completion.offset)
            .take(POPUP_ROWS)
            .map(|(index, item)| {
                popup_row(
                    item,
                    index == completion.selected,
                    widths,
                    cols,
                    &self.theme,
                )
            })
            .collect()
    }

    /// `model · folder · branch` on the left, context usage on the right.
    fn status_line(&self, cols: usize) -> String {
        let theme = &self.theme;
        let model = self.status.model.as_deref().unwrap_or("no provider");
        let branch = self
            .status
            .branch
            .as_deref()
            .map(|branch| format!("⎇ {branch}"));
        let (context, context_style) = match self.status.context {
            Some((used, window)) => {
                let percent = used.saturating_mul(100).checked_div(window).unwrap_or(100);
                let style = match percent {
                    0..=59 => theme.ok,
                    60..=84 => theme.warn,
                    _ => theme.error,
                };
                let text = format!("ctx {}/{} {percent}%", tokens(used), tokens(window));
                (text, style)
            }
            None => ("ctx –".to_string(), theme.dim),
        };

        let separator = " · ";
        let separator_width = term::str_width(separator);
        let context_width = term::str_width(&context);
        // Everything but the folder: padding, model, branch, a two-cell gap,
        // and the context readout. The folder takes what is left.
        let fixed = 1
            + term::str_width(model)
            + branch
                .as_ref()
                .map_or(0, |branch| separator_width + term::str_width(branch))
            + 2
            + context_width
            + 1;
        let folder_room = cols.saturating_sub(fixed + separator_width);
        let folder =
            (folder_room >= 6).then(|| term::truncate_left(&self.status.folder, folder_room));

        let mut left = format!(" {}{model}{}", theme.accent, theme.reset);
        let mut left_width = 1 + term::str_width(model);
        for segment in [folder, branch].into_iter().flatten() {
            let _ = write!(left, "{}{separator}{}{segment}", theme.dim, theme.reset);
            left_width += separator_width + term::str_width(&segment);
        }
        if left_width + 2 + context_width + 1 > cols {
            let plain = format!(" {model} · {context}");
            return format!("{}{}", theme.dim, term::truncate(&plain, cols));
        }
        let gap = cols - left_width - context_width - 1;
        format!(
            "{left}{}{context_style}{context}{} ",
            " ".repeat(gap),
            theme.reset
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_layout_tracks_cursor_across_wraps_and_newlines() {
        let mut input = Input::default();
        input.insert_text("abcd\r\nef");
        assert_eq!(
            input.layout(3),
            (vec!["abc".into(), "d".into(), "ef".into()], (2, 2))
        );
        input.cursor = 3;
        assert_eq!(input.layout(3).1, (1, 0));
        input.cursor = 4;
        assert_eq!(input.layout(3).1, (1, 1));

        let mut full = Input::default();
        full.insert_text("abc");
        assert_eq!(full.layout(3), (vec!["abc".into(), String::new()], (1, 0)));
    }

    #[test]
    fn delete_word_removes_the_previous_word_and_its_gap() {
        let mut input = Input::default();
        input.insert_text("fix the  test");
        input.cursor = 9;
        input.delete_word();
        assert_eq!(input.text.iter().collect::<String>(), "fix test");
        assert_eq!(input.cursor, 4);
    }

    const SPECS: &[CommandSpec] = &[
        CommandSpec {
            name: "/help",
            args: "",
            about: "show commands",
            takes_sim_id: false,
        },
        CommandSpec {
            name: "/sim",
            args: "[id]",
            about: "show a SIM record",
            takes_sim_id: true,
        },
        CommandSpec {
            name: "/sims",
            args: "",
            about: "list SIM records",
            takes_sim_id: false,
        },
    ];

    fn names(items: &[Suggestion]) -> Vec<&str> {
        items.iter().map(|item| item.name.as_str()).collect()
    }

    #[test]
    fn bare_slash_lists_every_command_and_prefixes_filter() {
        assert_eq!(
            names(&suggestions("/", SPECS, &[])),
            ["/help", "/sim", "/sims"]
        );
        assert_eq!(names(&suggestions("/si", SPECS, &[])), ["/sim", "/sims"]);
        assert_eq!(names(&suggestions("/sims", SPECS, &[])), ["/sims"]);
        assert!(suggestions("/x", SPECS, &[]).is_empty());
    }

    #[test]
    fn ids_complete_after_a_command_that_takes_one() {
        let ids = vec!["abc1".to_string(), "abd2".to_string(), "x9".to_string()];
        assert_eq!(
            names(&suggestions("/sim ", SPECS, &ids)),
            ["abc1", "abd2", "x9"]
        );
        let matches = suggestions("/sim ab", SPECS, &ids);
        assert_eq!(names(&matches), ["abc1", "abd2"]);
        assert_eq!(matches[0].completion, "/sim abc1");
        assert!(suggestions("/help ", SPECS, &ids).is_empty());
        assert!(suggestions("/sim abc1 more", SPECS, &ids).is_empty());
    }

    #[test]
    fn no_suggestions_for_plain_or_multi_line_input() {
        let ids = vec!["abc1".to_string()];
        assert!(suggestions("", SPECS, &ids).is_empty());
        assert!(suggestions("hello /sim", SPECS, &ids).is_empty());
        assert!(suggestions("/s\nmore", SPECS, &ids).is_empty());
        assert!(suggestions("/sim \n", SPECS, &ids).is_empty());
    }

    #[test]
    fn tab_completion_adds_a_space_only_for_commands_with_args() {
        assert_eq!(suggestions("/he", SPECS, &[])[0].completion, "/help");
        assert_eq!(suggestions("/si", SPECS, &[])[0].completion, "/sim ");
        assert_eq!(suggestions("/si", SPECS, &[])[1].completion, "/sims");
    }

    #[test]
    fn enter_submits_full_commands_and_completes_partial_ones() {
        assert!(enter_completes("/he", SPECS));
        assert!(!enter_completes("/help", SPECS));
        assert!(enter_completes("/sim ", SPECS));
        assert!(!enter_completes("/sim abc", SPECS));
    }

    #[test]
    fn selection_wraps_and_scrolls_into_view() {
        let item = suggestions("/help", SPECS, &[]).remove(0);
        let mut completion = Completion {
            items: vec![item; POPUP_ROWS + 2],
            ..Completion::default()
        };
        completion.step(false);
        assert_eq!(
            (completion.selected, completion.offset),
            (POPUP_ROWS + 1, 2)
        );
        completion.step(true);
        assert_eq!((completion.selected, completion.offset), (0, 0));
    }
}
