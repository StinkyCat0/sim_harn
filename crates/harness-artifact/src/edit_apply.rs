//! Apply a candidate's edits to a copy of the base bundle. Only the declared
//! editable surface is writable; absolute paths and `..` are refused.

use std::path::Path;

use harness_schema::{EditOp, FileEdit};

use crate::bundle_load::{self, ArtifactError};
use crate::editable_surface;

pub fn apply(base: &Path, edits: &[FileEdit], dest: &Path) -> Result<(), ArtifactError> {
    let bundle = bundle_load::load(base)?;
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    copy_tree(base, dest)?;

    for edit in edits {
        let relative = editable_surface::normalize(&edit.path)
            .ok_or_else(|| ArtifactError::UnsafePath(edit.path.clone()))?;
        if !bundle
            .editable_surface
            .iter()
            .any(|allowed| allowed == &relative)
        {
            return Err(ArtifactError::UnsafePath(format!(
                "`{relative}` is outside the editable surface"
            )));
        }
        let target = dest.join(&relative);
        match edit.op {
            EditOp::Create => {
                if target.exists() {
                    return Err(ArtifactError::Invalid(format!(
                        "create: `{relative}` already exists"
                    )));
                }
                let content = edit.content.as_deref().ok_or_else(|| {
                    ArtifactError::Invalid(format!("create: `{relative}` has no content"))
                })?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, content)?;
            }
            EditOp::Update => {
                if !target.is_file() {
                    return Err(ArtifactError::Invalid(format!(
                        "update: `{relative}` does not exist"
                    )));
                }
                let content = edit.content.as_deref().ok_or_else(|| {
                    ArtifactError::Invalid(format!("update: `{relative}` has no content"))
                })?;
                std::fs::write(&target, content)?;
            }
            EditOp::Delete => {
                if !target.is_file() {
                    return Err(ArtifactError::Invalid(format!(
                        "delete: `{relative}` does not exist"
                    )));
                }
                std::fs::remove_file(&target)?;
            }
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle_layout;
    use harness_schema::{BundleId, EditOp, FileEdit};

    #[test]
    fn applies_only_surface_edits_and_refuses_escapes() {
        let dir = std::env::temp_dir().join(format!(
            "artifact-edit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let id = BundleId::parse("coding-default").unwrap();
        let base = bundle_layout::init_bundle(&dir, &id, "coding_source").unwrap();
        let dest = dir.join("candidate");

        apply(
            &base,
            &[FileEdit {
                path: "prompts/system.md".into(),
                op: EditOp::Update,
                content: Some("new system\n".into()),
            }],
            &dest,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("prompts/system.md")).unwrap(),
            "new system\n"
        );

        let escape = apply(
            &base,
            &[FileEdit {
                path: "../outside.md".into(),
                op: EditOp::Create,
                content: Some("x".into()),
            }],
            &dir.join("candidate2"),
        );
        assert!(matches!(escape, Err(ArtifactError::UnsafePath(_))));

        let outside_surface = apply(
            &base,
            &[FileEdit {
                path: "prompts/extra.md".into(),
                op: EditOp::Create,
                content: Some("x".into()),
            },
            ],
            &dir.join("candidate3"),
        );
        assert!(matches!(
            outside_surface,
            Err(ArtifactError::UnsafePath(_))
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
