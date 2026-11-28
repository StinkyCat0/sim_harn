//! The one canonical bundle digest. Runs, manifests, and continuation all call
//! this function, so the same bytes always produce the same `sha256:` value.
//!
//! Canonical form: every regular file under the bundle, relative path with
//! `/`, sorted bytewise; each line `path\tsha256(content)`; lines joined with
//! `\n`; the digest is SHA-256 over those bytes.

use std::path::{Path, PathBuf};

use harness_schema::HarnessDigest;
use sha2::{Digest, Sha256};

pub fn digest_bundle(root: &Path) -> std::io::Result<HarnessDigest> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    collect(root, root, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut canonical = String::new();
    for (relative, path) in files {
        let bytes = std::fs::read(&path)?;
        canonical.push_str(&relative);
        canonical.push('\t');
        canonical.push_str(&sha256_hex(&bytes));
        canonical.push('\n');
    }
    let digest = sha256_hex(canonical.as_bytes());
    HarnessDigest::parse(&format!("sha256:{digest}"))
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            collect(root, &path, out)?;
        } else if meta.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "path outside bundle")
                })?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((relative, path));
        }
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_deterministic_and_content_addressed() {
        let dir = std::env::temp_dir().join(format!(
            "artifact-digest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("prompts")).unwrap();
        std::fs::write(dir.join("harness.json"), "{}").unwrap();
        std::fs::write(dir.join("prompts/system.md"), "one\n").unwrap();
        let first = digest_bundle(&dir).unwrap();
        assert_eq!(first, digest_bundle(&dir).unwrap());
        std::fs::write(dir.join("prompts/system.md"), "two\n").unwrap();
        assert_ne!(first, digest_bundle(&dir).unwrap());
        assert!(first.as_str().starts_with("sha256:"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
