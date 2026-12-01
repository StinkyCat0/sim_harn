//! Content-addressed workspace snapshots under `.sim_harn/`.
//!
//! A snapshot is a manifest of `path -> blob hash`; blobs are stored once and
//! shared. Restore writes every manifest entry back and deletes files that were
//! not in the snapshot, so "restore" means the workspace as it was, not a merge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{skip_dir, Sandbox, SandboxError};

/// Hard cap on files captured by one snapshot.
pub const MAX_FILES: usize = 20_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileEntry {
    path: String,
    hash: String,
    size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    id: String,
    label: String,
    created_at: i64,
    files: Vec<FileEntry>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMeta {
    pub id: String,
    pub label: String,
    pub created_at: i64,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreReport {
    pub files_written: usize,
    pub files_removed: usize,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    pub snapshots: usize,
    pub blobs_removed: usize,
    pub bytes_freed: u64,
}

impl Sandbox {
    fn state_dir(&self) -> PathBuf {
        self.root().join(".sim_harn")
    }

    fn blobs_dir(&self) -> PathBuf {
        self.state_dir().join("blobs")
    }

    fn snaps_dir(&self) -> PathBuf {
        self.state_dir().join("snapshots")
    }

    pub fn snapshot(&self, label: &str) -> Result<SnapshotMeta, SandboxError> {
        let max_bytes = self.config().max_snapshot_mb * 1024 * 1024;
        let mut files: Vec<FileEntry> = Vec::new();
        let mut total = 0u64;

        for (rel, path) in self.workspace_files() {
            let bytes = std::fs::read(&path).map_err(|e| io_error(&path, e))?;
            total += bytes.len() as u64;
            if total > max_bytes {
                return Err(SandboxError::TooLarge {
                    message: format!(
                        "snapshot exceeds {} MiB after {} files",
                        self.config().max_snapshot_mb,
                        files.len()
                    ),
                });
            }
            if files.len() >= MAX_FILES {
                return Err(SandboxError::TooLarge {
                    message: format!("more than {MAX_FILES} files"),
                });
            }
            let hash = digest(&bytes);
            let blob = self.blobs_dir().join(&hash);
            if !blob.exists() {
                std::fs::create_dir_all(self.blobs_dir())
                    .map_err(|e| io_error(&self.blobs_dir(), e))?;
                std::fs::write(&blob, &bytes).map_err(|e| io_error(&blob, e))?;
            }
            files.push(FileEntry {
                path: rel,
                hash,
                size: bytes.len() as u64,
            });
        }

        files.sort_by(|a, b| a.path.cmp(&b.path));
        let created_at = now_millis();
        let id = format!("{created_at:x}-{}", slug(label));
        let manifest = Manifest {
            id: id.clone(),
            label: label.to_string(),
            created_at,
            files,
        };
        let dir = self.snaps_dir().join(&id);
        std::fs::create_dir_all(&dir).map_err(|e| io_error(&dir, e))?;
        let manifest_path = dir.join("manifest.json");
        let encoded = serde_json::to_vec_pretty(&manifest).expect("manifest serializes");
        std::fs::write(&manifest_path, encoded).map_err(|e| io_error(&manifest_path, e))?;

        Ok(SnapshotMeta {
            id,
            label: manifest.label,
            created_at,
            files: manifest.files.len(),
            bytes: manifest.files.iter().map(|f| f.size).sum(),
        })
    }

    pub fn snapshots(&self) -> Vec<SnapshotMeta> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(self.snaps_dir()) else {
            return out;
        };
        for entry in entries.flatten() {
            let manifest = entry.path().join("manifest.json");
            let Ok(bytes) = std::fs::read(&manifest) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
                continue;
            };
            out.push(SnapshotMeta {
                id: manifest.id,
                label: manifest.label,
                created_at: manifest.created_at,
                files: manifest.files.len(),
                bytes: manifest.files.iter().map(|f| f.size).sum(),
            });
        }
        out.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.created_at));
        out
    }

    /// Relative paths whose content differs between two snapshots — added,
    /// removed, or rewritten. Sorted and deduplicated.
    pub fn changed_files(&self, from: &str, to: &str) -> Result<Vec<String>, SandboxError> {
        let before = self.read_manifest(from)?;
        let after = self.read_manifest(to)?;
        let before: BTreeMap<&str, &str> = before
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.hash.as_str()))
            .collect();
        let after: BTreeMap<&str, &str> = after
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.hash.as_str()))
            .collect();

        let mut changed = BTreeSet::new();
        for (path, hash) in &before {
            if after.get(path) != Some(hash) {
                changed.insert((*path).to_string());
            }
        }
        for path in after.keys() {
            if !before.contains_key(path) {
                changed.insert((*path).to_string());
            }
        }
        Ok(changed.into_iter().collect())
    }

    pub fn restore(&self, id: &str) -> Result<RestoreReport, SandboxError> {
        let manifest = self.read_manifest(id)?;

        // Validate and stage every blob before touching the workspace.
        let mut payload: Vec<(String, Vec<u8>)> = Vec::with_capacity(manifest.files.len());
        for entry in &manifest.files {
            validate_rel(&entry.path)?;
            let blob = self.blobs_dir().join(&entry.hash);
            let bytes = std::fs::read(&blob).map_err(|_| SandboxError::NotFound {
                what: format!("blob {} for {}", entry.hash, entry.path),
            })?;
            payload.push((entry.path.clone(), bytes));
        }

        let keep: BTreeSet<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
        let mut removed = 0usize;
        for (rel, path) in self.workspace_files() {
            if !keep.contains(rel.as_str()) && std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }

        let mut written = 0usize;
        let mut bytes = 0u64;
        for (rel, data) in &payload {
            let path = self.root().join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
            }
            std::fs::write(&path, data).map_err(|e| io_error(&path, e))?;
            written += 1;
            bytes += data.len() as u64;
        }

        Ok(RestoreReport {
            files_written: written,
            files_removed: removed,
            bytes,
        })
    }

    pub fn drop_snapshot(&self, id: &str) -> Result<(), SandboxError> {
        validate_id(id)?;
        let dir = self.snaps_dir().join(id);
        if !dir.is_dir() {
            return Err(SandboxError::NotFound {
                what: format!("snapshot {id}"),
            });
        }
        std::fs::remove_dir_all(&dir).map_err(|e| io_error(&dir, e))
    }

    /// Delete blobs that no surviving manifest references.
    pub fn cleanup(&self) -> Result<CleanupReport, SandboxError> {
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        let mut snapshots = 0usize;
        if let Ok(entries) = std::fs::read_dir(self.snaps_dir()) {
            for entry in entries.flatten() {
                let manifest = entry.path().join("manifest.json");
                if let Ok(bytes) = std::fs::read(&manifest) {
                    if let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) {
                        snapshots += 1;
                        for file in manifest.files {
                            referenced.insert(file.hash);
                        }
                    }
                }
            }
        }

        let mut blobs_removed = 0usize;
        let mut bytes_freed = 0u64;
        if let Ok(entries) = std::fs::read_dir(self.blobs_dir()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if referenced.contains(&name) {
                    continue;
                }
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(entry.path()).is_ok() {
                    blobs_removed += 1;
                    bytes_freed += len;
                }
            }
        }

        Ok(CleanupReport {
            snapshots,
            blobs_removed,
            bytes_freed,
        })
    }

    fn read_manifest(&self, id: &str) -> Result<Manifest, SandboxError> {
        validate_id(id)?;
        let path = self.snaps_dir().join(id).join("manifest.json");
        let bytes = std::fs::read(&path).map_err(|_| SandboxError::NotFound {
            what: format!("snapshot {id}"),
        })?;
        serde_json::from_slice(&bytes).map_err(|e| SandboxError::Io {
            message: format!("manifest {}: {e}", path.display()),
        })
    }

    /// Files the agent can change: relative path plus absolute path. Skips VCS,
    /// build caches and the harness's own state, exactly like `usage_bytes`.
    fn workspace_files(&self) -> Vec<(String, PathBuf)> {
        let mut out = Vec::new();
        let mut stack = vec![self.root().to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    if !skip_dir(&name) {
                        stack.push(path);
                    }
                } else if meta.is_file() {
                    if let Ok(rel) = path.strip_prefix(self.root()) {
                        out.push((rel.to_string_lossy().replace('\\', "/"), path));
                    }
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

fn digest(bytes: &[u8]) -> String {
    let out = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in out {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn slug(label: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
        if out.len() >= 24 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "snap".into()
    } else {
        trimmed.to_string()
    }
}

fn validate_id(id: &str) -> Result<(), SandboxError> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(SandboxError::Denied {
            reason: "invalid snapshot id".into(),
        });
    }
    Ok(())
}

/// Manifest paths must be plain relative components: no absolute path, no
/// `.`/`..`, no prefix. Anything else is a workspace escape attempt.
fn validate_rel(path: &str) -> Result<(), SandboxError> {
    let candidate = Path::new(path);
    if candidate.is_absolute()
        || candidate
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(SandboxError::Denied {
            reason: format!("unsafe path in manifest: {path}"),
        });
    }
    Ok(())
}

fn io_error(path: &Path, err: std::io::Error) -> SandboxError {
    SandboxError::Io {
        message: format!("{}: {err}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_detection::Backend;
    use crate::Config;
    use crate::TempWorkspace;

    fn restricted(workspace: &Path) -> Sandbox {
        let mut cfg = Config::new(workspace);
        cfg.toolchain = false;
        Sandbox::with_backend(cfg, Backend::Restricted).expect("sandbox")
    }

    #[test]
    fn snapshot_mutate_restore_roundtrip() {
        let tmp = TempWorkspace::new("snapshot-roundtrip");
        std::fs::write(tmp.path().join("keep.txt"), b"original").unwrap();
        std::fs::create_dir_all(tmp.path().join("nested")).unwrap();
        std::fs::write(tmp.path().join("nested/also.txt"), b"nested").unwrap();

        let sandbox = restricted(tmp.path());
        let meta = sandbox.snapshot("round trip").unwrap();
        assert_eq!(meta.files, 2);
        assert_eq!(meta.bytes, 14);
        assert_eq!(sandbox.snapshots().len(), 1);

        std::fs::write(tmp.path().join("keep.txt"), b"mutated").unwrap();
        std::fs::write(tmp.path().join("added.txt"), b"added later").unwrap();
        std::fs::remove_file(tmp.path().join("nested/also.txt")).unwrap();

        let report = sandbox.restore(&meta.id).unwrap();
        assert_eq!(report.files_written, 2);
        assert_eq!(report.files_removed, 1);
        assert_eq!(
            std::fs::read(tmp.path().join("keep.txt")).unwrap(),
            b"original"
        );
        assert_eq!(
            std::fs::read(tmp.path().join("nested/also.txt")).unwrap(),
            b"nested"
        );
        assert!(!tmp.path().join("added.txt").exists());
    }

    #[test]
    fn changed_files_reports_written_added_and_removed() {
        let tmp = TempWorkspace::new("snapshot-diff");
        std::fs::write(tmp.path().join("keep.txt"), b"same").unwrap();
        std::fs::write(tmp.path().join("edit.txt"), b"before").unwrap();
        std::fs::write(tmp.path().join("gone.txt"), b"removed").unwrap();
        let sandbox = restricted(tmp.path());
        let before = sandbox.snapshot("chat-example").unwrap();

        std::fs::write(tmp.path().join("edit.txt"), b"after").unwrap();
        std::fs::write(tmp.path().join("new.txt"), b"new").unwrap();
        std::fs::remove_file(tmp.path().join("gone.txt")).unwrap();
        let after = sandbox.snapshot("chat-example-after").unwrap();

        assert_eq!(
            sandbox.changed_files(&before.id, &after.id).unwrap(),
            vec!["edit.txt", "gone.txt", "new.txt"]
        );
        assert!(sandbox
            .changed_files(&before.id, &before.id)
            .unwrap()
            .is_empty());
        assert!(sandbox.changed_files(&before.id, "missing").is_err());
    }

    #[test]
    fn drop_snapshot_and_cleanup_remove_blobs() {
        let tmp = TempWorkspace::new("snapshot-cleanup");
        std::fs::write(tmp.path().join("a.txt"), b"alpha").unwrap();
        let sandbox = restricted(tmp.path());
        let meta = sandbox.snapshot("cleanup").unwrap();
        sandbox.drop_snapshot(&meta.id).unwrap();
        assert!(sandbox.snapshots().is_empty());

        let report = sandbox.cleanup().unwrap();
        assert_eq!(report.snapshots, 0);
        assert_eq!(report.blobs_removed, 1);
        assert_eq!(report.bytes_freed, 5);
        assert!(sandbox.restore(&meta.id).is_err());
    }

    #[test]
    fn manifest_paths_are_validated() {
        for bad in ["../escape.txt", "/etc/passwd", "a/../../b", "./a"] {
            assert!(
                matches!(validate_rel(bad), Err(SandboxError::Denied { .. })),
                "{bad} must be rejected"
            );
        }
        assert!(validate_rel("a/b.txt").is_ok());
        // `Path::components` normalizes interior `.`, so this is not an escape.
        assert!(validate_rel("a/./b").is_ok());
        assert!(matches!(
            validate_id("../evil"),
            Err(SandboxError::Denied { .. })
        ));
    }

    #[test]
    fn restore_rejects_traversal_manifest_before_writing() {
        let tmp = TempWorkspace::new("snapshot-traversal");
        let sandbox = restricted(tmp.path());

        let blobs = tmp.path().join(".sim_harn/blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        let hash = digest(b"evil");
        std::fs::write(blobs.join(&hash), b"evil").unwrap();
        let dir = tmp.path().join(".sim_harn/snapshots/evil");
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = Manifest {
            id: "evil".into(),
            label: "evil".into(),
            created_at: 0,
            files: vec![FileEntry {
                path: "../escape.txt".into(),
                hash,
                size: 4,
            }],
        };
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        let err = sandbox.restore("evil").unwrap_err();
        assert!(matches!(err, SandboxError::Denied { .. }));
        assert!(!tmp.path().parent().unwrap().join("escape.txt").exists());
    }
}
