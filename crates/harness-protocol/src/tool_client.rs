//! The client side of HMP: spawn a server, speak frames, and never let a hung
//! read block the harness. Each client owns one reader thread; every call has
//! a deadline, and a timeout cancels the request before returning.

use std::fmt;
use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use harness_schema::{
    ApprovalMeta, HarnessCallMeta, InitializeRequest, InitializeResult, RequestId, ToolCallMeta,
    ToolCallParams, ToolCallResult, ToolsListResult,
};
use serde_json::{json, Value};

use crate::harness_extensions::{Approval, HarnessMeta};
use crate::jsonrpc_frame::{to_line, Frame, RpcError};
use crate::method_names;
use crate::stdio_transport::LineReader;

#[derive(Clone, Debug, PartialEq)]
pub enum ToolClientError {
    Io(String),
    Timeout,
    Eof,
    Rpc(RpcError),
    Frame(String),
    Decode(String),
}

impl fmt::Display for ToolClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolClientError::Io(message) => write!(f, "io: {message}"),
            ToolClientError::Timeout => f.write_str("timed out"),
            ToolClientError::Eof => f.write_str("server closed the stream"),
            ToolClientError::Rpc(error) => {
                write!(f, "rpc {}: {}", error.code, error.message)
            }
            ToolClientError::Frame(message) => write!(f, "bad frame: {message}"),
            ToolClientError::Decode(message) => write!(f, "bad payload: {message}"),
        }
    }
}

impl std::error::Error for ToolClientError {}

pub struct ToolClient {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Result<Frame, String>>,
    reader: Option<JoinHandle<()>>,
    next_id: i64,
    server: Option<InitializeResult>,
}

impl ToolClient {
    pub fn spawn(
        program: &str,
        args: &[String],
        envs: &[(String, String)],
    ) -> Result<Self, ToolClientError> {
        let mut command = Command::new(program);
        command
            .args(args)
            .envs(
                envs.iter()
                    .map(|(key, value)| (key.as_str(), value.as_str())),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = command
            .spawn()
            .map_err(|error| ToolClientError::Io(format!("spawn `{program}`: {error}")))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");

        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut reader = LineReader::new(BufReader::new(stdout));
            loop {
                match reader.read_frame() {
                    Ok(Some(frame)) => {
                        if tx.send(Ok(frame)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(error) => {
                        let _ = tx.send(Err(error.to_string()));
                        return;
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            next_id: 1,
            server: None,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn initialize(&mut self) -> Result<InitializeResult, ToolClientError> {
        let params = serde_json::to_value(InitializeRequest {
            protocol_version: "2025-06-18".into(),
            capabilities: harness_schema::ClientCapabilities {
                tools: harness_schema::ClientToolsCapability {},
            },
            client_info: harness_schema::Implementation {
                name: "sim_harn".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
        })
        .expect("initialize request serializes");
        let result = self.request(method_names::INITIALIZE, params, Duration::from_secs(5))?;
        let parsed: InitializeResult = serde_json::from_value(result)
            .map_err(|error| ToolClientError::Decode(error.to_string()))?;
        self.server = Some(parsed.clone());
        Ok(parsed)
    }

    pub fn server(&self) -> Option<&InitializeResult> {
        self.server.as_ref()
    }

    pub fn list_tools(&mut self) -> Result<ToolsListResult, ToolClientError> {
        let result = self.request(
            method_names::TOOLS_LIST,
            Value::Object(Default::default()),
            Duration::from_secs(5),
        )?;
        serde_json::from_value(result).map_err(|error| ToolClientError::Decode(error.to_string()))
    }

    pub fn call(
        &mut self,
        name: &str,
        arguments: Value,
        meta: Option<&HarnessMeta>,
        timeout: Duration,
    ) -> Result<ToolCallResult, ToolClientError> {
        let meta = meta.map(|meta| ToolCallMeta {
            harness: HarnessCallMeta {
                run_id: meta.run_id.clone(),
                turn: meta.turn,
                step_id: meta.step_id.clone(),
                deadline_ms: meta.deadline_ms,
                approval: match meta.approval {
                    Approval::None => ApprovalMeta::None,
                    Approval::Granted => ApprovalMeta::Granted,
                    Approval::Denied => ApprovalMeta::Denied,
                },
            },
        });
        let params = serde_json::to_value(ToolCallParams {
            name: name.to_string(),
            arguments,
            meta,
        })
        .expect("call params serialize");
        let result = self.request(method_names::TOOLS_CALL, params, timeout)?;
        serde_json::from_value(result).map_err(|error| ToolClientError::Decode(error.to_string()))
    }

    pub fn cancel(&mut self, request_id: RequestId) -> Result<(), ToolClientError> {
        self.notify_cancelled(&request_id)
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ToolClientError> {
        let id = RequestId::Num(self.next_id);
        self.next_id += 1;
        self.write(&Frame::Request {
            id: id.clone(),
            method: method.to_string(),
            params: Some(params),
        })?;

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| Duration::from_millis(0));
            match self.rx.recv_timeout(remaining) {
                Ok(Ok(Frame::Response { id: got, result })) if got == id => return Ok(result),
                Ok(Ok(Frame::Error { id: got, error })) if got == id => {
                    return Err(ToolClientError::Rpc(error))
                }
                Ok(Ok(_)) => continue,
                Ok(Err(message)) => return Err(ToolClientError::Frame(message)),
                Err(RecvTimeoutError::Timeout) => {
                    let _ = self.notify_cancelled(&id);
                    return Err(ToolClientError::Timeout);
                }
                Err(RecvTimeoutError::Disconnected) => return Err(ToolClientError::Eof),
            }
        }
    }

    fn notify_cancelled(&mut self, id: &RequestId) -> Result<(), ToolClientError> {
        self.write(&Frame::Notification {
            method: method_names::TOOLS_CANCEL.to_string(),
            params: Some(json!({ "requestId": id })),
        })
    }

    fn write(&mut self, frame: &Frame) -> Result<(), ToolClientError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| ToolClientError::Io("stdin is closed".into()))?;
        let mut line = to_line(frame);
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|error| ToolClientError::Io(error.to_string()))
    }
}

impl Drop for ToolClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.stdin.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
