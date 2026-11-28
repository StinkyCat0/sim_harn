//! Materialize a case workspace under `.sim_harn/tmp/<caseId>-<n>/` and remove
//! it afterward, so a run can never see another case's files.

use std::path::{Component, Path, PathBuf};

use harness_schema::EvalCase;

pub struct WorkspaceFixture {
    path: PathBuf,
}

impl WorkspaceFixture {
    pub fn materialize(project_root: &Path, case: &EvalCase, index: u64) -> std::io::Result<Self> {
        let base = project_root
            .join(".sim_harn")
            .join("tmp")
            .join(format!("{}-{index}", case.id));
        if base.exists() {
            std::fs::remove_dir_all(&base)?;
        }
        std::fs::create_dir_all(&base)?;
        for file in &case.workspace.files {
            let relative = safe_relative(&file.path).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unsafe fixture path `{}`", file.path),
                )
            })?;
            let target = base.join(relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, &file.content)?;
        }
        Ok(Self { path: base })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for WorkspaceFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn safe_relative(raw: &str) -> Option<PathBuf> {
    let path = Path::new(raw);
    if path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}
