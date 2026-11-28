//! Trace records. Every event is one line in `trace.jsonl`; the tag is the
//! event type and each variant declares only its own fields.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::budget::Budget;
use crate::ids::{HarnessDigest, RunId};
use crate::provenance::PolicyRef;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Completed,
    MaxTurns,
    MaxToolCalls,
    TokenBudget,
    Timeout,
    Stall,
    Cancelled,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardVerdictKind {
    Allow,
    RequireApproval,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BudgetLimit {
    Turns,
    ToolCalls,
    ContextTokens,
    TotalTokens,
    Seconds,
    Depth,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCallRef {
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TraceRecord {
    RunStarted {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        task: String,
        domain: String,
        benchmark: String,
        policy: PolicyRef,
        budget: Budget,
    },
    ContextCompiled {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        prompt_digest: HarnessDigest,
        used_tokens: u32,
        effective_tokens: u32,
    },
    ModelRequest {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        provider: String,
        model: String,
        prompt_digest: HarnessDigest,
    },
    ModelReply {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        text: String,
        tokens_in: u32,
        tokens_out: u32,
        tool_calls: Vec<ToolCallRef>,
    },
    ToolCall {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        name: String,
        arguments: Value,
    },
    ToolResult {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        name: String,
        is_error: bool,
        output: String,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        sandboxed: bool,
    },
    GuardVerdict {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        name: String,
        verdict: GuardVerdictKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
    },
    VerifyResult {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        command: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        duration_ms: u64,
        output: String,
    },
    LoopStalled {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        reason: String,
        repeats: u32,
    },
    BudgetExhausted {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        reason: String,
        limit: BudgetLimit,
    },
    SubrunStarted {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        agent: String,
        task: String,
    },
    SubrunFinished {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        agent: String,
        status: RunStatus,
        turns: u32,
        tool_calls: u32,
        summary: String,
    },
    RunFinished {
        v: u32,
        ts: i64,
        run_id: RunId,
        turn: u32,
        step: u32,
        status: RunStatus,
        reason: String,
        turns: u32,
        tool_calls: u32,
        tokens: u32,
        duration_ms: u64,
    },
}
