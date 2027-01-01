pub mod apps;
pub mod clipboard;
pub mod ipc;
pub mod notifications;
pub mod search;

pub use apps::{
    DiscoveredApp, discover_installed_apps, is_window_or_app_running, launch_app_native,
    open_path_native, open_url_native,
};
pub use clipboard::{ClipboardBackend, ForegroundWindowIdentity, OsClipboardBackend, PasteOutcome};
pub use ipc::{
    SingleInstanceLock, VerifiedPeerIdentity, ipc_socket_path, read_jsonrpc_request,
    read_jsonrpc_response, transport, write_jsonrpc_request, write_jsonrpc_response,
};
pub use notifications::{NotificationBackend, NotificationReceipt, OsNotificationBackend};
pub use search::{NoopPlatformSearch, PlatformFileHit, PlatformSearch};

use dotools_protocol::DomainResult;
use std::path::PathBuf;

/// Returns the default per-user DoTools local data root (`~/.dotools` or `DOTOOLS_DATA_DIR`).
pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("DOTOOLS_DATA_DIR")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".dotools")
}

/// Platform action abstraction injected into `dotools-plugin` / `dotools-core` for testability.
pub trait PlatformActions: Send + Sync {
    fn open_url(&self, url: &str) -> DomainResult<()>;
    fn open_path(&self, path: &str) -> DomainResult<()>;
    fn launch_app(&self, app_id: &str, args: &[String]) -> DomainResult<()>;
    fn is_window_running(&self, app_or_title: &str) -> DomainResult<bool>;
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

    fn launch_app(&self, app_id: &str, args: &[String]) -> DomainResult<()> {
        launch_app_native(app_id, args)
    }

    fn is_window_running(&self, app_or_title: &str) -> DomainResult<bool> {
        is_window_or_app_running(app_or_title)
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

    #[test]
    fn single_instance_lock_prevents_duplicate_hosts() {
        let dir = std::env::temp_dir().join(format!("dotools-lock-test-{}", Uuid::new_v4()));
        let lock1 = SingleInstanceLock::try_acquire(&dir).expect("first lock succeeds");
        assert!(SingleInstanceLock::try_acquire(&dir).is_err());
        drop(lock1);
        let _lock2 = SingleInstanceLock::try_acquire(&dir).expect("re-acquire after drop");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn local_ipc_uds_roundtrip_and_peer_uid_verification() {
        let dir = std::env::temp_dir().join(format!("dotools-ipc-test-{}", Uuid::new_v4()));
        let listener = transport::LocalIpcListener::bind(&dir).expect("bind UDS");

        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.expect("accept peer");
            assert!(!peer.os_uid_or_sid.is_empty());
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

        let client_stream = transport::connect_local_ipc(&dir).await.expect("connect");
        let (r, mut w) = tokio::io::split(client_stream);
        let mut reader = BufReader::new(r);

        let hello_req = JsonRpcRequest::hello(
            "h1",
            HelloRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                client_name: "test-mcp".into(),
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
