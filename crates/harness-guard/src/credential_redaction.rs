//! Rewrite credentials out of text bound for the model.
//!
//! The regex set is intentionally small and shape-based: known key prefixes,
//! private-key blocks, and `api_key = ...` style assignments. It is not a
//! secret scanner; it is a last line before prompts and traces.

use std::sync::LazyLock;

use regex::Regex;

fn patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
        vec![
            (
                Regex::new(r"sk-[A-Za-z0-9]{20,}").unwrap(),
                "[redacted key]",
            ),
            (
                Regex::new(r"ghp_[A-Za-z0-9]{20,}").unwrap(),
                "[redacted token]",
            ),
            (
                Regex::new(r"github_pat_[A-Za-z0-9_]{20,}").unwrap(),
                "[redacted token]",
            ),
            (Regex::new(r"AKIA[0-9A-Z]{16}").unwrap(), "[redacted key]"),
            (
                Regex::new(
                    r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
                )
                .unwrap(),
                "[redacted private key]",
            ),
            (
                Regex::new(r#"(?i)(api[_-]?key|secret|token)\s*[:=]\s*["']?[A-Za-z0-9_\-]{16,}"#)
                    .unwrap(),
                "$1 = [redacted]",
            ),
        ]
    });
    PATTERNS.as_slice()
}

/// Replace credentials in `text`. Returns the cleaned text and the number of
/// replacements made.
pub fn redact(text: &str) -> (String, usize) {
    let mut out = text.to_string();
    let mut count = 0;
    for (pattern, replacement) in patterns() {
        let hits = pattern.find_iter(&out).count();
        if hits == 0 {
            continue;
        }
        out = pattern.replace_all(&out, *replacement).into_owned();
        count += hits;
    }
    (out, count)
}

/// Replace every match of each caller-supplied regex with `[redacted]`.
/// Invalid patterns are skipped rather than failing the run; the returned
/// count is the number of individual replacements.
pub fn redact_patterns(text: &str, patterns: &[String]) -> (String, usize) {
    let mut out = text.to_string();
    let mut count = 0;
    for source in patterns {
        let Ok(pattern) = Regex::new(source) else {
            continue;
        };
        let hits = pattern.find_iter(&out).count();
        if hits == 0 {
            continue;
        }
        out = pattern.replace_all(&out, "[redacted]").into_owned();
        count += hits;
    }
    (out, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_known_credential_shapes() {
        let text = "key sk-abcdefghijklmnopqrstuvwx and ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\n\
                    api_key = \"0123456789abcdef0123456789abcdef\"\n\
                    -----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY-----";
        let (clean, count) = redact(text);
        assert_eq!(count, 4, "{clean}");
        assert!(!clean.contains("sk-abc"));
        assert!(!clean.contains("ghp_"));
        assert!(!clean.contains("0123456789abcdef"));
        assert!(!clean.contains("MIIEow"));
        assert!(clean.contains("api_key = [redacted]"));
    }

    #[test]
    fn leaves_normal_text_alone() {
        let text = "fn main() { let token_count = 3; }";
        let (clean, count) = redact(text);
        assert_eq!(count, 0);
        assert_eq!(clean, text);
    }

    #[test]
    fn redacts_custom_patterns_and_counts_each_match() {
        let text = "value secret-123 then secret-456";
        let (clean, count) = redact_patterns(text, &["secret-[0-9]+".into()]);
        assert_eq!(count, 2);
        assert_eq!(clean, "value [redacted] then [redacted]");
    }

    #[test]
    fn invalid_custom_patterns_are_skipped() {
        let text = "keep this";
        let (clean, count) = redact_patterns(text, &["(".into(), "this".into()]);
        assert_eq!(count, 1);
        assert_eq!(clean, "keep [redacted]");
    }
}
