//! Authoritative host local IPC server module (JSON-RPC 2.0 over verified UDS / Named Pipe).
//! Implemented in Phase 2 together with `dotools-mcp`.

use crate::service::{AppService, HOST_VERSION};
use dotools_platform::{
    VerifiedPeerIdentity, read_jsonrpc_request, transport::LocalIpcListener, write_jsonrpc_response,
};
use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, HelloReply, IPC_PROTOCOL_VERSION, IpcParams, IpcResult,
    JsonRpcResponse, sha256_hex,
};
use std::sync::Arc;
use tokio::io::BufReader;

/// Serves local IPC clients against the single authoritative `AppService`.
pub async fn serve_local_ipc(
    service: Arc<AppService>,
    listener: LocalIpcListener,
) -> DomainResult<()> {
    loop {
        let (stream, peer) = listener.accept().await?;
        let svc = service.clone();
        tokio::spawn(async move {
            let _ = handle_connection(svc, stream, peer).await;
        });
    }
}

async fn handle_connection<S>(
    service: Arc<AppService>,
    stream: S,
    peer: VerifiedPeerIdentity,
) -> DomainResult<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (r, mut w) = tokio::io::split(stream);
    let mut reader = BufReader::new(r);

    // 1. Mandatory Hello handshake
    let Some(hello_req) = read_jsonrpc_request(&mut reader).await? else {
        return Ok(());
    };
    let assigned_client_id = match hello_req.params {
        IpcParams::Hello(hello) => {
            if hello.protocol_version != IPC_PROTOCOL_VERSION {
                let resp = JsonRpcResponse::err(
                    hello_req.id,
                    DomainError::new(
                        ErrorCode::ProtocolMismatch,
                        format!(
                            "unsupported IPC protocol version {}; host supports {}",
                            hello.protocol_version, IPC_PROTOCOL_VERSION
                        ),
                    ),
                );
                let _ = write_jsonrpc_response(&mut w, &resp).await;
                return Ok(());
            }
            // Bind client ID deterministically to verified OS peer identity + client label
            let fingerprint = sha256_hex(
                format!("{}::{}", peer.os_uid_or_sid, hello.client_name.trim()).as_bytes(),
            );
            let cid = format!("mcp-{}", &fingerprint[..16]);
            let _ = service.storage.get_or_create_client_grants(&cid);
            let resp = JsonRpcResponse::ok(
                hello_req.id,
                IpcResult::Hello(HelloReply {
                    protocol_version: IPC_PROTOCOL_VERSION,
                    host_version: HOST_VERSION.to_string(),
                    assigned_client_id: cid.clone(),
                    safe_mode: service.safe_mode,
                }),
            );
            write_jsonrpc_response(&mut w, &resp).await?;
            cid
        }
        _ => {
            let resp = JsonRpcResponse::err(
                hello_req.id,
                DomainError::new(
                    ErrorCode::ProtocolMismatch,
                    "first IPC frame must be a `hello` handshake",
                ),
            );
            let _ = write_jsonrpc_response(&mut w, &resp).await;
            return Ok(());
        }
    };

    // 2. Command loop
    while let Some(req) = read_jsonrpc_request(&mut reader).await? {
        let resp = match req.params {
            IpcParams::Command { meta, command } => {
                match service
                    .dispatch_ipc_command(&assigned_client_id, &meta, command)
                    .await
                {
                    Ok(payload) => {
                        JsonRpcResponse::ok(req.id, IpcResult::Payload(Box::new(payload)))
                    }
                    Err(err) => JsonRpcResponse::err(req.id, err),
                }
            }
            IpcParams::Hello(_) => JsonRpcResponse::err(
                req.id,
                DomainError::new(
                    ErrorCode::ProtocolMismatch,
                    "duplicate `hello` handshake on established IPC session",
                ),
            ),
        };
        write_jsonrpc_response(&mut w, &resp).await?;
    }
    Ok(())
}
