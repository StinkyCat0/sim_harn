//! Markdown-to-ANSI rendering for model replies in the chat transcript.
//!
//! Deliberately small: the block and inline subset models actually emit,
//! rendered into self-contained styled rows that never exceed a given width.

use std::mem::take;

use crate::term::char_width;

/// ANSI style prefixes. `text` is the base style of ordinary reply text.
pub struct Palette {
    pub text: &'static str,
    pub bold: &'static str,
    pub italic: &'static str,
    /// Inline code and fenced code block body.
    pub code: &'static str,
    pub heading: &'static str,
    /// Bullets, quote bars, rules, fence labels, table borders.
    pub dim: &'static str,
    pub link: &'static str,
    pub reset: &'static str,
}

/// Deepest block nesting (quotes, list items) rendered structurally; deeper
/// content falls back to plain paragraphs so hostile input cannot blow the stack.
const MAX_BLOCK_DEPTH: usize = 16;
/// Deepest inline nesting (emphasis, link text) parsed structurally.
const MAX_INLINE_DEPTH: usize = 16;

/// Style flags of one rendered character; mapped to palette escapes at output.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    heading: bool,
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
    dim: bool,
}

const PLAIN: Style = Style {
    heading: false,
    bold: false,
    italic: false,
    code: false,
    link: false,
    dim: false,
};
const DIM: Style = Style { dim: true, ..PLAIN };
const CODE: Style = Style {
    code: true,
    ..PLAIN
};

/// One visible character with its style.
type Cell = (char, Style);
/// One display row before escapes are applied.
type Row = Vec<Cell>;

/// Render markdown `text` (already sanitized: only printable chars and '\n') into display rows.
/// Every returned row is self-contained: it starts with the styles it needs and ends with `palette.reset`,
/// and its VISIBLE width (escapes excluded, measured with term::str_width) is <= `width`.
pub fn render(text: &str, width: usize, palette: &Palette) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut rows = blocks(&lines, width.max(1), 0);
    while rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    let lead = rows.iter().take_while(|row| row.is_empty()).count();
    rows.drain(..lead);
    rows.iter().map(|row| finish(row, palette)).collect()
}

/// Apply palette escapes: every style change emits `reset + text + flags`.
fn finish(row: &[Cell], palette: &Palette) -> String {
    let mut out = String::new();
    let mut current = None;
    for &(c, style) in row {
        if current != Some(style) {
            out.push_str(palette.reset);
            out.push_str(palette.text);
            for (on, code) in [
                (style.heading, palette.heading),
                (style.bold, palette.bold),
                (style.italic, palette.italic),
                (style.code, palette.code),
                (style.link, palette.link),
                (style.dim, palette.dim),
            ] {
                if on {
                    out.push_str(code);
                }
            }
            current = Some(style);
        }
        out.push(c);
    }
    out.push_str(palette.reset);
    out
}

/// Render a sequence of block-level lines. Blank lines between blocks collapse
/// to one empty row, except between consecutive list items.
fn blocks(lines: &[&str], width: usize, depth: usize) -> Vec<Row> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut gap = false;
    let mut after_list = false;
    while i < lines.len() {
        if is_blank(lines[i]) {
            gap = true;
            i += 1;
            continue;
        }
        let (rows, next, list) = block(lines, i, width, depth);
        if gap && !out.is_empty() && !(list && after_list) {
            out.push(Row::new());
        }
        out.extend(rows);
        i = next;
        gap = false;
        after_list = list;
    }
    out
}

/// Render the block starting at non-blank line `i`: its rows, the index of the
/// first line after it, and whether it was a list item.
fn block(lines: &[&str], i: usize, width: usize, depth: usize) -> (Vec<Row>, usize, bool) {
    let line = lines[i];
    if let Some(fence) = fence_open(line) {
        let (rows, next) = code_block(lines, i, &fence, width);
        return (rows, next, false);
    }
    if let Some(text) = heading(line) {
        let mut cells = Vec::new();
        let style = Style {
            heading: true,
            bold: true,
            ..PLAIN
        };
        inline(&chars(text), style, 0, &mut cells);
        return (wrap_cells(&cells, width), i + 1, false);
    }
    if is_rule(line) {
        return (vec![vec![('─', DIM); width]], i + 1, false);
    }
    let nested = depth < MAX_BLOCK_DEPTH;
    if nested && is_quote(line) {
        let (rows, next) = quote(lines, i, width, depth);
        return (rows, next, false);
    }
    if nested {
        if let Some(item) = list_item(line) {
            let (rows, next) = list(lines, i, &item, width, depth);
            return (rows, next, true);
        }
    }
    if table_start(lines, i) {
        let (rows, next) = table(lines, i, width);
        return (rows, next, false);
    }
    let mut j = i + 1;
    while j < lines.len() && !is_blank(lines[j]) && !is_block_start(lines, j) {
        j += 1;
    }
    let text = lines[i..j]
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let mut cells = Vec::new();
    inline(&chars(&text), PLAIN, 0, &mut cells);
    (wrap_cells(&cells, width), j, false)
}

/// Whether line `j` starts a block that interrupts a paragraph.
fn is_block_start(lines: &[&str], j: usize) -> bool {
    let line = lines[j];
    fence_open(line).is_some()
        || heading(line).is_some()
        || is_rule(line)
        || is_quote(line)
        || list_item(line).is_some_and(|item| item.interrupts)
        || table_start(lines, j)
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Leading spaces (tabs are already expanded by sanitizing).
fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// `line` without up to `n` leading spaces.
fn strip_indent(line: &str, n: usize) -> &str {
    &line[indent_of(line).min(n)..]
}

fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}

fn row_width(cells: &[Cell]) -> usize {
    cells.iter().map(|&(c, _)| char_width(c)).sum()
}

/// Render nested block content behind a prefix (list marker, quote bar):
/// `first` on the first row, `rest` on the others. Empty rows keep only the
/// prefix's non-space part. Without room for the prefix it is dropped.
fn prefixed(lines: &[&str], width: usize, depth: usize, first: &[Cell], rest: &[Cell]) -> Vec<Row> {
    let pad = row_width(first).max(row_width(rest));
    if pad >= width {
        return blocks(lines, width, depth + 1);
    }
    let inner = blocks(lines, width - pad, depth + 1);
    if inner.is_empty() {
        return vec![trim_spaces(first)];
    }
    inner
        .into_iter()
        .enumerate()
        .map(|(k, row)| {
            let prefix = if k == 0 { first } else { rest };
            if row.is_empty() {
                return trim_spaces(prefix);
            }
            let mut out = prefix.to_vec();
            out.extend(row);
            out
        })
        .collect()
}

/// `cells` without trailing spaces.
fn trim_spaces(cells: &[Cell]) -> Row {
    let keep = cells.len() - cells.iter().rev().take_while(|cell| cell.0 == ' ').count();
    cells[..keep].to_vec()
}

/// Span-aware word wrap: words break at spaces, words wider than a row break
/// char-wise, and characters wider than the whole row are dropped.
fn wrap_cells(cells: &[Cell], width: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut row = Row::new();
    let mut used = 0;
    let mut space: &[Cell] = &[];
    let mut i = 0;
    while i < cells.len() {
        let is_space = cells[i].0 == ' ';
        let len = cells[i..]
            .iter()
            .take_while(|cell| (cell.0 == ' ') == is_space)
            .count();
        let token = &cells[i..i + len];
        i += len;
        if is_space {
            if !row.is_empty() {
                space = token;
            }
            continue;
        }
        let word = row_width(token);
        let gap = row_width(space);
        if !row.is_empty() && used + gap + word > width {
            rows.push(take(&mut row));
            used = 0;
        }
        if !row.is_empty() {
            row.extend_from_slice(space);
            used += gap;
        }
        space = &[];
        if used + word <= width {
            row.extend_from_slice(token);
            used += word;
            continue;
        }
        for &(c, style) in token {
            let w = char_width(c);
            if w > width {
                continue;
            }
            if used + w > width {
                rows.push(take(&mut row));
                used = 0;
            }
            row.push((c, style));
            used += w;
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// Break `cells` char-wise into rows of at most `width` cells, keeping every
/// space; characters wider than the whole row are dropped.
fn hard_break(cells: &[Cell], width: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut row = Row::new();
    let mut used = 0;
    for &(c, style) in cells {
        let w = char_width(c);
        if w > width {
            continue;
        }
        if used + w > width {
            rows.push(take(&mut row));
            used = 0;
        }
        row.push((c, style));
        used += w;
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// An opening code fence.
struct Fence<'a> {
    marker: char,
    len: usize,
    indent: usize,
    label: &'a str,
}

fn fence_open(line: &str) -> Option<Fence<'_>> {
    let indent = indent_of(line);
    let t = &line[indent..];
    let marker = t.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = t.chars().take_while(|&c| c == marker).count();
    if len < 3 {
        return None;
    }
    let info = t[len..].trim();
    if marker == '`' && info.contains('`') {
        return None;
    }
    let label = info.split_whitespace().next().unwrap_or("");
    Some(Fence {
        marker,
        len,
        indent,
        label,
    })
}

fn fence_close(line: &str, fence: &Fence) -> bool {
    let t = line.trim();
    t.len() >= fence.len && t.chars().all(|c| c == fence.marker)
}

/// Fenced code: optional dim language label row, then each line in code style,
/// indented two cells and hard-broken (never word-wrapped). An unclosed fence
/// runs to the end.
fn code_block(lines: &[&str], i: usize, fence: &Fence, width: usize) -> (Vec<Row>, usize) {
    let mut rows = Vec::new();
    if !fence.label.is_empty() {
        let mut label: Row = vec![(' ', PLAIN); 2];
        label.extend(fence.label.chars().map(|c| (c, DIM)));
        rows.push(hard_break(&label, width).swap_remove(0));
    }
    let (indent, avail) = if width > 2 {
        (2, width - 2)
    } else {
        (0, width)
    };
    let mut j = i + 1;
    while j < lines.len() && !fence_close(lines[j], fence) {
        let body = strip_indent(lines[j], fence.indent);
        if body.is_empty() {
            rows.push(Row::new());
        } else {
            let cells: Row = body.chars().map(|c| (c, CODE)).collect();
            for part in hard_break(&cells, avail) {
                let mut row = vec![(' ', PLAIN); indent];
                row.extend(part);
                rows.push(row);
            }
        }
        j += 1;
    }
    (rows, (j + 1).min(lines.len()))
}

/// ATX heading text without the `#` markers (opening and closing).
fn heading(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let level = t.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &t[level..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let text = rest.trim();
    let open = text.trim_end_matches('#');
    Some(if open.is_empty() || open.ends_with(' ') {
        open.trim_end()
    } else {
        text
    })
}

/// `---`, `***`, `___` (spaces allowed) alone on a line.
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    let Some(marker) = t.chars().next().filter(|c| matches!(c, '-' | '*' | '_')) else {
        return false;
    };
    t.chars().all(|c| c == marker || c == ' ') && t.chars().filter(|&c| c == marker).count() >= 3
}

fn is_quote(line: &str) -> bool {
    line.trim_start().starts_with('>')
}

/// Blockquote: `>` lines plus lazy paragraph continuations, re-rendered
/// behind a dim bar.
fn quote(lines: &[&str], i: usize, width: usize, depth: usize) -> (Vec<Row>, usize) {
    let mut body: Vec<&str> = Vec::new();
    let mut j = i;
    while j < lines.len() {
        let t = lines[j].trim_start();
        if let Some(rest) = t.strip_prefix('>') {
            body.push(rest.strip_prefix(' ').unwrap_or(rest));
        } else if !is_blank(t)
            && body.last().is_some_and(|l| !is_blank(l))
            && !is_block_start(lines, j)
        {
            body.push(t);
        } else {
            break;
        }
        j += 1;
    }
    let bar = [('│', DIM), (' ', DIM)];
    (prefixed(&body, width, depth, &bar, &bar), j)
}

/// How a list item is marked.
enum Marker<'a> {
    Bullet,
    Task(char),
    Ordered(&'a str),
}

/// A list item's first line.
struct ListItem<'a> {
    indent: usize,
    marker: Marker<'a>,
    content: &'a str,
    /// Column where the item's content starts in the source.
    offset: usize,
    /// Whether it may interrupt a paragraph (non-empty; ordered only from 1).
    interrupts: bool,
}

fn list_item(line: &str) -> Option<ListItem<'_>> {
    let indent = indent_of(line);
    let t = &line[indent..];
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    let len = if matches!(t.bytes().next(), Some(b'-' | b'*' | b'+')) {
        1
    } else if (1..=9).contains(&digits) && matches!(t.as_bytes().get(digits), Some(b'.' | b')')) {
        digits + 1
    } else {
        return None;
    };
    let rest = &t[len..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let mut content = rest.trim_start();
    let marker = if digits > 0 {
        Marker::Ordered(&t[..len])
    } else {
        let task = match content.get(..3) {
            Some("[ ]") => Some('☐'),
            Some("[x]" | "[X]") => Some('☑'),
            _ => None,
        };
        match task.filter(|_| content[3..].is_empty() || content[3..].starts_with(' ')) {
            Some(mark) => {
                content = content[3..].trim_start();
                Marker::Task(mark)
            }
            None => Marker::Bullet,
        }
    };
    let interrupts = !content.is_empty() && (digits == 0 || &t[..digits] == "1");
    Some(ListItem {
        indent,
        marker,
        content,
        offset: indent + len + 1,
        interrupts,
    })
}

/// One list item: its first line, lines indented past its marker (nested
/// blocks, blank-separated too), and lazy paragraph continuations, rendered
/// behind the marker with a hanging indent.
fn list(
    lines: &[&str],
    i: usize,
    item: &ListItem,
    width: usize,
    depth: usize,
) -> (Vec<Row>, usize) {
    let mut body = vec![item.content];
    let child = item.indent + 2;
    let mut j = i + 1;
    while j < lines.len() {
        let line = lines[j];
        if is_blank(line) {
            match lines[j..].iter().position(|l| !is_blank(l)) {
                Some(k) if indent_of(lines[j + k]) >= child => {
                    body.resize(body.len() + k, "");
                    j += k;
                    continue;
                }
                _ => break,
            }
        }
        // Shallower than the content: only plain paragraph text continues the
        // item lazily. Any list marker here starts a sibling (or outer) item,
        // whatever its number or bullet char, even though `2.` or an empty
        // item would not interrupt a plain paragraph.
        if indent_of(line) >= child {
            body.push(strip_indent(line, item.offset));
        } else if body.last().is_some_and(|l| !is_blank(l))
            && list_item(line).is_none()
            && !is_block_start(lines, j)
        {
            body.push(line.trim_start());
        } else {
            break;
        }
        j += 1;
    }
    let marker: Row = match item.marker {
        Marker::Bullet => vec![('•', DIM), (' ', DIM)],
        Marker::Task(mark) => vec![(mark, PLAIN), (' ', PLAIN)],
        Marker::Ordered(number) => number
            .chars()
            .map(|c| (c, DIM))
            .chain([(' ', DIM)])
            .collect(),
    };
    let rest = vec![(' ', PLAIN); row_width(&marker)];
    (prefixed(&body, width, depth, &marker, &rest), j)
}

/// Column alignment from a table separator cell.
#[derive(Clone, Copy)]
enum Align {
    Left,
    Center,
    Right,
}

fn table_start(lines: &[&str], j: usize) -> bool {
    lines[j].contains('|') && lines.get(j + 1).is_some_and(|l| is_separator(l))
}

fn is_separator(line: &str) -> bool {
    line.contains('|')
        && line.contains('-')
        && split_row(line).iter().all(|cell| {
            let c = cell.strip_prefix(':').unwrap_or(cell);
            let c = c.strip_suffix(':').unwrap_or(c);
            !c.is_empty() && c.bytes().all(|b| b == b'-')
        })
}

fn align_of(cell: &str) -> Align {
    match (cell.starts_with(':'), cell.ends_with(':')) {
        (true, true) => Align::Center,
        (false, true) => Align::Right,
        _ => Align::Left,
    }
}

/// Cells of a pipe-table row: outer pipes dropped, `\|` and pipes inside
/// inline code kept.
fn split_row(line: &str) -> Vec<&str> {
    let t = line.trim();
    let t = t.strip_prefix('|').unwrap_or(t);
    let t = match t.strip_suffix('|') {
        Some(inner) if !inner.ends_with('\\') => inner,
        _ => t,
    };
    let mut cells = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    let mut code = false;
    for (k, c) in t.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '`' => code = !code,
            '|' if !code => {
                cells.push(t[start..k].trim());
                start = k + 1;
            }
            _ => {}
        }
    }
    cells.push(t[start..].trim());
    cells
}

/// Pipe table: aligned columns with dim separators and a rule under the
/// header when it fits; otherwise each row word-wrapped as plain text.
fn table(lines: &[&str], i: usize, width: usize) -> (Vec<Row>, usize) {
    let aligns: Vec<Align> = split_row(lines[i + 1]).into_iter().map(align_of).collect();
    let mut source = vec![split_row(lines[i])];
    let columns = source[0].len();
    let mut j = i + 2;
    while j < lines.len() && !is_blank(lines[j]) && lines[j].contains('|') {
        source.push(split_row(lines[j]));
        j += 1;
    }
    let cells: Vec<Vec<Row>> = source
        .iter()
        .enumerate()
        .map(|(r, row)| {
            let style = if r == 0 {
                Style {
                    bold: true,
                    ..PLAIN
                }
            } else {
                PLAIN
            };
            (0..columns)
                .map(|c| {
                    let mut out = Vec::new();
                    if let Some(text) = row.get(c) {
                        inline(&chars(text), style, 0, &mut out);
                    }
                    out
                })
                .collect()
        })
        .collect();
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            cells
                .iter()
                .map(|row| row_width(&row[c]))
                .max()
                .unwrap_or(0)
        })
        .collect();
    let total = widths.iter().sum::<usize>() + 3 * columns.saturating_sub(1);
    let sep = [(' ', DIM), ('│', DIM), (' ', DIM)];
    let mut out = Vec::new();
    if total > width {
        for row in &cells {
            let mut line = Row::new();
            for (c, cell) in row.iter().enumerate() {
                if c > 0 {
                    line.extend(sep);
                }
                line.extend_from_slice(cell);
            }
            out.extend(wrap_cells(&line, width));
        }
        return (out, j);
    }
    for (r, row) in cells.iter().enumerate() {
        let mut line = Row::new();
        for (c, cell) in row.iter().enumerate() {
            if c > 0 {
                line.extend(sep);
            }
            let gap = widths[c] - row_width(cell);
            let left = match aligns.get(c) {
                Some(Align::Right) => gap,
                Some(Align::Center) => gap / 2,
                _ => 0,
            };
            line.resize(line.len() + left, (' ', PLAIN));
            line.extend_from_slice(cell);
            line.resize(line.len() + gap - left, (' ', PLAIN));
        }
        out.push(line);
        if r == 0 {
            let mut rule = Row::new();
            for (c, &w) in widths.iter().enumerate() {
                if c > 0 {
                    rule.extend([('─', DIM), ('┼', DIM), ('─', DIM)]);
                }
                rule.resize(rule.len() + w, ('─', DIM));
            }
            out.push(rule);
        }
    }
    (out, j)
}

/// Parse inline markdown in `src` into styled cells. Unclosed markers render
/// literally.
fn inline(src: &[char], style: Style, depth: usize, out: &mut Vec<Cell>) {
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        match c {
            '\\' if src.get(i + 1).is_some_and(|n| n.is_ascii_punctuation()) => {
                out.push((src[i + 1], style));
                i += 2;
            }
            '`' => {
                let run = run_len(src, i);
                match code_close(src, i + run, run) {
                    Some(close) => {
                        let mut body = &src[i + run..close];
                        if body.len() >= 2
                            && body[0] == ' '
                            && body[body.len() - 1] == ' '
                            && body.iter().any(|&b| b != ' ')
                        {
                            body = &body[1..body.len() - 1];
                        }
                        let code = Style {
                            code: true,
                            ..style
                        };
                        out.extend(body.iter().map(|&b| (b, code)));
                        i = close + run;
                    }
                    None => {
                        out.extend(src[i..i + run].iter().map(|&b| (b, style)));
                        i += run;
                    }
                }
            }
            '*' | '_' => match emphasis(src, i, style, depth, out) {
                Some(next) => i = next,
                None => {
                    let run = run_len(src, i);
                    out.extend(src[i..i + run].iter().map(|&b| (b, style)));
                    i += run;
                }
            },
            '[' | '!' if depth < MAX_INLINE_DEPTH => {
                let at = i + usize::from(c == '!');
                let link = if src.get(at) == Some(&'[') {
                    link_at(src, at)
                } else {
                    None
                };
                match link {
                    Some((close, url, next)) => {
                        render_link(&src[at + 1..close], &url, style, depth, out);
                        i = next;
                    }
                    None => {
                        out.push((c, style));
                        i += 1;
                    }
                }
            }
            '<' => {
                let end = src[i + 1..]
                    .iter()
                    .position(|&b| b == '>' || b == ' ')
                    .map(|k| i + 1 + k);
                match end {
                    Some(e) if src[e] == '>' && is_url(&src[i + 1..e]) => {
                        let link = Style {
                            link: true,
                            ..style
                        };
                        out.extend(src[i + 1..e].iter().map(|&b| (b, link)));
                        i = e + 1;
                    }
                    _ => {
                        out.push((c, style));
                        i += 1;
                    }
                }
            }
            _ => {
                out.push((c, style));
                i += 1;
            }
        }
    }
}

/// Length of the run of `src[i]` starting at `i`.
fn run_len(src: &[char], i: usize) -> usize {
    src[i..].iter().take_while(|&&c| c == src[i]).count()
}

/// Start of the backtick run of exactly `run` closing a code span opened before `from`.
fn code_close(src: &[char], from: usize, run: usize) -> Option<usize> {
    let mut j = from;
    while j < src.len() {
        if src[j] == '`' {
            let r = run_len(src, j);
            if r == run {
                return Some(j);
            }
            j += r;
        } else {
            j += 1;
        }
    }
    None
}

/// Emphasis opened by the `*`/`_` run at `i`: renders it and returns the index
/// after the closer, or `None` when it does not open a closed span. `_` only
/// opens and closes at word boundaries so snake_case stays literal.
fn emphasis(
    src: &[char],
    i: usize,
    style: Style,
    depth: usize,
    out: &mut Vec<Cell>,
) -> Option<usize> {
    let marker = src[i];
    let run = run_len(src, i);
    if depth >= MAX_INLINE_DEPTH || src.get(i + run).is_none_or(|c| c.is_whitespace()) {
        return None;
    }
    if marker == '_' && i > 0 && src[i - 1].is_alphanumeric() {
        return None;
    }
    let start = i + run;
    for k in (1..=run.min(3)).rev() {
        let Some(close) = emphasis_close(src, start, marker, k) else {
            continue;
        };
        out.extend(src[i..start - k].iter().map(|&c| (c, style)));
        let inner = Style {
            bold: style.bold || k >= 2,
            italic: style.italic || k != 2,
            ..style
        };
        inline(&src[start..close], inner, depth + 1, out);
        return Some(close + k);
    }
    None
}

/// Start of a run of exactly `k` `marker`s closing emphasis whose content
/// starts at `from`; skips escapes and code spans.
fn emphasis_close(src: &[char], from: usize, marker: char, k: usize) -> Option<usize> {
    let mut j = from;
    while j < src.len() {
        match src[j] {
            '\\' => j += 2,
            '`' => {
                let r = run_len(src, j);
                j = code_close(src, j + r, r).map_or(j + r, |e| e + r);
            }
            c if c == marker => {
                let r = run_len(src, j);
                let closes = r == k
                    && j > from
                    && !src[j - 1].is_whitespace()
                    && (marker != '_' || !src.get(j + r).is_some_and(|n| n.is_alphanumeric()));
                if closes {
                    return Some(j);
                }
                j += r;
            }
            _ => j += 1,
        }
    }
    None
}

/// `[text](url)` starting at `i`: index of the closing `]`, the url (title
/// dropped), and the index after the closing `)`.
fn link_at(src: &[char], i: usize) -> Option<(usize, String, usize)> {
    let mut depth = 0usize;
    let mut j = i;
    let close = loop {
        match src.get(j)? {
            '\\' => j += 1,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    break j;
                }
            }
            _ => {}
        }
        j += 1;
    };
    if src.get(close + 1) != Some(&'(') {
        return None;
    }
    let mut parens = 0usize;
    let mut k = close + 1;
    let end = loop {
        match src.get(k)? {
            '(' => parens += 1,
            ')' => {
                parens -= 1;
                if parens == 0 {
                    break k;
                }
            }
            _ => {}
        }
        k += 1;
    };
    let target: String = src[close + 2..end].iter().collect();
    let url = target.split_whitespace().next().unwrap_or("");
    let url = url
        .strip_prefix('<')
        .and_then(|u| u.strip_suffix('>'))
        .unwrap_or(url);
    Some((close, url.to_string(), end + 1))
}

/// Link text in link style followed by ` (url)` in dim unless they match.
fn render_link(text: &[char], url: &str, style: Style, depth: usize, out: &mut Vec<Cell>) {
    let link = Style {
        link: true,
        ..style
    };
    if text.is_empty() {
        out.extend(url.chars().map(|c| (c, link)));
        return;
    }
    let start = out.len();
    inline(text, link, depth + 1, out);
    let same = out[start..].iter().map(|&(c, _)| c).eq(url.chars());
    if !url.is_empty() && !same {
        let dim = Style { dim: true, ..style };
        out.push((' ', style));
        out.push(('(', dim));
        out.extend(url.chars().map(|c| (c, dim)));
        out.push((')', dim));
    }
}

fn is_url(src: &[char]) -> bool {
    ["http://", "https://", "mailto:"].iter().any(|prefix| {
        src.len() > prefix.len() && src.iter().zip(prefix.chars()).all(|(&a, b)| a == b)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::str_width;

    const PLAIN_PALETTE: Palette = Palette {
        text: "",
        bold: "",
        italic: "",
        code: "",
        heading: "",
        dim: "",
        link: "",
        reset: "",
    };

    const MARKS: Palette = Palette {
        text: "",
        bold: "<b>",
        italic: "<i>",
        code: "<c>",
        heading: "<h>",
        dim: "<d>",
        link: "<l>",
        reset: "",
    };

    const ANSI: Palette = Palette {
        text: "\x1b[37m",
        bold: "\x1b[1m",
        italic: "\x1b[3m",
        code: "\x1b[36m",
        heading: "\x1b[35m",
        dim: "\x1b[2m",
        link: "\x1b[4m",
        reset: "\x1b[0m",
    };

    fn plain(text: &str, width: usize) -> Vec<String> {
        render(text, width, &PLAIN_PALETTE)
    }

    fn strip(row: &str) -> String {
        let mut out = String::new();
        let mut in_escape = false;
        for c in row.chars() {
            match c {
                '\x1b' => in_escape = true,
                'm' if in_escape => in_escape = false,
                _ if in_escape => {}
                _ => out.push(c),
            }
        }
        out
    }

    #[test]
    fn heading_hides_hashes() {
        assert_eq!(plain("# Title", 20), ["Title"]);
        assert_eq!(plain("### Closed ###", 20), ["Closed"]);
        assert_eq!(render("## C#", 20, &MARKS), ["<h><b>C#"]);
        assert_eq!(plain("#hashtag", 20), ["#hashtag"]);
    }

    #[test]
    fn bullet_wraps_with_hanging_indent() {
        assert_eq!(
            plain("- alpha beta gamma delta", 12),
            ["• alpha beta", "  gamma", "  delta"]
        );
    }

    #[test]
    fn nested_and_ordered_and_task_lists() {
        assert_eq!(plain("- a\n  - b\n- c", 20), ["• a", "  • b", "• c"]);
        assert_eq!(plain("1. one\n2) two", 20), ["1. one", "2) two"]);
        assert_eq!(plain("3. three\n4. four", 20), ["3. three", "4. four"]);
        assert_eq!(plain("- a\n* b\n+ c", 20), ["• a", "• b", "• c"]);
        assert_eq!(plain("1. one\n- x\n-", 20), ["1. one", "• x", "•"]);
        assert_eq!(
            plain("- a\n# H\n- b\n> q\n- c\n---", 20),
            ["• a", "H", "• b", "│ q", "• c", "────────────────────"]
        );
        assert_eq!(plain("- [x] done\n- [ ] todo", 20), ["☑ done", "☐ todo"]);
        assert_eq!(plain("- a\n\n- b", 20), ["• a", "• b"]);
        assert_eq!(plain("- a\nlazy", 20), ["• a lazy"]);
    }

    #[test]
    fn fenced_code_keeps_spaces_and_hard_breaks() {
        let rows = plain("```rust\n    let x = 1; let y = 2;\n```\nafter", 12);
        assert_eq!(
            rows,
            ["  rust", "      let x ", "  = 1; let y", "   = 2;", "after"]
        );
        assert_eq!(plain("~~~\n*not* `md`\n~~~", 20), ["  *not* `md`"]);
    }

    #[test]
    fn inline_styles() {
        assert_eq!(render("use `foo` now", 40, &MARKS), ["use <c>foo now"]);
        assert_eq!(render("*a* **b** _c_", 40, &MARKS), ["<i>a <b>b <i>c"]);
        assert_eq!(render("***both***", 40, &MARKS), ["<b><i>both"]);
        assert_eq!(render("**a *b* c**", 40, &MARKS), ["<b>a <b><i>b<b> c"]);
    }

    #[test]
    fn snake_case_is_not_italic() {
        assert_eq!(
            render("call snake_case_name here", 40, &MARKS),
            ["call snake_case_name here"]
        );
    }

    #[test]
    fn unclosed_and_escaped_markers_are_literal() {
        assert_eq!(plain("**bold and `code", 40), ["**bold and `code"]);
        assert_eq!(plain(r"\*not\* 2 * 3 * 4", 40), ["*not* 2 * 3 * 4"]);
        assert_eq!(plain("[text] (x)", 40), ["[text] (x)"]);
    }

    #[test]
    fn links() {
        assert_eq!(
            plain("[site](https://x.y) and <https://a.b>", 60),
            ["site (https://x.y) and https://a.b"]
        );
        assert_eq!(plain("[https://x.y](https://x.y)", 60), ["https://x.y"]);
        assert_eq!(render("[s](u)", 60, &MARKS), ["<l>s <d>(u)"]);
    }

    #[test]
    fn quote_and_rule() {
        assert_eq!(plain("> hi\n> there", 20), ["│ hi there"]);
        assert_eq!(plain("> a\n>\n> b", 20), ["│ a", "│", "│ b"]);
        assert_eq!(plain("---", 5), ["─────"]);
    }

    #[test]
    fn blank_lines_collapse_without_edges() {
        assert_eq!(plain("\n\na\n\n\n\nb\n\n", 20), ["a", "", "b"]);
        assert_eq!(plain("one\ntwo", 20), ["one two"]);
        assert!(plain("", 20).is_empty());
        assert!(plain("\n \n", 20).is_empty());
    }

    #[test]
    fn table_aligns_columns() {
        let table = "| a | bb |\n|---|---|\n| ccc | d |";
        assert_eq!(plain(table, 40), ["a   │ bb", "────┼───", "ccc │ d "]);
        assert_eq!(plain("| n |\n|--:|\n| 100 |", 40), ["  n", "───", "100"]);
    }

    #[test]
    fn narrow_table_falls_back_to_wrapped_rows() {
        let table = "| a | bb |\n|---|---|\n| ccc | d |";
        assert_eq!(plain(table, 6), ["a │ bb", "ccc │", "d"]);
    }

    #[test]
    fn rows_never_exceed_width() {
        let samples = [
            "# A heading that is long enough to wrap\n\nSome **bold _and italic_** text with `inline code` and a [link](https://example.com/very/long/path).",
            "- item one with words\n  - nested item 中文字符 here\n    1. deep ordered 🎉🎉 item\n- [x] task done",
            "> quoted text\n> > nested quote with averyveryverylongwordthatneedsbreaking\n\n---",
            "```\nfn main() { println!(\"漢字 and a long line of code\"); }\n```",
            "| col | 列 |\n|:-:|--:|\n| 中文 | 🎉 value |\n| x | y |",
            "**unclosed *markers `everywhere [link](",
            "中中中中中中中中中中 🎉🎉🎉",
        ];
        for sample in samples {
            for width in 0..=30 {
                for row in render(sample, width, &ANSI) {
                    assert!(row.ends_with(ANSI.reset), "{row:?}");
                    let visible = strip(&row);
                    assert!(
                        str_width(&visible) <= width.max(1),
                        "width {width}: {visible:?}"
                    );
                }
            }
        }
    }
}
