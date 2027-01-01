//! Local stdio MCP proxy. All resources and tools go through the host, including
//! the public plugin schema. No database, plugin directory or HTTP fallback.
//!
//! Use a stable label chosen by the launcher for each configured client. Never
//! derive it from untrusted MCP arguments or `initialize.clientInfo`.
//! The application must also direct its own tracing subscriber to stderr.

mod client;
mod server;
mod tools;

pub use client::{AutoWakeConfig, HostClient, HostSession};
pub use server::{McpServer, run_stdio_server};

pub const CRATE_NAME: &str = "dotools-mcp";

#[cfg(all(test, unix))]
mod tests;
