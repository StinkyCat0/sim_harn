//! Styled command output: text spans tagged with what they mean (`Tone`).
//! The full-screen chat wraps them into styled rows; line output renders them
//! with ANSI escapes on a terminal and as plain text when piped.

use std::io::IsTerminal;

use crate::term;

/// What a span means; a `Palette` decides how that looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// Separators, units, hints.
    Dim,
    /// Section titles.
    Heading,
    /// Command names and other things you can type.
    Accent,
    /// Field names such as `files:`.
    Label,
    /// Problem, attempt, run, session, and digest ids.
    Id,
    /// Paths and command prefixes.
    Code,
    Good,
    Bad,
    Warn,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rich {
    spans: Vec<(Tone, String)>,
}

impl From<&str> for Rich {
    fn from(text: &str) -> Self {
        let mut rich = Self::default();
        rich.push(Tone::Plain, text);
        rich
    }
}

impl From<String> for Rich {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

impl Rich {
    /// Append `text` in `tone`. Control characters are dropped so ledger and
    /// model text cannot reach the terminal as escapes; `\n` starts a line.
    pub fn push(&mut self, tone: Tone, text: impl AsRef<str>) -> &mut Self {
        let text = term::sanitize(text.as_ref());
        if text.is_empty() {
            return self;
        }
        match self.spans.last_mut() {
            Some((last, buffer)) if *last == tone => buffer.push_str(&text),
            _ => self.spans.push((tone, text)),
        }
        self
    }

    pub fn newline(&mut self) -> &mut Self {
        self.push(Tone::Plain, "\n")
    }

    /// `·` between fields.
    pub fn sep(&mut self) -> &mut Self {
        self.push(Tone::Dim, " · ")
    }

    /// The text without styles; trailing newlines are dropped.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let text: String = self.spans.iter().map(|(_, text)| text.as_str()).collect();
        text.trim_end_matches('\n').to_string()
    }

    /// Logical lines as spans; trailing empty lines are dropped.
    fn lines(&self) -> Vec<Vec<(Tone, &str)>> {
        let mut lines: Vec<Vec<(Tone, &str)>> = vec![Vec::new()];
        for (tone, text) in &self.spans {
            let mut parts = text.split('\n');
            if let Some(first) = parts.next() {
                lines.last_mut().expect("one line").push((*tone, first));
            }
            for part in parts {
                lines.push(vec![(*tone, part)]);
            }
        }
        while lines.len() > 1
            && lines
                .last()
                .is_some_and(|line| line.iter().all(|(_, text)| text.is_empty()))
        {
            lines.pop();
        }
        lines
    }

    /// Unwrapped lines with escapes, for line-oriented output.
    pub fn ansi(&self, palette: &Palette) -> String {
        self.lines()
            .iter()
            .map(|line| {
                let mut out = String::new();
                for (tone, text) in line {
                    let style = palette.style(*tone);
                    if style.is_empty() || text.is_empty() {
                        out.push_str(text);
                    } else {
                        out.push_str(style);
                        out.push_str(text);
                        out.push_str(palette.reset);
                    }
                }
                out
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Word-wrapped rows of at most `width` cells, each self-contained: it
    /// opens the styles it needs and ends with a reset.
    pub fn rows(&self, width: usize, palette: &Palette) -> Vec<String> {
        let mut out = Vec::new();
        for line in self.lines() {
            let cells: Vec<(char, Tone)> = line
                .iter()
                .flat_map(|(tone, text)| text.chars().map(move |c| (c, *tone)))
                .collect();
            let plain: String = cells.iter().map(|(c, _)| c).collect();
            let mut next = 0;
            for row in term::wrap(&plain, width) {
                let mut styled = String::new();
                let mut current = None;
                for c in row.chars() {
                    // `wrap` only drops spaces at breaks; skip them to stay aligned.
                    while next < cells.len() && cells[next].0 != c {
                        next += 1;
                    }
                    let tone = cells.get(next).map_or(Tone::Plain, |cell| cell.1);
                    next += 1;
                    if current != Some(tone) {
                        styled.push_str(palette.reset);
                        styled.push_str(palette.style(tone));
                        current = Some(tone);
                    }
                    styled.push(c);
                }
                styled.push_str(palette.reset);
                out.push(styled);
            }
        }
        out
    }
}

/// Escapes per tone. `NO_COLOR` drops hues but keeps bold and dim.
pub struct Palette {
    dim: &'static str,
    heading: &'static str,
    accent: &'static str,
    label: &'static str,
    id: &'static str,
    code: &'static str,
    good: &'static str,
    bad: &'static str,
    warn: &'static str,
    pub reset: &'static str,
}

/// True when `NO_COLOR` is set to a non-empty value.
pub fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

impl Palette {
    pub fn new(no_color: bool) -> Self {
        if no_color {
            return Self {
                dim: "\x1b[2m",
                heading: "\x1b[1m",
                accent: "\x1b[1m",
                label: "",
                id: "",
                code: "",
                good: "",
                bad: "\x1b[1m",
                warn: "",
                reset: "\x1b[0m",
            };
        }
        Self {
            dim: "\x1b[2m",
            heading: "\x1b[1;38;5;173m",
            accent: "\x1b[38;5;173m",
            label: "\x1b[38;5;110m",
            id: "\x1b[38;5;141m",
            code: "\x1b[38;5;180m",
            good: "\x1b[32m",
            bad: "\x1b[31m",
            warn: "\x1b[33m",
            reset: "\x1b[0m",
        }
    }

    /// Colors when stdout is a terminal, no escapes at all when it is piped.
    pub fn stdout() -> Self {
        if std::io::stdout().is_terminal() {
            Self::new(no_color())
        } else {
            Self {
                dim: "",
                heading: "",
                accent: "",
                label: "",
                id: "",
                code: "",
                good: "",
                bad: "",
                warn: "",
                reset: "",
            }
        }
    }

    pub fn style(&self, tone: Tone) -> &'static str {
        match tone {
            Tone::Plain => "",
            Tone::Dim => self.dim,
            Tone::Heading => self.heading,
            Tone::Accent => self.accent,
            Tone::Label => self.label,
            Tone::Id => self.id,
            Tone::Code => self.code,
            Tone::Good => self.good,
            Tone::Bad => self.bad,
            Tone::Warn => self.warn,
        }
    }
}

/// Green when everything passed, red when nothing did, yellow in between.
pub fn ratio_tone(passed: u32, total: u32) -> Tone {
    match (passed, total) {
        (_, 0) => Tone::Dim,
        (passed, total) if passed >= total => Tone::Good,
        (0, _) => Tone::Bad,
        _ => Tone::Warn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_rows_keep_each_word_in_its_tone() {
        let mut rich = Rich::default();
        rich.push(Tone::Id, "P1").push(Tone::Plain, " alpha beta");
        let palette = Palette::new(false);
        let rows = rich.rows(8, &palette);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[0].contains(&format!("{}P1", palette.id)), "{rows:?}");
        assert!(rows[1].starts_with("\x1b[0mbeta"), "{rows:?}");
        assert_eq!(rich.text(), "P1 alpha beta");
    }
}
