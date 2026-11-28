//! HMP: newline-delimited JSON-RPC 2.0 between the harness and a tool server.

pub mod echo;
pub mod error_codes;
pub mod harness_extensions;
pub mod jsonrpc_frame;
pub mod method_names;
pub mod stdio_transport;
pub mod tool_client;
pub mod tool_server;

pub use harness_extensions::{Approval, HarnessMeta};
pub use harness_schema::RequestId;
pub use jsonrpc_frame::{parse_line, to_line, Frame, FrameError, RpcError};
pub use stdio_transport::{LineReader, LineTransport, TransportError, MAX_LINE};
pub use tool_client::{ToolClient, ToolClientError};
pub use tool_server::{serve, Refusal, ServeError, ToolCallOutcome, ToolProvider, SERVER_NAME};
