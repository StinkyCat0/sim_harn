//! Segment fate. Included and Truncated reach the prompt; Dropped and
//! Summarized are recorded decisions with a reason or a target.

pub use harness_schema::Fate;

pub fn included(fate: &Fate) -> bool {
    fate.included()
}

pub fn dropped(fate: &Fate) -> bool {
    matches!(fate, Fate::Dropped { .. })
}

pub fn is_summary(fate: &Fate) -> Option<&str> {
    match fate {
        Fate::Summarized { into } => Some(into),
        _ => None,
    }
}
