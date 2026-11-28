//! Delegation is a nested loop with its own trace and run id. The parent gets
//! a `SubRun` summary; nothing about the child's scratch state leaks upward.

use crate::agent_loop::{run_loop, RunContext};
use crate::policy::Policy;
use crate::run_report::{RunReport, SubRun};

pub fn summarize(agent: &str, task: &str, report: RunReport) -> SubRun {
    let summary = report
        .final_text
        .clone()
        .unwrap_or_else(|| report.reason.clone());
    SubRun {
        agent: agent.to_string(),
        task: task.to_string(),
        status: report.status,
        turns: report.turns,
        tool_calls: report.tool_calls,
        tokens: report.tokens,
        summary,
        duration_ms: report.duration_ms,
        steps: report.steps,
    }
}

pub fn run_child(
    prompt: &str,
    ctx: &mut RunContext,
    policy: &mut dyn Policy,
    agent: &str,
    task: &str,
) -> SubRun {
    let report = run_loop(prompt, ctx, policy);
    summarize(agent, task, report)
}
