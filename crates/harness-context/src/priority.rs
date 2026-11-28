//! Priority is the drop order, not a score: pinned never goes, low goes first.

pub use harness_schema::Priority;

pub fn label(priority: Priority) -> &'static str {
    match priority {
        Priority::Pinned => "pinned",
        Priority::Recent => "recent",
        Priority::Normal => "normal",
        Priority::Low => "low",
    }
}
