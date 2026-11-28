//! Load and validate a bundle. A missing prompt file or a path outside the
//! bundle is a hard error: a harness that cannot be executed is not a harness.

use std::path::{Path, PathBuf};

use harness_schema::{schema_document, validate, HarnessBundle};

use crate::bundle_layout::HARNESS_FILE;
use crate::editable_surface;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactError {
    Io(String),
    Invalid(String),
    UnsafePath(String),
}

impl std::fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArtifactError::Io(message) => write!(f, "io: {message}"),
            ArtifactError::Invalid(message) => write!(f, "invalid bundle: {message}"),
            ArtifactError::UnsafePath(message) => write!(f, "unsafe path: {message}"),
        }
    }
}

impl std::error::Error for ArtifactError {}

impl From<std::io::Error> for ArtifactError {
    fn from(error: std::io::Error) -> Self {
        ArtifactError::Io(error.to_string())
    }
}

pub fn load(root: &Path) -> Result<HarnessBundle, ArtifactError> {
    let root = root.canonicalize().map_err(|error| {
        ArtifactError::Io(format!("{}: {error}", root.display()))
    })?;
    let path = root.join(HARNESS_FILE);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        ArtifactError::Io(format!("{}: {error}", path.display()))
    })?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| ArtifactError::Invalid(format!("{}: {error}", path.display())))?;
    let schema = schema_document::document("harness/harness-bundle.schema.json")
        .expect("bundle schema is embedded");
    if let Err(errors) = validate(&schema, &value) {
        return Err(ArtifactError::Invalid(format!(
            "{}: {:?}",
            path.display(),
            errors
                .iter()
                .map(|error| format!("{} at {}", error.keyword, error.pointer))
                .collect::<Vec<_>>()
        )));
    }
    let bundle: HarnessBundle = serde_json::from_value(value)
        .map_err(|error| ArtifactError::Invalid(format!("{}: {error}", path.display())))?;

    for relative in [
        &bundle.prompt_policy.system_file,
        &bundle.prompt_policy.task_template,
    ] {
        let Some(path) = editable_surface::resolve_inner(&root, relative) else {
            return Err(ArtifactError::UnsafePath(relative.clone()));
        };
        if !path.is_file() {
            return Err(ArtifactError::Invalid(format!(
                "prompt file `{relative}` is missing"
            )));
        }
    }
    for relative in &bundle.editable_surface {
        if editable_surface::normalize(relative).is_none() {
            return Err(ArtifactError::UnsafePath(relative.clone()));
        }
    }
    Ok(bundle)
}

pub fn prompt(root: &Path, relative: &str) -> Result<String, ArtifactError> {
    let path = editable_surface::resolve_inner(root, relative)
        .ok_or_else(|| ArtifactError::UnsafePath(relative.to_string()))?;
    std::fs::read_to_string(&path)
        .map_err(|error| ArtifactError::Io(format!("{}: {error}", path.display())))
}

pub fn root_of(path: &Path) -> PathBuf {
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle_layout;

    #[test]
    fn refuses_a_bundle_without_its_prompt_files() {
        let dir = std::env::temp_dir().join(format!(
            "artifact-load-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let id = harness_schema::BundleId::parse("coding-default").unwrap();
        let root = bundle_layout::init_bundle(&dir, &id, "coding_source").unwrap();
        load(&root).expect("seed bundle loads");
        std::fs::remove_file(root.join("prompts/task.md")).unwrap();
        assert!(matches!(load(&root), Err(ArtifactError::Invalid(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
