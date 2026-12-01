//! A tiny Markdown-to-Pango-markup renderer.
//!
//! The desktop crate cannot add crates, so this module is plain `std`. It
//! handles the small subset of Markdown the chat view needs: fenced code,
//! headings, bullets, blockquotes, and the three inline spans. Literal text is
//! escaped before any markup is generated, and inline scanning happens in one
//! left-to-right pass so generated markup is never re-parsed.

/// Convert Markdown `text` into Pango markup.
///
/// Newlines are preserved exactly. Unknown syntax is left as escaped text.
pub fn markdown_to_pango(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("```") {
            // A fence opens a code block; everything up to the next fence is
            // code. An unterminated fence runs to the end of the input.
            let mut body: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() {
                if lines[i].trim_start().starts_with("```") {
                    i += 1;
                    break;
                }
                body.push(lines[i]);
                i += 1;
            }
            let mut rendered = String::from(
                "<span font_family=\"monospace\" background=\"#0e1726\" foreground=\"#dbeafe\">",
            );
            escape_into(&mut rendered, &body.join("\n"));
            rendered.push_str("</span>");
            out.push(rendered);
            continue;
        }
        out.push(render_line(line));
        i += 1;
    }
    out.join("\n")
}

fn render_line(line: &str) -> String {
    // A horizontal rule: exactly three hyphens, ignoring trailing spaces.
    if line.trim_end_matches(' ') == "---" {
        return "<span foreground=\"#475569\">────────────────────────────────</span>".to_string();
    }

    // Headings: one to six leading hashes, then end of line or a space.
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.is_empty() || rest.starts_with(' ') {
            let content = rest.strip_prefix(' ').unwrap_or(rest);
            let inner = inline(content);
            return match hashes {
                1 | 2 => format!("<span size=\"x-large\"><b>{inner}</b></span>"),
                3 | 4 => format!("<span size=\"large\"><b>{inner}</b></span>"),
                _ => format!("<b>{inner}</b>"),
            };
        }
    }

    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return format!("• {}", inline(rest));
        }
    }

    if let Some(rest) = line.strip_prefix("> ") {
        return format!("<i>{}</i>", inline(rest));
    }

    inline(line)
}

/// Scan one line left to right, emitting escaped text and markup spans.
fn inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(ch) = rest.chars().next() {
        match ch {
            '`' => {
                if let Some(end) = rest[1..].find('`') {
                    out.push_str("<span font_family=\"monospace\">");
                    escape_into(&mut out, &rest[1..1 + end]);
                    out.push_str("</span>");
                    rest = &rest[1 + end + 1..];
                } else {
                    out.push('`');
                    rest = &rest[1..];
                }
            }
            '*' => {
                let bold = rest.starts_with("**");
                let after = if bold { &rest[2..] } else { &rest[1..] };
                let open_ok = after.chars().next().is_some_and(|c| !c.is_whitespace());
                let closer = if !open_ok {
                    None
                } else if bold {
                    find_bold_closer(after)
                } else {
                    find_star_closer(rest)
                };
                match closer {
                    Some(end) if bold => {
                        out.push_str("<b>");
                        escape_into(&mut out, &after[..end]);
                        out.push_str("</b>");
                        rest = &after[end + 2..];
                    }
                    Some(end) => {
                        out.push_str("<i>");
                        escape_into(&mut out, &rest[1..end]);
                        out.push_str("</i>");
                        rest = &rest[end + 1..];
                    }
                    None => {
                        out.push('*');
                        rest = &rest[1..];
                    }
                }
            }
            '_' => {
                let prev = prev_char(text, rest);
                let next = rest[1..].chars().next();
                let open_ok = prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_'))
                    && next.is_some_and(|n| !n.is_whitespace() && n != '_');
                let closer = if open_ok {
                    find_underscore_closer(rest)
                } else {
                    None
                };
                if let Some(end) = closer {
                    out.push_str("<i>");
                    escape_into(&mut out, &rest[1..end]);
                    out.push_str("</i>");
                    rest = &rest[end + 1..];
                } else {
                    out.push('_');
                    rest = &rest[1..];
                }
            }
            _ => {
                let step = ch.len_utf8();
                let next = rest[step..]
                    .find(['`', '*', '_'])
                    .map(|i| step + i)
                    .unwrap_or(rest.len());
                escape_into(&mut out, &rest[..next]);
                rest = &rest[next..];
            }
        }
    }
    out
}

/// The character immediately before suffix `rest` of the full line `text`.
fn prev_char(text: &str, rest: &str) -> Option<char> {
    text[..text.len() - rest.len()].chars().next_back()
}

/// Find a closing `**` in `after` (text just past the opening `**`).
fn find_bold_closer(after: &str) -> Option<usize> {
    let mut search = 0;
    while let Some(off) = after[search..].find("**") {
        let pos = search + off;
        if after[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
        {
            return Some(pos);
        }
        search = pos + 1;
    }
    None
}

/// Find a closing `*` in `rest` (which starts at the opening `*`).
fn find_star_closer(rest: &str) -> Option<usize> {
    let mut search = 1;
    while let Some(off) = rest[search..].find('*') {
        let pos = search + off;
        if rest[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_whitespace())
        {
            return Some(pos);
        }
        search = pos + 1;
    }
    None
}

/// Find a CommonMark-style closing `_` for an underscore emphasis span.
///
/// The character before the `_` must not be whitespace, and the character
/// after it must be absent or non-alphanumeric and not another `_`. The last
/// rule keeps `__init__` and snake_case identifiers literal.
fn find_underscore_closer(rest: &str) -> Option<usize> {
    let mut search = 1;
    while let Some(off) = rest[search..].find('_') {
        let pos = search + off;
        let before = rest[..pos].chars().next_back();
        let after = rest[pos + 1..].chars().next();
        let close_ok = before.is_some_and(|c| !c.is_whitespace())
            && after.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if close_ok {
            return Some(pos);
        }
        search = pos + 1;
    }
    None
}

/// Append `text` with the three Pango markup characters escaped.
fn escape_into(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::markdown_to_pango;

    #[test]
    fn plain_text_is_escaped() {
        assert_eq!(markdown_to_pango("a < b & c"), "a &lt; b &amp; c");
    }

    #[test]
    fn bold_and_code_escape_angle_brackets() {
        assert_eq!(
            markdown_to_pango("**bold <x>** and `code <y>`"),
            r#"<b>bold &lt;x&gt;</b> and <span font_family="monospace">code &lt;y&gt;</span>"#
        );
    }

    #[test]
    fn fenced_block_keeps_newlines_and_leading_spaces() {
        assert_eq!(
            markdown_to_pango("```rust\n<tag>\n\n    indented\n```"),
            "<span font_family=\"monospace\" background=\"#0e1726\" foreground=\"#dbeafe\">&lt;tag&gt;\n\n    indented</span>"
        );
    }

    #[test]
    fn fenced_block_wraps_with_background_and_foreground() {
        let out = markdown_to_pango("```\nlet x = a < b;\n```");
        assert_eq!(
            out,
            "<span font_family=\"monospace\" background=\"#0e1726\" foreground=\"#dbeafe\">let x = a &lt; b;</span>"
        );
        assert!(out.contains("&lt;"));
        assert_eq!(out.matches("<span").count(), 1);
        assert!(!out.contains("a < b"));
        assert!(out.contains("background=\"#0e1726\""));
        assert!(out.contains("foreground=\"#dbeafe\""));
    }

    #[test]
    fn horizontal_rule_renders_as_dim_rule() {
        assert_eq!(
            markdown_to_pango("---"),
            "<span foreground=\"#475569\">────────────────────────────────</span>"
        );
        assert_eq!(
            markdown_to_pango("---   "),
            "<span foreground=\"#475569\">────────────────────────────────</span>"
        );
        assert_eq!(markdown_to_pango("--"), "--");
        assert_eq!(markdown_to_pango("----"), "----");
    }

    #[test]
    fn headings_are_bold_with_level_sizes() {
        assert_eq!(
            markdown_to_pango("# Title"),
            r#"<span size="x-large"><b>Title</b></span>"#
        );
        assert_eq!(
            markdown_to_pango("### Sub section"),
            r#"<span size="large"><b>Sub section</b></span>"#
        );
    }

    #[test]
    fn bullet_marker_becomes_a_dot() {
        assert_eq!(markdown_to_pango("- one"), "• one");
    }

    #[test]
    fn angle_bracket_input_is_never_live_markup() {
        let out = markdown_to_pango("<b>bold</b>");
        assert_eq!(out, "&lt;b&gt;bold&lt;/b&gt;");
        assert!(!out.contains("<b>"));
    }

    #[test]
    fn blockquote_and_italic_span() {
        assert_eq!(
            markdown_to_pango("> quoted *here*"),
            "<i>quoted <i>here</i></i>"
        );
        assert_eq!(markdown_to_pango("_mine_"), "<i>mine</i>");
    }

    #[test]
    fn unclosed_markers_stay_literal() {
        assert_eq!(markdown_to_pango("**open"), "**open");
        assert_eq!(markdown_to_pango("`open"), "`open");
    }

    #[test]
    fn multibyte_text_before_markers_does_not_panic() {
        assert_eq!(
            markdown_to_pango("café 🚀 and *bold*"),
            "café 🚀 and <i>bold</i>"
        );
        assert_eq!(markdown_to_pango("naïve _x_"), "naïve <i>x</i>");
    }

    #[test]
    fn snake_case_identifiers_stay_literal() {
        assert_eq!(markdown_to_pango("sim_harn"), "sim_harn");
        assert_eq!(markdown_to_pango("a_b_c"), "a_b_c");
        assert_eq!(markdown_to_pango("foo_bar_baz"), "foo_bar_baz");
        assert_eq!(markdown_to_pango("__init__"), "__init__");
    }

    #[test]
    fn spacing_around_asterisks_stays_literal() {
        assert_eq!(markdown_to_pango("2 * 3 * 4"), "2 * 3 * 4");
    }

    #[test]
    fn star_and_underscore_emphasis() {
        assert_eq!(
            markdown_to_pango("*yes* and _also_"),
            "<i>yes</i> and <i>also</i>"
        );
    }
}
