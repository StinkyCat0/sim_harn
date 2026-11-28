//! Minimal MCP stdio client. One child per server; tools are advertised with
//! approval required because MCP annotations are advisory, not a security
//! boundary.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use harness_protocol::tool_server::{ToolCallOutcome, ToolProvider};
use harness_protocol::Refusal;
use harness_schema::{ApprovalClass, ContentBlock, SandboxClass, SideEffect, ToolDescriptor};
use serde_json::{json, Value};

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<String>,
    next_id: u64,
}

impl McpClient {
    pub fn spawn(server: &McpServer) -> Result<Self, String> {
        let mut command = Command::new(&server.command);
        command
            .args(&server.args)
            .envs(server.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = command
            .spawn()
            .map_err(|error| format!("spawn mcp `{}`: {error}", server.command))?;
        let stdin = child.stdin.take().ok_or("mcp stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("mcp stdout unavailable")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            rx,
            next_id: 1,
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|error| error.to_string())?;
        writeln!(self.stdin, "{line}").map_err(|error| error.to_string())?;
        self.stdin.flush().map_err(|error| error.to_string())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let line = self
                .rx
                .recv_timeout(remaining)
                .map_err(|_| format!("mcp `{method}` timed out"))?;
            let value: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                return Err(error.to_string());
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
        Err(format!("mcp `{method}` timed out"))
    }

    pub fn initialize(&mut self) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "sim_harn", "version": env!("CARGO_PKG_VERSION") }
            }),
        )?;
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .map_err(|error| error.to_string())?;
        writeln!(self.stdin, "{line}").map_err(|error| error.to_string())?;
        let _ = self.stdin.flush();
        Ok(())
    }

    pub fn tools(&mut self) -> Result<Vec<ToolDescriptor>, String> {
        let result = self.request("tools/list", json!({}))?;
        let tools = result
            .get("tools")
            .and_then(Value::as_array)
            .ok_or("mcp tools/list returned no tools")?;
        let mut out = Vec::new();
        for tool in tools {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            let read_only = tool
                .get("annotations")
                .and_then(|annotations| annotations.get("readOnlyHint"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out.push(ToolDescriptor {
                name: name.to_string(),
                title: name.to_string(),
                description: tool
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP tool")
                    .to_string(),
                input_schema: tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
                side_effects: if read_only {
                    SideEffect::Read
                } else {
                    SideEffect::Exec
                },
                sandbox: SandboxClass::Optional,
                approval: ApprovalClass::Always,
                timeout_ms: 60_000,
                version: "mcp".into(),
            });
        }
        Ok(out)
    }

    pub fn call(&mut self, name: &str, arguments: &Value) -> ToolCallOutcome {
        let started = std::time::Instant::now();
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let elapsed = started.elapsed().as_millis() as u64;
        let result = match result {
            Ok(result) => result,
            Err(error) => return failure(error, elapsed),
        };
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut content = Vec::new();
        if let Some(blocks) = result.get("content").and_then(Value::as_array) {
            for block in blocks {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    content.push(ContentBlock::text(text));
                }
            }
        } else if let Some(structured) = result.get("structuredContent") {
            content.push(ContentBlock::text(structured.to_string()));
        }
        ToolCallOutcome {
            content,
            structured: result.get("structuredContent").cloned(),
            is_error,
            exit_code: None,
            sandboxed: false,
            duration_ms: elapsed,
            refusal: None,
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn failure(error: String, duration_ms: u64) -> ToolCallOutcome {
    ToolCallOutcome {
        content: Vec::new(),
        structured: None,
        is_error: true,
        exit_code: None,
        sandboxed: false,
        duration_ms,
        refusal: Some(Refusal::Mcp(error)),
    }
}

#[derive(Clone, Debug)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub fn load_servers(root: &std::path::Path) -> Result<Vec<McpServer>, String> {
    let path = root.join(".sim_harn").join("mcp.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(Vec::new());
    };
    let value: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let servers = value
        .get("servers")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .ok_or("mcp.json must be an array or contain a `servers` array")?;
    let mut out = Vec::new();
    for server in servers {
        let Some(command) = server.get("command").and_then(Value::as_str) else {
            continue;
        };
        let name = server
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(command)
            .to_string();
        let args = server
            .get("args")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let env = server
            .get("env")
            .and_then(Value::as_object)
            .map(|values| {
                values
                    .iter()
                    .filter_map(|(key, value)| {
                        value.as_str().map(|value| (key.clone(), value.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.push(McpServer {
            name,
            command: command.to_string(),
            args,
            env,
        });
    }
    Ok(out)
}

pub struct McpProvider {
    pub name: String,
    pub client: McpClient,
    pub tools: Vec<ToolDescriptor>,
}

impl McpProvider {
    pub fn connect(server: &McpServer) -> Result<Self, String> {
        let mut client = McpClient::spawn(server)?;
        client.initialize()?;
        let tools = client.tools()?;
        Ok(Self {
            name: server.name.clone(),
            client,
            tools,
        })
    }
}

pub struct CompositeProvider {
    pub primary: crate::dispatch::BuiltinProvider,
    pub mcp: Vec<McpProvider>,
}

impl ToolProvider for CompositeProvider {
    fn list_tools(&self) -> Vec<ToolDescriptor> {
        let mut tools = self.primary.list_tools();
        for server in &self.mcp {
            tools.extend(server.tools.clone());
        }
        tools
    }

    fn call(
        &mut self,
        name: &str,
        arguments: &Value,
        meta: Option<&harness_protocol::HarnessMeta>,
    ) -> ToolCallOutcome {
        for server in &mut self.mcp {
            if server.tools.iter().any(|tool| tool.name == name) {
                return server.client.call(name, arguments);
            }
        }
        self.primary.call(name, arguments, meta)
    }
}
