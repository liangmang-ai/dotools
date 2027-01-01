//! Developer CLI (`dotools plugin init | validate | dev | pack`):
//! - Scaffolds declarative & TS/JS plugin templates
//! - Validates `plugin.json` via the exact same strict validator used by host & MCP
//! - Live-reloads plugins via host IPC during development

pub const CRATE_NAME: &str = "dotools-cli";
