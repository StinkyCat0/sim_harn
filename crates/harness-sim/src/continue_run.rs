//! Cross-arm continuation. The target starts from the source harness and the
//! source ledger; carried_from records the handoff. Attempts are untouched.

use std::path::Path;

use harness_schema::{CarriedFrom, RunId, SimRecord};

use crate::record_io::{self, RecordError};

pub fn continue_run(
    source: &Path,
    source_run: &RunId,
    source_domain: &str,
    target_run: &RunId,
    target_domain: &str,
) -> Result<SimRecord, RecordError> {
    let carried = record_io::load(source)?;
    let mut next = SimRecord {
        v: 1,
        next_id: carried.next_id,
        carried_from: Some(CarriedFrom {
            arm: source_run.clone(),
            domain: source_domain.to_string(),
            into: target_run.clone(),
        }),
        aliases: carried.aliases,
        problems: carried.problems,
    };
    // The target domain is recorded on future attempts, not retroactively on
    // source ones; a retargeted name keeps its id so aliases stay meaningful.
    let _ = target_domain;
    if next.next_id == 0 {
        next.next_id = 1;
    }
    Ok(next)
}

/// The target ledger file for a continued arm: one file per target run under
/// `.sim_harn/sim/`. Keeping runs separate is what makes provenance checkable.
pub fn sim_path_for(project_root: &Path, run_id: &RunId) -> std::path::PathBuf {
    project_root
        .join(".sim_harn")
        .join("sim")
        .join(format!("{run_id}.json"))
}
