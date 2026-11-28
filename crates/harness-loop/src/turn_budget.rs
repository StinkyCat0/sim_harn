//! Budget arithmetic. Every check returns the exhausted limit plus the reason
//! that goes into the trace; the loop decides terminality.

use std::time::Duration;

use harness_schema::{Budget, BudgetLimit};

pub fn exhausted(
    budget: &Budget,
    turns: u32,
    tool_calls: u32,
    total_tokens: u32,
    elapsed: Duration,
) -> Option<(BudgetLimit, String)> {
    if turns >= budget.max_turns {
        return Some((
            BudgetLimit::Turns,
            format!("stopped after {} turns", budget.max_turns),
        ));
    }
    if tool_calls >= budget.max_tool_calls {
        return Some((
            BudgetLimit::ToolCalls,
            format!("tool-call ceiling {} reached", budget.max_tool_calls),
        ));
    }
    if total_tokens > budget.max_total_tokens {
        return Some((
            BudgetLimit::TotalTokens,
            format!("token ceiling {} reached", budget.max_total_tokens),
        ));
    }
    if elapsed > Duration::from_secs(budget.max_seconds) {
        return Some((
            BudgetLimit::Seconds,
            format!("stopped after {}s", budget.max_seconds),
        ));
    }
    None
}

pub fn context_exhausted(used: u32, effective: u32) -> Option<(BudgetLimit, String)> {
    (used > effective).then(|| {
        (
            BudgetLimit::ContextTokens,
            format!("context {used} exceeds the {effective} window"),
        )
    })
}
