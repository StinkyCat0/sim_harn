//! One state-root layout for every layer: `<workspace>/.sim_harn/`.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct StatePaths {
    root: PathBuf,
}

impl StatePaths {
    pub fn new(workspace: impl AsRef<Path>) -> Self {
        Self {
            root: workspace.as_ref().join(".sim_harn"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }

    pub fn evals_dir(&self) -> PathBuf {
        self.root.join("evals")
    }

    pub fn sim_dir(&self) -> PathBuf {
        self.root.join("sim")
    }

    pub fn approvals_dir(&self) -> PathBuf {
        self.root.join("approvals")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn approvals_file(&self) -> PathBuf {
        self.root.join("approvals.jsonl")
    }

    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.runs_dir().join(run_id)
    }

    pub fn ensure(&self) -> std::io::Result<()> {
        for dir in [
            self.root.clone(),
            self.runs_dir(),
            self.evals_dir(),
            self.sim_dir(),
            self.approvals_dir(),
            self.sessions_dir(),
            self.tmp_dir(),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_one_root() {
        let paths = StatePaths::new("/tmp/ws");
        assert_eq!(paths.root(), Path::new("/tmp/ws/.sim_harn"));
        assert_eq!(paths.runs_dir(), Path::new("/tmp/ws/.sim_harn/runs"));
        assert!(paths
            .run_dir("run-1")
            .ends_with("runs/run-1"));
    }
}
