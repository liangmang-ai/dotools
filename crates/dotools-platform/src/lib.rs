pub mod apps;
pub mod clipboard;
pub mod ipc;
pub mod mcp_setup;
pub mod notifications;
#[cfg(windows)]
pub mod search;
mod startup;
pub use startup::show_startup_error;
#[cfg(target_os = "windows")]
mod windows;

pub use apps::{
    DiscoveredApp, discover_installed_apps, is_window_or_app_running, launch_app_native,
    open_path_native, open_url_native,
};
pub use clipboard::{ClipboardBackend, ForegroundWindowIdentity, OsClipboardBackend, PasteOutcome};
pub use ipc::{
    SingleInstanceLock, VerifiedPeerIdentity, ipc_socket_path, read_jsonrpc_request,
    read_jsonrpc_response, transport, write_jsonrpc_request, write_jsonrpc_response,
};
pub use mcp_setup::{
    McpClientInstallState, McpClientStatus, McpClientTarget, McpConfigPreflight, McpInstallOutcome,
    McpRemovalOptions, detect_all_clients, install_client_config, render_snippet,
    resolve_dotools_binary, uninstall_client_config, uninstall_client_config_with_options,
};
pub use notifications::{NotificationBackend, NotificationReceipt, OsNotificationBackend};

use dotools_protocol::DomainResult;
use std::path::{Path, PathBuf};

/// Returns the built-in default DoTools data root (`~/.dotools`), ignoring `DOTOOLS_DATA_DIR`.
pub fn unconfigured_default_data_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".dotools")
}

#[test]
fn both_readmes_document_the_actual_user_data_root() {
    let default_dir = unconfigured_default_data_dir();
    let suffix = default_dir.file_name().unwrap().to_str().unwrap();
    for guide in [
        include_str!("../../../README.md"),
        include_str!("../../../README_EN.md"),
    ] {
        assert!(guide.contains(&format!(r"%USERPROFILE%\{suffix}")));
        assert!(guide.contains(&format!("~/{suffix}")));
        assert!(!guide.contains(r"%APPDATA%\DoTools"));
        assert!(guide.contains("DOTOOLS_DATA_DIR") && guide.contains("--data-dir"));
    }
}

/// Returns the default per-user DoTools local data root (`~/.dotools` or `DOTOOLS_DATA_DIR`).
pub fn default_data_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("DOTOOLS_DATA_DIR")
        && !custom.to_string_lossy().trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    unconfigured_default_data_dir()
}

/// Normalizes `path` into a stable absolute path without lexically collapsing `..` across
/// symlinks: resolves relative paths against cwd, canonicalizes the deepest existing prefix
/// through the OS filesystem first, and only cleans `.` / `..` within the non-existent suffix.
pub fn normalize_path_absolute(path: &Path) -> PathBuf {
    use std::path::Component;
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };

    // Strip trailing `.` components before walking upward, but NEVER collapse `..` before
    // `canonicalize` resolves any preceding symlinked directory!
    let mut probe = PathBuf::new();
    for comp in abs.components() {
        if !matches!(comp, Component::CurDir) {
            probe.push(comp.as_os_str());
        }
    }

    let mut existing = probe.as_path();
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let base = loop {
        match std::fs::canonicalize(existing) {
            Ok(canon) => break canon,
            Err(_) => {
                // Pop the rightmost component; if it is `..`, walk up through its parent so
                // an existing symlinked prefix is still canonicalized cleanly.
                let Some(last) = existing.components().next_back() else {
                    break existing.to_path_buf();
                };
                match last {
                    Component::Normal(name) => {
                        suffix.push(name.to_os_string());
                        if let Some(parent) = existing.parent() {
                            existing = parent;
                            continue;
                        }
                        break existing.to_path_buf();
                    }
                    Component::ParentDir => {
                        // Do not pop through an unknown/non-existent parent without knowing if
                        // the prefix is a symlink; keep walking via `parent()` if available.
                        suffix.push(std::ffi::OsString::from(".."));
                        if let Some(parent) = existing.parent() {
                            existing = parent;
                            continue;
                        }
                        break existing.to_path_buf();
                    }
                    _ => break existing.to_path_buf(),
                }
            }
        }
    };

    let mut out = base;
    for part in suffix.into_iter().rev() {
        if part == ".." {
            out.pop();
        } else {
            out.push(part);
        }
    }
    // Canonicalize adds a verbatim prefix even for ordinary drive paths.
    // Keep it for long, UNC, reserved or otherwise non-portable paths.
    #[cfg(windows)]
    let out = dunce::simplified(&out).to_path_buf();
    out
}

/// If `active_data_dir` points to a non-default profile (via `--data-dir` or `DOTOOLS_DATA_DIR`),
/// returns its resolved absolute path so generated MCP configs bind to that exact profile.
pub fn resolve_custom_profile_data_dir(active_data_dir: &Path) -> Option<PathBuf> {
    let abs_active = normalize_path_absolute(active_data_dir);
    let abs_default = normalize_path_absolute(&unconfigured_default_data_dir());
    (abs_active != abs_default).then_some(abs_active)
}

/// Optional controls for an app already running at a catalog-resolved path.
pub trait RunningAppControl: Send + Sync {
    fn focus(&self, path: &str) -> DomainResult<()>;
    fn launch_new(&self, path: &str, args: &[String]) -> DomainResult<()>;
}

/// Platform action abstraction injected into `dotools-plugin` / `dotools-core` for testability.
pub trait PlatformActions: Send + Sync {
    fn open_url(&self, url: &str) -> DomainResult<()>;
    fn open_path(&self, path: &str) -> DomainResult<()>;
    fn launch_app(&self, app_id: &str, args: &[String]) -> DomainResult<()>;

    /// Navigate to a validated launcher destination after explicit local activation.
    fn navigate_local(&self, destination: &str, directory: bool) -> DomainResult<()> {
        if directory {
            self.open_path(destination)
        } else {
            self.open_url(destination)
        }
    }

    /// Native menu only. These actions are not part of the plugin action vocabulary.
    fn reveal_path(&self, _: &str) -> DomainResult<()> {
        Err(dotools_protocol::DomainError::new(
            dotools_protocol::ErrorCode::PermissionDenied,
            "file reveal unavailable",
        ))
    }
    fn choose_application(&self, _: &str) -> DomainResult<()> {
        Err(dotools_protocol::DomainError::new(
            dotools_protocol::ErrorCode::PermissionDenied,
            "application chooser unavailable",
        ))
    }
    fn is_window_running(&self, app_or_title: &str) -> DomainResult<bool>;

    fn is_app_running(&self, app: &DiscoveredApp) -> DomainResult<bool> {
        self.is_window_running(&app.name)
    }

    fn running_app_control(
        self: std::sync::Arc<Self>,
    ) -> Option<std::sync::Arc<dyn RunningAppControl>> {
        None
    }
}

#[derive(Debug, Default, Clone)]
pub struct OsPlatformActions;

impl PlatformActions for OsPlatformActions {
    fn open_url(&self, url: &str) -> DomainResult<()> {
        open_url_native(url)
    }

    fn open_path(&self, path: &str) -> DomainResult<()> {
        open_path_native(path)
    }

    #[cfg(windows)]
    fn navigate_local(&self, destination: &str, _: bool) -> DomainResult<()> {
        apps::navigate_local(destination)
    }

    #[cfg(target_os = "macos")]
    fn reveal_path(&self, path: &str) -> DomainResult<()> {
        std::process::Command::new("/usr/bin/open")
            .args(["-R", path])
            .status()
            .ok()
            .filter(|exit| exit.success())
            .map(|_| ())
            .ok_or_else(|| {
                dotools_protocol::DomainError::new(
                    dotools_protocol::ErrorCode::Internal,
                    "could not reveal file",
                )
            })
    }
    #[cfg(windows)]
    fn reveal_path(&self, path: &str) -> DomainResult<()> {
        apps::reveal_file(path)
    }

    #[cfg(windows)]
    fn choose_application(&self, path: &str) -> DomainResult<()> {
        apps::choose_application(path)
    }

    fn launch_app(&self, app_id: &str, args: &[String]) -> DomainResult<()> {
        launch_app_native(app_id, args)
    }

    fn is_window_running(&self, app_or_title: &str) -> DomainResult<bool> {
        is_window_or_app_running(app_or_title)
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn is_app_running(&self, app: &DiscoveredApp) -> DomainResult<bool> {
        apps::is_app_running(&app.path)
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn running_app_control(
        self: std::sync::Arc<Self>,
    ) -> Option<std::sync::Arc<dyn RunningAppControl>> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotools_protocol::{
        HelloReply, HelloRequest, IPC_PROTOCOL_VERSION, IpcCommand, IpcPayload, IpcResult,
        JsonRpcRequest, JsonRpcResponse, RequestMeta,
    };
    use tokio::io::BufReader;
    use uuid::Uuid;

    #[cfg(windows)]
    #[test]
    fn windows_local_paths_simplify_only_when_safe() {
        let local = std::env::current_dir().unwrap();
        let normalized = normalize_path_absolute(&local);
        assert!(!normalized.to_string_lossy().starts_with(r"\\?\"));
        let verbatim = std::fs::canonicalize(&local).unwrap();
        assert_eq!(normalize_path_absolute(&verbatim), normalized);
        for suffix in ["x".repeat(290), "literal.".into()] {
            assert!(
                normalize_path_absolute(&verbatim.join(suffix))
                    .to_string_lossy()
                    .starts_with(r"\\?\")
            );
        }
    }

    #[test]
    fn single_instance_lock_prevents_duplicate_hosts() {
        let dir = std::env::temp_dir().join(format!("dotools-lock-test-{}", Uuid::new_v4()));
        let lock1 = SingleInstanceLock::try_acquire(&dir).expect("first lock succeeds");
        assert!(SingleInstanceLock::try_acquire(&dir).is_err());
        assert!(
            SingleInstanceLock::try_acquire_or_running(&dir)
                .unwrap()
                .is_none()
        );
        assert!(
            matches!(SingleInstanceLock::try_acquire_or_running(lock1.lock_path()),
            Err(error) if error.code == dotools_protocol::ErrorCode::StorageError)
        );
        drop(lock1);
        let lock2 = SingleInstanceLock::try_acquire(&dir).expect("re-acquire after drop");
        drop(lock2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn local_ipc_roundtrip_and_peer_verification() {
        let dir = std::env::temp_dir().join(format!("dotools-ipc-test-{}", Uuid::new_v4()));
        let ((stream, peer), client_stream) = match transport::LocalIpcListener::bind(&dir) {
            Ok(listener) => {
                let (server, client) =
                    tokio::join!(listener.accept(), transport::connect_local_ipc(&dir));
                (server.expect("accept peer"), client.expect("connect"))
            }
            // Some macOS sandboxes deny bind(2). Exercise the same kernel peer
            // credential checks and wire protocol on an anonymous socket pair.
            #[cfg(target_os = "macos")]
            Err(e)
                if e.message.starts_with("failed binding UDS")
                    && e.message.contains("(os error 1)") =>
            {
                let (server, client) = tokio::net::UnixStream::pair().unwrap();
                let peer = transport::verify_unix_peer(&server).unwrap();
                assert_eq!(
                    peer.os_uid_or_sid,
                    transport::verify_unix_peer(&client).unwrap().os_uid_or_sid
                );
                ((server, peer), client)
            }
            Err(e) => panic!("bind local IPC: {e}"),
        };

        let server = tokio::spawn(async move {
            assert!(!peer.os_uid_or_sid.is_empty());
            #[cfg(windows)]
            {
                assert_eq!(peer.peer_pid, Some(std::process::id()));
                assert!(peer.os_uid_or_sid.starts_with("S-1-"));
                assert_eq!(
                    peer.os_uid_or_sid,
                    windows::process_user_sid(std::process::id()).unwrap()
                );
            }
            let (r, mut w) = tokio::io::split(stream);
            let mut reader = BufReader::new(r);

            let hello = read_jsonrpc_request(&mut reader)
                .await
                .unwrap()
                .expect("hello frame");
            assert_eq!(hello.method, "hello");
            write_jsonrpc_response(
                &mut w,
                &JsonRpcResponse::ok(
                    hello.id,
                    IpcResult::Hello(HelloReply {
                        protocol_version: IPC_PROTOCOL_VERSION,
                        supported_versions: Some(dotools_protocol::SUPPORTED_IPC_VERSIONS),
                        host_version: "0.1.0".into(),
                        assigned_client_id: "client-verified-1".into(),
                        safe_mode: false,
                    }),
                ),
            )
            .await
            .unwrap();

            let ping = read_jsonrpc_request(&mut reader)
                .await
                .unwrap()
                .expect("ping frame");
            assert_eq!(ping.method, "ping");
            write_jsonrpc_response(
                &mut w,
                &JsonRpcResponse::ok(
                    ping.id,
                    IpcResult::Payload(Box::new(IpcPayload::Pong {
                        host_version: "0.1.0".into(),
                    })),
                ),
            )
            .await
            .unwrap();
        });

        let (r, mut w) = tokio::io::split(client_stream);
        let mut reader = BufReader::new(r);

        let hello_req = JsonRpcRequest::hello(
            "h1",
            HelloRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                supported_versions: Some(dotools_protocol::SUPPORTED_IPC_VERSIONS),
                client_name: "test-mcp".into(),
                credential: Some(dotools_protocol::SessionCredential([11; 32])),
                client_version: "0.1.0".into(),
                pid: std::process::id(),
            },
        );
        write_jsonrpc_request(&mut w, &hello_req).await.unwrap();
        let hello_resp = read_jsonrpc_response(&mut reader).await.unwrap();
        assert!(matches!(hello_resp, JsonRpcResponse::Ok { .. }));

        let ping_req = JsonRpcRequest::command(
            RequestMeta {
                request_id: "p1".into(),
                idempotency_key: None,
                timeout_ms: Some(2000),
            },
            IpcCommand::Ping,
        );
        write_jsonrpc_request(&mut w, &ping_req).await.unwrap();
        let ping_resp = read_jsonrpc_response(&mut reader).await.unwrap();
        assert!(matches!(ping_resp, JsonRpcResponse::Ok { .. }));

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn macos_discovers_installed_applications() {
        #[cfg(target_os = "macos")]
        {
            let apps = discover_installed_apps();
            assert!(!apps.is_empty(), "expected macOS apps to be discovered");
        }
    }
}
