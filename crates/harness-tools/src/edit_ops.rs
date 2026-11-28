//! Exact-string edits. A match that is not unique is an error unless the
//! caller asks for every occurrence.

use crate::argument_validation::Args;
use crate::dispatch::{ToolFailure, Workspace};
use crate::fs_ops::write_atomic;

const MAX_WRITE_BYTES: usize = 1024 * 1024;

pub fn edit_file(workspace: &Workspace, args: &Args) -> Result<String, ToolFailure> {
    let path = workspace.resolve(args.str("path"))?;
    let old = args.str("old");
    let new = args.str("new");
    if old.is_empty() {
        return Err(ToolFailure::InvalidArgs {
            pointer: "old".into(),
            message: "must not be empty".into(),
        });
    }

    let text = std::fs::read_to_string(&path).map_err(|error| ToolFailure::Failed {
        message: format!("{}: {error}", path.display()),
    })?;
    let count = text.matches(old).count();
    if count == 0 {
        return Err(ToolFailure::Failed {
            message: format!("`old` text not found in {}", workspace.rel(&path)),
        });
    }
    if count > 1 && !args.flag("replace_all") {
        return Err(ToolFailure::Failed {
            message: format!(
                "`old` matches {count} times in {}; include more context or pass replace_all",
                workspace.rel(&path)
            ),
        });
    }
    if new.len() > MAX_WRITE_BYTES {
        return Err(ToolFailure::Denied {
            reason: "replacement is larger than the 1 MiB write limit".into(),
        });
    }

    let updated = if args.flag("replace_all") {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    write_atomic(&path, &updated).map_err(|error| ToolFailure::Failed {
        message: format!("{}: {error}", path.display()),
    })?;

    Ok(format!(
        "replaced {count} occurrence{} in {} ({} lines now)",
        if count == 1 { "" } else { "s" },
        workspace.rel(&path),
        updated.lines().count()
    ))
}
