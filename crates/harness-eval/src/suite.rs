//! Run a split end to end and persist the report.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use harness_schema::{CaseId, CaseResult, EvalReport, RunId};

use crate::case_runner::{self, CasePolicy};
use crate::eval_case;
use crate::report_io;
use crate::score_aggregation::score;
use crate::split::{self, SplitName};

static RUN_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn new_run_id() -> RunId {
    let millis = now_ms();
    let counter = RUN_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x00ff_ffff;
    RunId::parse(&format!("run-{millis:013}-{counter:06x}")).expect("generated run id")
}

pub fn run_split(
    project_root: &Path,
    split: SplitName,
    policies: &dyn CasePolicy,
) -> std::io::Result<EvalReport> {
    run_split_with_harness(project_root, split, None, policies)
}

/// A case starting or finishing inside a split run, for callers that report
/// progress while a slow (model-driven) split is running.
pub enum CaseEvent<'a> {
    Started {
        index: usize,
        total: usize,
        id: &'a CaseId,
    },
    Finished {
        index: usize,
        total: usize,
        result: &'a CaseResult,
    },
}

/// Same as `run_split`, but every case executes through the given harness
/// bundle when one is supplied.
pub fn run_split_with_harness(
    project_root: &Path,
    split: SplitName,
    harness: Option<&Path>,
    policies: &dyn CasePolicy,
) -> std::io::Result<EvalReport> {
    run_split_observed(project_root, split, harness, policies, &mut |_| {})
}

/// `run_split_with_harness`, calling `observe` as each case starts and finishes.
pub fn run_split_observed(
    project_root: &Path,
    split: SplitName,
    harness: Option<&Path>,
    policies: &dyn CasePolicy,
    observe: &mut dyn FnMut(CaseEvent<'_>),
) -> std::io::Result<EvalReport> {
    let ids = split::load(project_root, split)?;
    run_cases(project_root, split, &ids, harness, policies, 0, observe)
}

/// A real-model quality run excludes cases whose only purpose is to exercise a
/// deliberately failing tool call (unknown tool, forced timeout, guard bait).
/// Those remain in the scripted mechanics split. The coding cases get a
/// larger turn budget because a provider needs room to inspect and verify.
/// `observe` is called as each case starts and finishes.
pub fn run_model_split_observed(
    project_root: &Path,
    split: SplitName,
    harness: Option<&Path>,
    policies: &dyn CasePolicy,
    observe: &mut dyn FnMut(CaseEvent<'_>),
) -> std::io::Result<EvalReport> {
    let ids = split::load(project_root, split)?;
    let mut quality = Vec::new();
    for id in ids {
        let case = eval_case::load(&eval_case::case_path(project_root, id.as_str()))?;
        let mechanism_only = case.checks.iter().any(|check| {
            matches!(
                check.kind,
                harness_schema::CheckKind::GuardDenial
                    | harness_schema::CheckKind::ApprovalsRequired
            ) || (check.kind == harness_schema::CheckKind::ToolError
                && check.spec.tool_error != Some(false))
        });
        if !mechanism_only {
            quality.push(id);
        }
    }
    run_cases(
        project_root,
        split,
        &quality,
        harness,
        policies,
        12,
        observe,
    )
}

fn run_cases(
    project_root: &Path,
    split: SplitName,
    ids: &[CaseId],
    harness: Option<&Path>,
    policies: &dyn CasePolicy,
    turn_floor: u32,
    observe: &mut dyn FnMut(CaseEvent<'_>),
) -> std::io::Result<EvalReport> {
    let started = Instant::now();
    let suite_run_id = new_run_id();
    let mut cases: Vec<CaseResult> = Vec::with_capacity(ids.len());
    let total = ids.len();

    for (index, id) in ids.iter().enumerate() {
        observe(CaseEvent::Started { index, total, id });
        let mut case = eval_case::load(&eval_case::case_path(project_root, id.as_str()))?;
        if turn_floor > 0 {
            case.max_turns = case.max_turns.max(turn_floor);
        }
        let run_id = new_run_id();
        let policy = policies.for_case(&case);
        let outcome = case_runner::run_case_with_harness(
            project_root,
            &case,
            &run_id,
            index as u64,
            harness,
            policy,
        )?;
        observe(CaseEvent::Finished {
            index,
            total,
            result: &outcome.result,
        });
        cases.push(outcome.result);
    }

    let passed = cases.iter().filter(|case| case.passed).count() as u32;
    let total = cases.len() as u32;
    let report = EvalReport {
        v: 1,
        run_id: suite_run_id,
        created_at: now_ms() as i64,
        split: split.as_schema(),
        passed,
        total,
        score: score(passed, total),
        duration_ms: started.elapsed().as_millis() as u64,
        cases,
    };
    report_io::write(project_root, &report)?;
    Ok(report)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
