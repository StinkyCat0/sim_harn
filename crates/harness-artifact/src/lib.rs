//! Harness bundles: on-disk layout, the one canonical digest, and edit apply.

pub mod bundle_digest;
pub mod bundle_layout;
pub mod bundle_load;
pub mod edit_apply;
pub mod editable_surface;
pub mod profile;

pub use bundle_digest::digest_bundle;
pub use bundle_load::{load, prompt, ArtifactError};
pub use edit_apply::apply;
pub use profile::{execution_profile, load_profile, ExecutionProfile};
