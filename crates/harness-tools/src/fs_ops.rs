//! File tools. Every path goes through `Workspace::resolve`, which rejects
//! absolute paths, `..`, NUL bytes, and symlinks outside the root.

use std::path::Path;

use crate::argument_validation::Args;
use crate::dispatch::{ToolFailure, Workspace};

const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;

fn failed(path: &Path, error: std::io::Error) -> ToolFailure {
    ToolFailure::Failed {
        message: format!("{}: {error}", path.display()),
    }
}

pub fn read_file(workspace: &Workspace, args: &Args) -> Result<String, ToolFailure> {
    let path = workspace.resolve(args.str("path"))?;
    let meta = std::fs::metadata(&path).map_err(|error| failed(&path, error))?;
    if !meta.is_file() {
        return Err(ToolFailure::Failed {
            message: format!("{}: not a regular file", workspace.rel(&path)),
        });
    }
    if meta.len() > MAX_READ_BYTES {
        return Err(ToolFailure::Denied {
            reason: format!(
                "{} is {} bytes; the read limit is 4 MiB",
                workspace.rel(&path),
                meta.len()
            ),
        });
    }
    let text = std::fs::read_to_string(&path).map_err(|error| failed(&path, error))?;

    let offset = args.int_or("offset", 1).max(1) as usize;
    let limit = args.int_or("limit", 200).clamp(1, 2000) as usize;
    let total = text.lines().count();

    let mut body = String::new();
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        if number < offset {
            continue;
        }
        if number >= offset + limit {
            break;
        }
        body.push_str(&format!("{number:>6}\t{line}\n"));
    }
    if body.is_empty() {
        body.push_str("(no lines in the requested range)\n");
    }

    Ok(format!("{}  [{total} lines]\n{body}", workspace.rel(&path)))
}

pub fn write_file(workspace: &Workspace, args: &Args) -> Result<String, ToolFailure> {
    let path = workspace.resolve(args.str("path"))?;
    let content = args.str("content");
    if content.len() > MAX_WRITE_BYTES {
        return Err(ToolFailure::Denied {
            reason: format!(
                "content is {} bytes; the write limit is 1 MiB",
                content.len()
            ),
        });
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| failed(parent, error))?;
    }
    write_atomic(&path, content).map_err(|error| failed(&path, error))?;
    Ok(format!(
        "wrote {} bytes to {}",
        content.len(),
        workspace.rel(&path)
    ))
}

pub fn list_dir(workspace: &Workspace, args: &Args) -> Result<String, ToolFailure> {
    let path = workspace.resolve(args.str("path"))?;
    if !path.is_dir() {
        return Err(ToolFailure::Failed {
            message: format!("{}: not a directory", workspace.rel(&path)),
        });
    }
    let depth = args.int_or("depth", 1).clamp(1, 4) as usize;

    let mut out = String::new();
    walk(&path, 1, depth, &mut out, 400);
    if out.is_empty() {
        out.push_str("(empty directory)\n");
    }
    Ok(out)
}

fn walk(dir: &Path, level: usize, max_depth: usize, out: &mut String, budget: usize) {
    if level > max_depth || out.lines().count() >= budget {
        return;
    }
    let mut entries: Vec<_> = match std::fs::read_dir(dir) {
        Ok(iter) => iter.flatten().collect(),
        Err(_) => return,
    };
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        if out.lines().count() >= budget {
            out.push_str("… (truncated)\n");
            return;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(name.as_ref(), ".git" | "target" | "node_modules") {
            continue;
        }
        let path = entry.path();
        let indent = "  ".repeat(level.saturating_sub(1));
        if path.is_dir() {
            out.push_str(&format!("{indent}{name}/\n"));
            walk(&path, level + 1, max_depth, out, budget);
        } else {
            out.push_str(&format!("{indent}{name}\n"));
        }
    }
}

pub(crate) fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("harness-file");
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}
