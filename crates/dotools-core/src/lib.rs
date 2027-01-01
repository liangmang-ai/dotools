//! Single authoritative DoTools host service:
//! - Unified `AppService` facade (sole business write authority)
//! - 3-dimension Reminder scheduler & wake/restart reconciliation
//! - Clipboard monitor & quota manager
//! - P0/P1 built-in services, Safe Mode, and Diagnostics
//! - `ipc` submodule: local IPC server, handshake, auth, dispatch & privacy filter

pub const CRATE_NAME: &str = "dotools-core";
