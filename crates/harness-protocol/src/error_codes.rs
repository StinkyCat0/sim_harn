//! JSON-RPC codes plus the harness domain. The numeric values are the wire
//! contract; clients branch on `data.kind`, not on the message.

pub const PARSE: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL: i32 = -32603;

pub const GUARD_DENIED: i32 = -32001;
pub const APPROVAL_REQUIRED: i32 = -32002;
pub const TOOL_NOT_FOUND: i32 = -32003;
pub const INVALID_ARGUMENTS: i32 = -32004;
pub const BUDGET_EXHAUSTED: i32 = -32005;
pub const SANDBOX_UNAVAILABLE: i32 = -32006;
pub const TIMEOUT: i32 = -32007;
pub const CANCELLED: i32 = -32008;
pub const NOT_INITIALIZED: i32 = -32010;

pub fn kind(code: i32) -> &'static str {
    match code {
        PARSE => "parse_error",
        INVALID_REQUEST => "invalid_request",
        METHOD_NOT_FOUND => "method_not_found",
        INVALID_PARAMS => "invalid_params",
        INTERNAL => "internal",
        GUARD_DENIED => "guard_denied",
        APPROVAL_REQUIRED => "approval_required",
        TOOL_NOT_FOUND => "tool_not_found",
        INVALID_ARGUMENTS => "invalid_arguments",
        BUDGET_EXHAUSTED => "budget_exhausted",
        SANDBOX_UNAVAILABLE => "sandbox_unavailable",
        TIMEOUT => "timeout",
        CANCELLED => "cancelled",
        NOT_INITIALIZED => "not_initialized",
        _ => "internal",
    }
}
