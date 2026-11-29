//! The single dispatch point. Built-in tools and external servers answer the
//! same trait; this loop owns framing, the initialize gate, argument
//! validation, approval policy, and the error-code mapping.

use std::collections::BTreeSet;
use std::fmt;
use std::io::{BufRead, Write};

use harness_schema::{
    schema_document, validate, ApprovalClass, ContentBlock, HarnessResultMeta, Implementation,
    InitializeRequest, InitializeResult, RequestId, ServerCapabilities, SideEffect, ToolCallParams,
    ToolCallResult, ToolDescriptor, ToolResultMeta, ToolsCapabilities, ToolsListResult,
};
use serde_json::Value;

use crate::error_codes;
use crate::harness_extensions::{Approval, HarnessMeta};
use crate::jsonrpc_frame::{Frame, RpcError};
use crate::method_names;
use crate::stdio_transport::{LineTransport, TransportError};

pub const SERVER_NAME: &str = "hmp-tool-server";

/// A provider may refuse a call before doing anything. The server maps the
/// refusal to the harness error domain; the alternative (a stringly error in
/// the content) would make the client guess.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    GuardDenied(String),
    ApprovalRequired(String),
    SandboxUnavailable(String),
    Mcp(String),
}

impl Refusal {
    fn into_rpc(self) -> RpcError {
        match self {
            Refusal::GuardDenied(detail) => RpcError::with_detail(
                error_codes::GUARD_DENIED,
                "guard denied the call",
                Value::String(detail),
            ),
            Refusal::ApprovalRequired(detail) => RpcError::with_detail(
                error_codes::APPROVAL_REQUIRED,
                "approval required",
                Value::String(detail),
            ),
            Refusal::SandboxUnavailable(detail) => RpcError::with_detail(
                error_codes::SANDBOX_UNAVAILABLE,
                "sandbox unavailable",
                Value::String(detail),
            ),
            Refusal::Mcp(detail) => RpcError::with_detail(
                error_codes::INTERNAL,
                "mcp tool failed",
                Value::String(detail),
            ),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolCallOutcome {
    pub content: Vec<ContentBlock>,
    pub structured: Option<Value>,
    pub is_error: bool,
    pub exit_code: Option<i32>,
    pub sandboxed: bool,
    pub duration_ms: u64,
    pub refusal: Option<Refusal>,
}

impl ToolCallOutcome {
    pub fn text(text: impl Into<String>, duration_ms: u64) -> Self {
        Self {
            content: vec![ContentBlock::text(text)],
            structured: None,
            is_error: false,
            exit_code: None,
            sandboxed: false,
            duration_ms,
            refusal: None,
        }
    }
}

pub trait ToolProvider {
    fn list_tools(&self) -> Vec<ToolDescriptor>;
    fn call(
        &mut self,
        name: &str,
        arguments: &Value,
        meta: Option<&HarnessMeta>,
    ) -> ToolCallOutcome;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServeError {
    Io(String),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeError::Io(message) => write!(f, "io: {message}"),
        }
    }
}

impl std::error::Error for ServeError {}

impl From<TransportError> for ServeError {
    fn from(error: TransportError) -> Self {
        ServeError::Io(error.to_string())
    }
}

pub fn serve(
    provider: &mut dyn ToolProvider,
    input: impl BufRead,
    output: impl Write,
) -> Result<(), ServeError> {
    let mut transport = LineTransport::new(input, output);
    let mut initialized = false;
    let mut cancelled: BTreeSet<String> = BTreeSet::new();

    loop {
        let frame = match transport.read_frame() {
            Ok(frame) => frame,
            Err(TransportError::Eof) => return Ok(()),
            Err(TransportError::TooLarge) => {
                reply_error(
                    &mut transport,
                    RequestId::Num(0),
                    RpcError::new(error_codes::INVALID_REQUEST),
                )?;
                continue;
            }
            Err(error) => {
                reply_error(
                    &mut transport,
                    RequestId::Num(0),
                    RpcError::with_detail(
                        error_codes::PARSE,
                        "could not parse the frame",
                        Value::String(error.to_string()),
                    ),
                )?;
                continue;
            }
        };

        match frame {
            Frame::Notification { method, params } => {
                if method == method_names::TOOLS_CANCEL {
                    if let Some(id) = params.as_ref().and_then(|params| params.get("requestId")) {
                        cancelled.insert(id_key(id));
                    }
                }
                // Progress and unknown notifications have no reply by design.
            }
            Frame::Request { id, method, params } => {
                if method == method_names::INITIALIZE {
                    if !matches!(&params, Some(Value::Object(_))) {
                        reply_error(
                            &mut transport,
                            id,
                            RpcError::new(error_codes::INVALID_PARAMS),
                        )?;
                        continue;
                    }
                    let parsed: Result<InitializeRequest, _> =
                        serde_json::from_value(params.unwrap_or_default());
                    match parsed {
                        Ok(request) => {
                            initialized = true;
                            let result = initialize_result(provider, &request);
                            reply(&mut transport, id, serde_json::to_value(result).unwrap())?;
                        }
                        Err(error) => reply_error(
                            &mut transport,
                            id,
                            RpcError::with_detail(
                                error_codes::INVALID_PARAMS,
                                "invalid initialize params",
                                Value::String(error.to_string()),
                            ),
                        )?,
                    }
                    continue;
                }

                if !initialized {
                    reply_error(
                        &mut transport,
                        id,
                        RpcError::new(error_codes::NOT_INITIALIZED),
                    )?;
                    continue;
                }

                if cancelled.contains(&id.to_string()) {
                    reply_error(&mut transport, id, RpcError::new(error_codes::CANCELLED))?;
                    continue;
                }

                match method.as_str() {
                    method_names::PING => {
                        reply(&mut transport, id, Value::Object(Default::default()))?
                    }
                    method_names::TOOLS_LIST => {
                        let result = ToolsListResult {
                            tools: provider.list_tools(),
                        };
                        reply(&mut transport, id, serde_json::to_value(result).unwrap())?;
                    }
                    method_names::TOOLS_CALL => match call_tool(provider, params) {
                        Ok(result) => {
                            let encoded = serde_json::to_value(&result).unwrap();
                            let schema =
                                schema_document::document("hmp/tool-call-result.schema.json")
                                    .expect("tool-call-result schema");
                            if let Err(errors) = validate(&schema, &encoded) {
                                reply_error(
                                    &mut transport,
                                    id,
                                    RpcError::with_detail(
                                        error_codes::INTERNAL,
                                        "tool result violates its schema",
                                        serde_json::to_value(errors).unwrap_or_default(),
                                    ),
                                )?;
                            } else {
                                reply(&mut transport, id, encoded)?;
                            }
                        }
                        Err(error) => reply_error(&mut transport, id, error)?,
                    },
                    other => reply_error(
                        &mut transport,
                        id,
                        RpcError::with_detail(
                            error_codes::METHOD_NOT_FOUND,
                            format!("unknown method `{other}`"),
                            Value::String(other.to_string()),
                        ),
                    )?,
                }
            }
            // A client never responds to a server in this transport.
            Frame::Response { .. } | Frame::Error { .. } => {}
        }
    }
}

fn initialize_result(provider: &dyn ToolProvider, request: &InitializeRequest) -> InitializeResult {
    let mut side_effects: Vec<SideEffect> = Vec::new();
    for descriptor in provider.list_tools() {
        if !side_effects.contains(&descriptor.side_effects) {
            side_effects.push(descriptor.side_effects);
        }
    }
    InitializeResult {
        protocol_version: request.protocol_version.clone(),
        capabilities: ServerCapabilities {
            tools: ToolsCapabilities {
                list_changed: false,
                cancel: true,
                progress: true,
            },
        },
        server_info: Implementation {
            name: SERVER_NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        side_effects,
        extension: "hmp/1.0".to_string(),
    }
}

fn call_tool(
    provider: &mut dyn ToolProvider,
    params: Option<Value>,
) -> Result<ToolCallResult, RpcError> {
    let value = params.ok_or_else(|| RpcError::new(error_codes::INVALID_PARAMS))?;
    let call: ToolCallParams = serde_json::from_value(value).map_err(|error| {
        RpcError::with_detail(
            error_codes::INVALID_PARAMS,
            "tools/call params do not match the schema",
            Value::String(error.to_string()),
        )
    })?;

    let descriptors = provider.list_tools();
    let descriptor = descriptors
        .iter()
        .find(|descriptor| descriptor.name == call.name)
        .ok_or_else(|| {
            RpcError::with_detail(
                error_codes::TOOL_NOT_FOUND,
                format!("unknown tool `{}`", call.name),
                Value::String(call.name.clone()),
            )
        })?;

    if let Err(errors) = validate(&descriptor.input_schema, &call.arguments) {
        return Err(RpcError::with_detail(
            error_codes::INVALID_ARGUMENTS,
            format!("invalid arguments for `{}`", call.name),
            serde_json::to_value(errors).unwrap_or_default(),
        ));
    }

    let meta = call.meta.as_ref().map(|meta| HarnessMeta {
        run_id: meta.harness.run_id.clone(),
        turn: meta.harness.turn,
        step_id: meta.harness.step_id.clone(),
        deadline_ms: meta.harness.deadline_ms,
        approval: Approval::from(meta.harness.approval),
    });

    if let Some(meta) = &meta {
        if meta.approval == Approval::Denied {
            return Err(Refusal::GuardDenied("the caller denied this call".into()).into_rpc());
        }
    }
    if descriptor.approval == ApprovalClass::Always
        && meta
            .as_ref()
            .map(|meta| meta.approval != Approval::Granted)
            .unwrap_or(true)
    {
        return Err(Refusal::ApprovalRequired(format!(
            "`{}` requires an explicit approval",
            descriptor.name
        ))
        .into_rpc());
    }

    let outcome = provider.call(&call.name, &call.arguments, meta.as_ref());
    if let Some(refusal) = outcome.refusal {
        return Err(refusal.into_rpc());
    }

    let mut content = outcome.content;
    if content.is_empty() {
        content.push(ContentBlock::text(""));
    }
    Ok(ToolCallResult {
        content,
        structured_content: outcome.structured,
        is_error: outcome.is_error,
        meta: ToolResultMeta {
            harness: HarnessResultMeta {
                duration_ms: outcome.duration_ms,
                exit_code: outcome.exit_code,
                sandboxed: outcome.sandboxed,
            },
        },
    })
}

fn reply(
    transport: &mut LineTransport<impl BufRead, impl Write>,
    id: RequestId,
    result: Value,
) -> Result<(), ServeError> {
    transport.write_frame(&Frame::Response { id, result })?;
    Ok(())
}

fn reply_error(
    transport: &mut LineTransport<impl BufRead, impl Write>,
    id: RequestId,
    error: RpcError,
) -> Result<(), ServeError> {
    transport.write_frame(&Frame::Error { id, error })?;
    Ok(())
}

fn id_key(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}
