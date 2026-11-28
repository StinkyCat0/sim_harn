//! Editable surface: the only bundle paths a candidate may touch.

use std::path::{Component, Path, PathBuf};

pub fn normalize(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub fn is_editable(surface: &[String], raw: &str) -> bool {
    match normalize(raw) {
        Some(path) => surface.iter().any(|entry| entry == &path),
        None => false,
    }
}

pub fn resolve_inner(root: &Path, raw: &str) -> Option<PathBuf> {
    normalize(raw).map(|relative| root.join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_escape_attempts() {
        assert_eq!(
            normalize("prompts/system.md").as_deref(),
            Some("prompts/system.md")
        );
        assert_eq!(normalize("./harness.json").as_deref(), Some("harness.json"));
        for bad in ["../x", "/etc/passwd", "a/../../x", "", ".", "a\0b"] {
            assert!(normalize(bad).is_none(), "{bad}");
        }
    }
}
