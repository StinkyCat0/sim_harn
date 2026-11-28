//! Score is a percentage so a UI can print `100.00` without a unit debate.

pub fn score(passed: u32, total: u32) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * f64::from(passed) / f64::from(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_is_a_percentage() {
        assert_eq!(score(8, 8), 100.0);
        assert_eq!(score(1, 4), 25.0);
        assert_eq!(score(0, 0), 0.0);
    }
}
