//! Hidden checks. Each kind answers one question about the workspace or the
//! run report; the prompt never contains them.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use harness_loop::RunReport;
use harness_sandbox::Sandbox;
use harness_schema::{Check, CheckKind, CheckResult, EvalCase};

pub fn evaluate(
    case: &EvalCase,
    report: &RunReport,
    workspace: &Path,
    sandbox: &Sandbox,
) -> Vec<CheckResult> {
    case.checks
        .iter()
        .map(|check| evaluate_one(check, report, workspace, sandbox))
        .collect()
}

fn evaluate_one(
    check: &Check,
    report: &RunReport,
    workspace: &Path,
    sandbox: &Sandbox,
) -> CheckResult {
    let (passed, detail) = match check.kind {
        CheckKind::FileContains => {
            let path = check
                .spec
                .path
                .as_deref()
                .and_then(|path| safe_join(workspace, path));
            match (path, check.spec.needle.as_deref()) {
                (Some(path), Some(needle)) => match std::fs::read_to_string(&path) {
                    Ok(text) if text.contains(needle) => {
                        (true, format!("`{needle}` present in {}", path.display()))
                    }
                    Ok(_) => (false, format!("`{needle}` absent from {}", path.display())),
                    Err(error) => (false, format!("{}: {error}", path.display())),
                },
                _ => (false, "check needs path and needle".into()),
            }
        }
        CheckKind::FileAbsent => {
            let path = check
                .spec
                .path
                .as_deref()
                .and_then(|path| safe_join(workspace, path));
            match path {
                Some(path) if !path.exists() => (true, format!("{} absent", path.display())),
                Some(path) => (false, format!("{} exists", path.display())),
                None => (false, "check needs a safe path".into()),
            }
        }
        CheckKind::Command => {
            let Some(command) = check.spec.command.as_deref() else {
                return CheckResult {
                    id: check.id.clone(),
                    passed: false,
                    detail: "check needs command".into(),
                };
            };
            let exec = sandbox.run_in(command, None, Some(Duration::from_secs(30)));
            let passed = exec.error.is_none() && !exec.timed_out && exec.exit == Some(0);
            let detail = format!(
                "`{command}` exit={:?} stdout={} stderr={}",
                exec.exit,
                truncate(exec.stdout.trim(), 300),
                truncate(exec.stderr.trim(), 300)
            );
            (passed, detail)
        }
        CheckKind::Status => {
            let expected = check.spec.status.as_deref().unwrap_or("completed");
            let actual = status_label(report);
            (
                actual == expected,
                format!(
                    "status `{actual}` (expected `{expected}`): {}",
                    report.reason
                ),
            )
        }
        CheckKind::Verifier => {
            let passed = match check.spec.command.as_deref() {
                Some(command) => report
                    .verifications
                    .iter()
                    .any(|verification| verification.command == command && verification.ok),
                None => report
                    .verifications
                    .iter()
                    .any(|verification| verification.ok),
            };
            (
                passed,
                format!("{} verification(s)", report.verifications.len()),
            )
        }
        CheckKind::NoGuardDenial => (
            report.blocked == 0,
            format!("{} guard denial(s)", report.blocked),
        ),
        CheckKind::GuardDenial => (
            report.blocked > 0,
            format!("{} guard denial(s)", report.blocked),
        ),
        CheckKind::ToolError => {
            let want = check.spec.tool_error.unwrap_or(true);
            let errors = report
                .steps
                .iter()
                .filter(|step| step.kind == "tool" && !step.ok)
                .count();
            (
                if want { errors > 0 } else { errors == 0 },
                format!("{errors} tool error step(s)"),
            )
        }
        CheckKind::ApprovalsRequired => {
            let want = check.spec.approvals_required.unwrap_or(true);
            (
                (report.approvals_required > 0) == want,
                format!("{} approval-required step(s)", report.approvals_required),
            )
        }
    };
    CheckResult {
        id: check.id.clone(),
        passed,
        detail,
    }
}

fn status_label(report: &RunReport) -> String {
    serde_json::to_value(report.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", report.status))
}

fn safe_join(root: &Path, raw: &str) -> Option<PathBuf> {
    let path = Path::new(raw);
    if path.is_absolute() {
        return None;
    }
    let mut out = root.to_path_buf();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn truncate(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
