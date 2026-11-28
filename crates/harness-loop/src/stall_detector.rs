//! Identical calls repeated past `stallAfter` are a loop bug, not progress.

#[derive(Debug, Default)]
pub struct StallDetector {
    last: String,
    repeats: u32,
}

impl StallDetector {
    /// Returns the repeat count when the threshold is crossed. A different
    /// call resets the count to one.
    pub fn observe(
        &mut self,
        tool: &str,
        arguments: &serde_json::Value,
        threshold: u32,
    ) -> Option<u32> {
        let key = format!("{tool}:{arguments}");
        if key == self.last {
            self.repeats += 1;
        } else {
            self.last = key;
            self.repeats = 1;
        }
        (self.repeats >= threshold.max(2)).then_some(self.repeats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_identical_calls_and_resets_on_a_different_one() {
        let mut detector = StallDetector::default();
        assert_eq!(detector.observe("list_dir", &json!({"path": "."}), 3), None);
        assert_eq!(detector.observe("list_dir", &json!({"path": "."}), 3), None);
        assert_eq!(
            detector.observe("list_dir", &json!({"path": "."}), 3),
            Some(3)
        );
        assert_eq!(
            detector.observe("list_dir", &json!({"path": ".."}), 3),
            None
        );
        assert_eq!(
            detector.observe("list_dir", &json!({"path": ".."}), 3),
            None
        );
        assert_eq!(
            detector.observe("list_dir", &json!({"path": ".."}), 3),
            Some(3)
        );
    }
}
