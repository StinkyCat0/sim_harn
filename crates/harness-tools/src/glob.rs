//! Path globbing over the workspace. `*` stays within a segment, `**` crosses
//! segments, and `?` matches one character.

use std::path::{Path, PathBuf};

use regex::Regex;

use crate::argument_validation::Args;
use crate::dispatch::{ToolFailure, Workspace};

const MAX_FILES: usize = 20_000;
const SKIP: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".venv",
    "dist",
    ".sim_harn",
];

pub fn glob(workspace: &Workspace, args: &Args) -> Result<String, ToolFailure> {
    let pattern = args.str("pattern").trim();
    if pattern.is_empty() {
        return Err(ToolFailure::InvalidArgs {
            pointer: "pattern".into(),
            message: "must not be empty".into(),
        });
    }
    let base = workspace.resolve(args.opt_str("path").unwrap_or("."))?;
    if !base.is_dir() {
        return Err(ToolFailure::Failed {
            message: format!("{}: not a directory", workspace.rel(&base)),
        });
    }
    let max = args.int_or("max_results", 200).clamp(1, 2000) as usize;
    let matcher = glob_regex(pattern).map_err(|error| ToolFailure::InvalidArgs {
        pointer: "pattern".into(),
        message: error,
    })?;

    let mut files = Vec::new();
    collect(&base, 0, &mut files);
    files.sort();
    let mut out = String::new();
    let mut hits = 0usize;
    for file in files {
        let rel = workspace.rel(&file);
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !(matcher.is_match(&rel) || (!pattern.contains('/') && matcher.is_match(&name))) {
            continue;
        }
        hits += 1;
        out.push_str(&rel);
        out.push('\n');
        if hits >= max {
            break;
        }
    }
    if hits == 0 {
        return Ok(format!(
            "no paths match `{pattern}` under {}",
            workspace.rel(&base)
        ));
    }
    Ok(format!("{hits} path(s)\n{out}"))
}

fn glob_regex(pattern: &str) -> Result<Regex, String> {
    let mut regex = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '*' if chars.get(index + 1) == Some(&'*') => {
                regex.push_str(".*");
                index += 2;
                if chars.get(index) == Some(&'/') {
                    index += 1;
                }
            }
            '*' => regex.push_str("[^/]*"),
            '?' => regex.push_str("[^/]"),
            other => regex.push_str(&regex::escape(&other.to_string())),
        }
        index += 1;
    }
    regex.push('$');
    Regex::new(&regex).map_err(|error| error.to_string())
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 20 || out.len() >= MAX_FILES {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_star_crosses_segments_but_single_star_does_not() {
        let double = glob_regex("src/**/*.rs").unwrap();
        assert!(double.is_match("src/a/b.rs"));
        let single = glob_regex("src/*.rs").unwrap();
        assert!(single.is_match("src/a.rs"));
        assert!(!single.is_match("src/a/b.rs"));
    }
}
