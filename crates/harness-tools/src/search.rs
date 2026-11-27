//! Regex search over workspace text files.

use std::path::{Path, PathBuf};

use regex::Regex;

use crate::{rel, Args, Router, ToolError};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FILES: usize = 20_000;
const SKIP: &[&str] = &[".git", "target", "node_modules", ".venv", "dist"];

pub fn search(router: &Router, args: &Args) -> Result<String, ToolError> {
    let pattern = args.str("pattern");
    if pattern.is_empty() {
        return Err(ToolError::InvalidArgs {
            field: "pattern".into(),
            message: "must not be empty".into(),
        });
    }
    let re = Regex::new(pattern).map_err(|e| ToolError::InvalidArgs {
        field: "pattern".into(),
        message: e.to_string(),
    })?;
    let base = router.resolve(args.opt_str("path").unwrap_or("."))?;
    if !base.is_dir() {
        return Err(ToolError::Failed {
            message: format!("{}: not a directory", rel(router, &base)),
        });
    }
    let max = args.int_or("max_results", 40).clamp(1, 200) as usize;

    let mut files = Vec::new();
    collect(&base, 0, &mut files);
    files.sort();

    let mut out = String::new();
    let mut hits = 0usize;
    let mut matched_files = 0usize;
    'files: for file in &files {
        let Ok(meta) = std::fs::metadata(file) else {
            continue;
        };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(file) else {
            continue;
        };
        if bytes.iter().take(1024).any(|b| *b == 0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let mut file_hit = false;
        for (index, line) in text.lines().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            if !file_hit {
                matched_files += 1;
                file_hit = true;
            }
            hits += 1;
            out.push_str(&format!(
                "{}:{}: {}\n",
                rel(router, file),
                index + 1,
                line.trim_end()
            ));
            if hits >= max {
                break 'files;
            }
        }
    }

    if hits == 0 {
        return Ok(format!(
            "no matches for `{}` under {}",
            pattern,
            rel(router, &base)
        ));
    }
    let m = if hits == 1 { "match" } else { "matches" };
    let f = if matched_files == 1 { "file" } else { "files" };
    Ok(format!("{hits} {m} in {matched_files} {f}\n{out}"))
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 12 || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if SKIP.contains(&name.as_ref()) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect(&path, depth + 1, out);
        } else if path.is_file() {
            out.push(path);
        }
        if out.len() >= MAX_FILES {
            return;
        }
    }
}
