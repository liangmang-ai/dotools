//! Local MCP stdio proxy (`dotools mcp`):
//! - Bridges rmcp ServerHandler -> HostClient -> secure local IPC -> authoritative DoTools host
//! - Supports optional single-instance host auto-wakeup; NEVER directly writes local storage
//! - Ensures stdout carries ONLY MCP protocol frames; all logs go to stderr

pub const CRATE_NAME: &str = "dotools-mcp";
