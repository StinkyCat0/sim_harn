//! Boundary objects and the one validator every layer uses.

pub mod budget;
pub mod content_block;
pub mod context_plan;
pub mod edit_manifest;
pub mod error_object;
pub mod eval_case;
pub mod eval_report;
pub mod harness_bundle;
pub mod hmp_frames;
pub mod ids;
pub mod provenance;
pub mod run_manifest;
pub mod schema_document;
pub mod sim_record;
pub mod tool_descriptor;
pub mod trace_record;
pub mod validator;

pub use budget::Budget;
pub use content_block::ContentBlock;
pub use context_plan::{ContextPlan, Fate, PlanStats, Priority, Segment, Source};
pub use edit_manifest::{Diff, EditManifest, EditOp, FileEdit, Predicted};
pub use error_object::{ErrorData, ErrorDetail, ErrorKind, ErrorObject};
pub use eval_case::{Check, CheckKind, CheckSpec, EvalCase, EvalWorkspace, WorkspaceFile};
pub use eval_report::{CaseResult, CheckResult, EvalReport};
pub use harness_bundle::{
    HarnessBundle, Middleware, MiddlewareConfig, MiddlewareKind, PromptPolicy,
};
pub use hmp_frames::{
    ApprovalMeta, ClientCapabilities, ClientToolsCapability, ErrorFrame, HarnessCallMeta,
    HarnessResultMeta, HmpFrame, Implementation, InitializeRequest, InitializeResult,
    NotificationFrame, RequestFrame, RequestId, ResponseFrame, RpcVersion, ServerCapabilities,
    ToolCallMeta, ToolCallParams, ToolCallResult, ToolResultMeta, ToolsCapabilities,
    ToolsListResult,
};
pub use ids::{
    AttemptId, BundleId, CaseId, HarnessDigest, IdError, ProblemId, RunId, StepId, TurnId,
};
pub use provenance::{PolicyRef, Provenance};
pub use run_manifest::{RunManifest, Split};
pub use sim_record::{Attempt, CarriedFrom, Problem, SimRecord};
pub use tool_descriptor::{ApprovalClass, SandboxClass, SideEffect, ToolDescriptor};
pub use trace_record::{BudgetLimit, GuardVerdictKind, RunStatus, ToolCallRef, TraceRecord};
pub use validator::{validate, ValidationError};
