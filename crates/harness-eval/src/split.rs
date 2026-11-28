//! Split manifests: `evals/splits/<split>.json` lists case ids. Evolve and
//! held-out case sets must be disjoint; the test suite enforces it.

use std::path::Path;

use harness_schema::CaseId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitName {
    Evolve,
    HeldOut,
}

impl SplitName {
    pub fn file(self) -> &'static str {
        match self {
            SplitName::Evolve => "evolve.json",
            SplitName::HeldOut => "heldout.json",
        }
    }

    pub fn as_schema(self) -> harness_schema::Split {
        match self {
            SplitName::Evolve => harness_schema::Split::Evolve,
            SplitName::HeldOut => harness_schema::Split::HeldOut,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SplitFile {
    pub v: u32,
    pub cases: Vec<CaseId>,
}

pub fn load(project_root: &Path, split: SplitName) -> std::io::Result<Vec<CaseId>> {
    let path = project_root.join("evals").join("splits").join(split.file());
    let text = std::fs::read_to_string(&path)?;
    let manifest: SplitFile = serde_json::from_str(&text)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if manifest.v != 1 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{}: unsupported split version {}",
                path.display(),
                manifest.v
            ),
        ));
    }
    Ok(manifest.cases)
}
