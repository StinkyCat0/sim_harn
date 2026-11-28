//! Built-in tools, JSON-Schema arguments, and the dispatch that also serves
//! external HMP tool servers.

pub mod argument_validation;
pub mod dispatch;
pub mod edit_ops;
pub mod fs_ops;
pub mod glob;
pub mod mcp;
pub mod search;
pub mod shell_tool;
pub mod tool_catalog;

pub use dispatch::{BuiltinProvider, ToolFailure, Workspace};
pub use tool_catalog::{catalog, find};

#[cfg(test)]
mod tests;
