//! Terminal primitives for the full-screen chat: raw mode, window size, key
//! decoding, display width. libc only; the workspace builds offline.

use std::io::Write;

const ENTER_SCREEN: &str = "\x1b[?1049h\x1b[?2004h\x1b[H\x1b[2J";
const LEAVE_SCREEN: &str = "\x1b[0m\x1b[?2004l\x1b[?25h\x1b[?1049l";

/// Raw input, alternate screen, bracketed paste. Restored on drop and before
/// a panic message prints, so a crash never leaves the shell in raw mode.
pub struct Screen {
    original: libc::termios,
}

impl Screen {
    pub fn enter() -> std::io::Result<Self> {
        // SAFETY: tcgetattr fills the zeroed struct; we check its result.
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut raw = original;
        // SAFETY: `raw` is a valid termios copied from the terminal.
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // A panicking chat worker is reported in the transcript; only a
            // main-thread panic ends the session.
            if std::thread::current().name() == Some("main") {
                restore(&original);
            }
            previous(info);
        }));
        let mut out = std::io::stdout();
        out.write_all(ENTER_SCREEN.as_bytes())?;
        out.flush()?;
        Ok(Self { original })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        restore(&self.original);
        drop(std::panic::take_hook());
    }
}

fn restore(original: &libc::termios) {
    let mut out = std::io::stdout();
    let _ = out.write_all(LEAVE_SCREEN.as_bytes());
    let _ = out.flush();
    // SAFETY: `original` came from tcgetattr on the same descriptor.
    unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, original) };
}

/// `(columns, rows)`; 80x24 when the terminal does not say.
pub fn size() -> (usize, usize) {
    // SAFETY: TIOCGWINSZ writes a winsize into the zeroed struct.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 && ws.ws_row > 0 {
        (ws.ws_col as usize, ws.ws_row as usize)
    } else {
        (80, 24)
    }
}

/// Wait up to `timeout_ms` for input and return whatever bytes are ready.
/// An empty result means the wait timed out.
pub fn read_input(timeout_ms: i32) -> std::io::Result<Vec<u8>> {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(&mut fd, 1, timeout_ms) };
    if ready < 0 {
        let error = std::io::Error::last_os_error();
        // A resize (SIGWINCH) interrupts poll; the caller re-reads the size.
        if error.kind() == std::io::ErrorKind::Interrupted {
            return Ok(Vec::new());
        }
        return Err(error);
    }
    if ready == 0 {
        return Ok(Vec::new());
    }
    let mut buf = [0u8; 4096];
    // SAFETY: `buf` is valid for `buf.len()` bytes.
    let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if n == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(buf[..n as usize].to_vec())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Paste(String),
    Enter,
    /// Ctrl-J or Alt-Enter: a line break inside the prompt.
    Newline,
    Backspace,
    Delete,
    DeleteWord,
    ClearLine,
    Left,
    Right,
    Up,
    Down,
    /// Shift/Ctrl/Alt-↑, or one line of a mouse-wheel burst.
    ScrollUp,
    /// Shift/Ctrl/Alt-↓, or one line of a mouse-wheel burst.
    ScrollDown,
    Home,
    End,
    PageUp,
    PageDown,
    Redraw,
    Interrupt,
    EndOfInput,
    Escape,
    Tab,
    /// Shift-Tab.
    BackTab,
}

enum Parse {
    Key(Key, usize),
    Skip(usize),
    Incomplete,
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Byte stream to keys. Escape sequences and UTF-8 may split across reads,
/// so partial input waits in the buffer.
#[derive(Default)]
pub struct KeyDecoder {
    buf: Vec<u8>,
    /// Scroll keys from a wheel burst, delivered before `buf`.
    wheel: std::collections::VecDeque<Key>,
}

impl KeyDecoder {
    pub fn feed(&mut self, bytes: &[u8]) {
        if self.buf.is_empty() {
            if let Some((key, lines)) = wheel_burst(bytes) {
                self.wheel.extend(std::iter::repeat_n(key, lines));
                return;
            }
        }
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_key(&mut self) -> Option<Key> {
        if let Some(key) = self.wheel.pop_front() {
            return Some(key);
        }
        loop {
            if self.buf.is_empty() {
                return None;
            }
            match parse(&self.buf) {
                Parse::Key(key, used) => {
                    self.buf.drain(..used);
                    return Some(key);
                }
                Parse::Skip(used) => {
                    self.buf.drain(..used);
                }
                Parse::Incomplete => return None,
            }
        }
    }

    /// Called when a read times out: a lone ESC is the Escape key, any other
    /// stale fragment is noise. An unfinished paste keeps waiting.
    pub fn flush_stale(&mut self) -> Option<Key> {
        if self.buf.starts_with(PASTE_START) {
            return None;
        }
        let lone_escape = self.buf == [0x1b];
        self.buf.clear();
        lone_escape.then_some(Key::Escape)
    }
}

/// Terminals that turn the mouse wheel into arrow keys on the alternate
/// screen send several per notch in one write; a key press sends one. A read
/// holding only two or more identical ↑ or ↓ sequences is a wheel scroll:
/// the scroll key and how many lines.
fn wheel_burst(bytes: &[u8]) -> Option<(Key, usize)> {
    if bytes.len() < 6 || !bytes.len().is_multiple_of(3) {
        return None;
    }
    let key = match &bytes[..3] {
        b"\x1b[A" | b"\x1bOA" => Key::ScrollUp,
        b"\x1b[B" | b"\x1bOB" => Key::ScrollDown,
        _ => return None,
    };
    bytes
        .chunks(3)
        .all(|chunk| chunk == &bytes[..3])
        .then_some((key, bytes.len() / 3))
}

fn parse(buf: &[u8]) -> Parse {
    let key = |key, used| Parse::Key(key, used);
    match buf[0] {
        0x1b => parse_escape(buf),
        b'\r' => key(Key::Enter, 1),
        b'\t' => key(Key::Tab, 1),
        b'\n' => key(Key::Newline, 1),
        0x7f | 0x08 => key(Key::Backspace, 1),
        0x01 => key(Key::Home, 1),
        0x03 => key(Key::Interrupt, 1),
        0x04 => key(Key::EndOfInput, 1),
        0x05 => key(Key::End, 1),
        0x0c => key(Key::Redraw, 1),
        0x15 => key(Key::ClearLine, 1),
        0x17 => key(Key::DeleteWord, 1),
        byte if byte < 0x20 => Parse::Skip(1),
        lead => {
            let len = match lead {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => return Parse::Skip(1),
            };
            if buf.len() < len {
                return Parse::Incomplete;
            }
            match std::str::from_utf8(&buf[..len]) {
                Ok(text) => key(Key::Char(text.chars().next().unwrap_or(' ')), len),
                Err(_) => Parse::Skip(1),
            }
        }
    }
}

fn parse_escape(buf: &[u8]) -> Parse {
    let Some(&kind) = buf.get(1) else {
        return Parse::Incomplete;
    };
    match kind {
        b'[' => parse_csi(buf),
        b'O' => match buf.get(2) {
            None => Parse::Incomplete,
            Some(b'A') => Parse::Key(Key::Up, 3),
            Some(b'B') => Parse::Key(Key::Down, 3),
            Some(b'C') => Parse::Key(Key::Right, 3),
            Some(b'D') => Parse::Key(Key::Left, 3),
            Some(b'H') => Parse::Key(Key::Home, 3),
            Some(b'F') => Parse::Key(Key::End, 3),
            Some(_) => Parse::Skip(3),
        },
        b'\r' => Parse::Key(Key::Newline, 2),
        0x7f => Parse::Key(Key::DeleteWord, 2),
        _ => Parse::Key(Key::Escape, 1),
    }
}

fn parse_csi(buf: &[u8]) -> Parse {
    let Some(end) = buf[2..]
        .iter()
        .position(|byte| (0x40..=0x7e).contains(byte))
        .map(|offset| offset + 2)
    else {
        // Real CSI sequences are short; a long run is garbage.
        return if buf.len() > 32 {
            Parse::Skip(buf.len())
        } else {
            Parse::Incomplete
        };
    };
    let used = end + 1;
    if buf.starts_with(PASTE_START) {
        let body = &buf[used..];
        return match body.windows(PASTE_END.len()).position(|w| w == PASTE_END) {
            Some(stop) => Parse::Key(
                Key::Paste(String::from_utf8_lossy(&body[..stop]).into_owned()),
                used + stop + PASTE_END.len(),
            ),
            None => Parse::Incomplete,
        };
    }
    // Modifiers (`1;5C`, `3;2~`) do not change what these keys mean here,
    // except on ↑/↓: plain arrows recall input history, modified ones scroll.
    let params = &buf[2..end];
    let modified = params.contains(&b';');
    let first = params.split(|&byte| byte == b';').next().unwrap_or(&[]);
    let key = match (buf[end], first) {
        (b'A', _) if modified => Key::ScrollUp,
        (b'B', _) if modified => Key::ScrollDown,
        (b'A', _) => Key::Up,
        (b'B', _) => Key::Down,
        (b'C', _) => Key::Right,
        (b'D', _) => Key::Left,
        (b'H', _) => Key::Home,
        (b'F', _) => Key::End,
        (b'Z', _) => Key::BackTab,
        (b'~', b"1" | b"7") => Key::Home,
        (b'~', b"4" | b"8") => Key::End,
        (b'~', b"3") => Key::Delete,
        (b'~', b"5") => Key::PageUp,
        (b'~', b"6") => Key::PageDown,
        _ => return Parse::Skip(used),
    };
    Parse::Key(key, used)
}

/// Terminal cells a character occupies. Covers combining marks, zero-width
/// joiners, CJK, and emoji; good enough without a Unicode table crate.
pub fn char_width(c: char) -> usize {
    match c as u32 {
        0..=0x1f | 0x7f..=0x9f => 0,
        0x300..=0x36f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

pub fn str_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Longest prefix that fits `width` cells, with `…` when anything was cut.
pub fn truncate(text: &str, width: usize) -> String {
    if str_width(text) <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = char_width(c);
        if used + w > width - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Longest suffix that fits `width` cells, with a leading `…` when cut.
pub fn truncate_left(text: &str, width: usize) -> String {
    if str_width(text) <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut kept = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        let w = char_width(c);
        if used + w > width - 1 {
            break;
        }
        kept.push(c);
        used += w;
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

/// Word-wrap one logical line (no `\n`) into rows of at most `width` cells.
/// Words longer than a row break mid-word. An empty line is one empty row.
pub fn wrap(line: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut used = 0;
    for piece in line.split_inclusive(' ') {
        let word_width = str_width(piece.trim_end_matches(' '));
        if used + word_width > width && !current.is_empty() {
            rows.push(current.trim_end_matches(' ').to_string());
            current.clear();
            used = 0;
        }
        if used + word_width <= width {
            current.push_str(piece);
            used += str_width(piece);
            continue;
        }
        for c in piece.chars() {
            let w = char_width(c);
            if used + w > width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += w;
        }
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current.trim_end_matches(' ').to_string());
    }
    rows
}

/// Model and tool text may carry escape sequences or other control bytes;
/// none of them may reach the terminal. Tabs become spaces.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if char_width(c) == 0 && (c as u32) < 0xa0 => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> Vec<Key> {
        let mut decoder = KeyDecoder::default();
        decoder.feed(bytes);
        std::iter::from_fn(|| decoder.next_key()).collect()
    }

    #[test]
    fn decodes_keys_split_across_reads() {
        let mut decoder = KeyDecoder::default();
        decoder.feed(b"a\x1b[");
        assert_eq!(decoder.next_key(), Some(Key::Char('a')));
        assert_eq!(decoder.next_key(), None);
        decoder.feed(b"5~\xc3");
        assert_eq!(decoder.next_key(), Some(Key::PageUp));
        assert_eq!(decoder.next_key(), None);
        decoder.feed(b"\xa9");
        assert_eq!(decoder.next_key(), Some(Key::Char('é')));
    }

    #[test]
    fn decodes_paste_and_modified_arrows() {
        assert_eq!(
            decode(b"\x1b[200~line one\r\nline two\x1b[201~\x1b[1;5C\x1b[3~"),
            vec![
                Key::Paste("line one\r\nline two".into()),
                Key::Right,
                Key::Delete
            ]
        );
    }

    #[test]
    fn modified_arrows_and_wheel_bursts_scroll() {
        assert_eq!(
            decode(b"\x1b[A\x1b[1;2A\x1b[1;5B"),
            vec![Key::Up, Key::ScrollUp, Key::ScrollDown]
        );
        assert_eq!(decode(b"\x1bOA"), vec![Key::Up]);
        assert_eq!(
            decode(b"\x1b[B\x1b[B\x1b[B"),
            vec![Key::ScrollDown, Key::ScrollDown, Key::ScrollDown]
        );
        // Mixed input is typed keys, not a wheel.
        assert_eq!(decode(b"\x1b[A\x1b[B"), vec![Key::Up, Key::Down]);
    }

    #[test]
    fn lone_escape_resolves_on_timeout_but_open_paste_waits() {
        let mut decoder = KeyDecoder::default();
        decoder.feed(b"\x1b");
        assert_eq!(decoder.next_key(), None);
        assert_eq!(decoder.flush_stale(), Some(Key::Escape));

        decoder.feed(b"\x1b[200~partial");
        assert_eq!(decoder.next_key(), None);
        assert_eq!(decoder.flush_stale(), None);
        decoder.feed(b" paste\x1b[201~");
        assert_eq!(decoder.next_key(), Some(Key::Paste("partial paste".into())));
    }

    #[test]
    fn decodes_tab_and_back_tab() {
        assert_eq!(
            decode(b"\t\x1b[Za"),
            vec![Key::Tab, Key::BackTab, Key::Char('a')]
        );
    }

    #[test]
    fn wraps_on_words_and_breaks_long_words() {
        assert_eq!(
            wrap("the quick brown fox", 10),
            vec!["the quick", "brown fox"]
        );
        assert_eq!(wrap("abcdefghij kl", 4), vec!["abcd", "efgh", "ij", "kl"]);
        assert_eq!(wrap("", 10), vec![""]);
        assert_eq!(wrap("日本語テキスト", 6), vec!["日本語", "テキス", "ト"]);
    }

    #[test]
    fn sanitize_strips_terminal_control() {
        assert_eq!(sanitize("a\x1b[2Jb\tc\r\n"), "a[2Jb    c\n");
    }

    #[test]
    fn truncation_respects_cell_width() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate_left("/home/me/project", 8), "…project");
        assert_eq!(truncate("short", 10), "short");
    }
}
