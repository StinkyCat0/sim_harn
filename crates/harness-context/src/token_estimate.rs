//! Offline token estimation.
//!
//! This is approximate by design: ASCII runs about 4 chars/token, wide glyphs
//! about 1.8. The exact tokenizer belongs to the provider, not to assembly;
//! keeping the estimate deterministic lets a plan be replayed byte for byte.

const ASCII_WEIGHT: f64 = 0.25;
const WIDE_WEIGHT: f64 = 0.55;

fn weight(c: char) -> f64 {
    if c.is_ascii() {
        ASCII_WEIGHT
    } else {
        WIDE_WEIGHT
    }
}

pub fn count(text: &str) -> u32 {
    let mut acc = 0.0f64;
    for c in text.chars() {
        acc += weight(c);
    }
    acc.ceil() as u32
}

/// Byte index of the longest prefix whose estimate fits in `max` tokens.
pub fn prefix_fit(text: &str, max: u32) -> &str {
    let max = max as f64;
    let mut acc = 0.0;
    let mut end = 0;
    for (i, c) in text.char_indices() {
        let w = weight(c);
        if acc + w > max {
            break;
        }
        acc += w;
        end = i + c.len_utf8();
    }
    &text[..end]
}

/// Byte index of the longest suffix whose estimate fits in `max` tokens.
pub fn suffix_fit(text: &str, max: u32) -> &str {
    let max = max as f64;
    let mut acc = 0.0;
    let mut start = text.len();
    for (i, c) in text.char_indices().rev() {
        let w = weight(c);
        if acc + w > max {
            break;
        }
        acc += w;
        start = i;
    }
    &text[start..]
}

/// Head/tail truncation with an elision marker. Deterministic: same input and
/// cap produce byte-identical output. `max == 0` disables truncation.
pub fn truncate_middle(text: &str, max: u32) -> String {
    let original = count(text);
    if original <= max || max == 0 {
        return text.to_string();
    }

    let mut budget = max;
    for _ in 0..12 {
        let head_budget = budget * 60 / 100;
        let tail_budget = budget * 30 / 100;
        let head = prefix_fit(text, head_budget);
        let tail = suffix_fit(text, tail_budget);
        let omitted = original.saturating_sub(count(head) + count(tail));
        let out =
            format!("{head}\n… [{omitted} tokens omitted, truncated to {max}] …\n{tail}");
        if count(&out) <= max {
            return out;
        }
        budget = budget * 8 / 10;
        if budget < 32 {
            break;
        }
    }

    format!("… [{original} tokens omitted, truncated to {max}] …")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_four_chars_per_token() {
        assert_eq!(count(""), 0);
        assert_eq!(count("abcd"), 1);
        assert_eq!(count("abcde"), 2);
        assert_eq!(count(&"x".repeat(4000)), 1000);
    }

    #[test]
    fn prefix_and_suffix_never_exceed_cap() {
        let text = "abcdefghij".repeat(100);
        for cap in [0, 1, 5, 40, 250] {
            assert!(count(prefix_fit(&text, cap)) <= cap);
            assert!(count(suffix_fit(&text, cap)) <= cap);
        }
    }

    #[test]
    fn truncation_respects_cap_and_keeps_both_ends() {
        let text = format!("HEAD{}TAIL", "z".repeat(20_000));
        for cap in [64, 200, 1200] {
            let out = truncate_middle(&text, cap);
            assert!(count(&out) <= cap, "cap {cap} -> {}", count(&out));
            assert!(out.starts_with("HEAD"), "cap {cap}");
            assert!(out.ends_with("TAIL"), "cap {cap}");
            assert!(out.contains("tokens omitted"), "cap {cap}");
        }
    }

    #[test]
    fn truncation_is_identity_under_cap() {
        assert_eq!(truncate_middle("short", 100), "short");
    }
}
