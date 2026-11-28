//! Budget arithmetic over segments: what is counted, and what is dropped first.

use harness_schema::{Fate, Priority};

use crate::segment::Segment;

pub fn used(segments: &[Segment]) -> u32 {
    segments
        .iter()
        .filter(|segment| segment.included())
        .fold(0u32, |total, segment| total.saturating_add(segment.tokens))
}

/// Mark the oldest included segment at `priority` as dropped. Returns false
/// when nothing was eligible.
pub fn drop_oldest(segments: &mut [Segment], priority: Priority, reason: &str) -> bool {
    for segment in segments.iter_mut() {
        if segment.included() && segment.priority == priority {
            segment.fate = Fate::Dropped {
                reason: reason.to_string(),
            };
            return true;
        }
    }
    false
}
