//! Context assembly: `(event log, config) -> context-plan`.

pub mod budget;
pub mod compaction;
pub mod fate;
pub mod plan_compile;
pub mod priority;
pub mod segment;
pub mod token_estimate;

pub use compaction::next_compaction;
pub use plan_compile::{compile, compile_at, Plan, PlanHead};
pub use segment::{source_label, Segment};
