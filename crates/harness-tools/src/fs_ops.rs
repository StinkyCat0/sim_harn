//! File tools. Every path goes through `Router::resolve`, which rejects absolute
//! paths, `..`, and symlinks that canonicalize outside the workspace.

use std::path::Path;

use crate::{rel, Args, Router, ToolError};

const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
const MAX_WRITE_BYTES: usize = 1024 * 1024;

fn failed(path: &Path, err: std::io::Error) -> ToolError {
    ToolError::Failed {
        message: format!("{}: {err}", path.display()),
    }
}

pub fn read_file(router: &Router, args: &Args) -> Result<String, ToolError> {
    let path = router.resolve(args.str("path"))?;
    let meta = std::fs::metadata(&path).map_err(|e| failed(&path, e))?;
    if !meta.is_file() {
        return Err(ToolError::Failed {
            message: format!("{}: not a regular file", rel(router, &path)),
        });
    }
    if meta.len() > MAX_READ_BYTES {
        return Err(ToolError::Denied {
            reason: format!(
                "{} is {} bytes; the read limit is 4 MiB",
                rel(router, &path),
                meta.len()
            ),
        });
    }
    let text = std::fs::read_to_string(&path).map_err(|e| failed(&path, e))?;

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

    Ok(format!(
        "{}  [{total} lines]\n{body}",
        rel(router, &path)
    ))
}

pub fn write_file(router: &Router, args: &Args) -> Result<String, ToolError> {
    let path = router.resolve(args.str("path"))?;
    let content = args.str("content");
    if content.len() > MAX_WRITE_BYTES {
        return Err(ToolError::Denied {
            reason: format!("content is {} bytes; the write limit is 1 MiB", content.len()),
        });
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed(parent, e))?;
    }
    write_atomic(&path, content).map_err(|e| failed(&path, e))?;
    Ok(format!(
        "wrote {} bytes to {}",
        content.len(),
        rel(router, &path)
    ))
}

pub fn edit_file(router: &Router, args: &Args) -> Result<String, ToolError> {
    let path = router.resolve(args.str("path"))?;
    let old = args.str("old");
    let new = args.str("new");
    if old.is_empty() {
        return Err(ToolError::InvalidArgs {
            field: "old".into(),
            message: "must not be empty".into(),
        });
    }

    let text = std::fs::read_to_string(&path).map_err(|e| failed(&path, e))?;
    let count = text.matches(old).count();
    if count == 0 {
        return Err(ToolError::Failed {
            message: format!("`old` text not found in {}", rel(router, &path)),
        });
    }
    if count > 1 && !args.flag("replace_all") {
        return Err(ToolError::Failed {
            message: format!(
                "`old` matches {count} times in {}; include more context or pass replace_all",
                rel(router, &path)
            ),
        });
    }
    if new.len() > MAX_WRITE_BYTES {
        return Err(ToolError::Denied {
            reason: "replacement is larger than the 1 MiB write limit".into(),
        });
    }

    let updated = if args.flag("replace_all") {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    write_atomic(&path, &updated).map_err(|e| failed(&path, e))?;

    Ok(format!(
        "replaced {count} occurrence{} in {} ({} lines now)",
        if count == 1 { "" } else { "s" },
        rel(router, &path),
        updated.lines().count()
    ))
}

pub fn list_dir(router: &Router, args: &Args) -> Result<String, ToolError> {
    let path = router.resolve(args.str("path"))?;
    if !path.is_dir() {
        return Err(ToolError::Failed {
            message: format!("{}: not a directory", rel(router, &path)),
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

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("harness-file");
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}
