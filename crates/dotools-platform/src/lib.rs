//! Cross-platform OS abstractions for macOS & Windows:
//! - Application discovery & launching (NSWorkspace / Shell & AUMID)
//! - Native notifications & permission probing
//! - Clipboard access & sensitive marker checks
//! - Secure local IPC transport (private UDS with UID check / Named Pipe with DACL)
//! - Single-instance lock & foreground focus capture/verification

pub const CRATE_NAME: &str = "dotools-platform";
