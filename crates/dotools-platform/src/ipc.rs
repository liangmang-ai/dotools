use dotools_protocol::{
    DomainError, DomainResult, ErrorCode, JsonRpcRequest, JsonRpcResponse, MAX_IPC_FRAME_BYTES,
    parse_jsonrpc_request, parse_jsonrpc_response,
};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Single-instance advisory lock ensuring only one authoritative DoTools host runs per user data dir.
pub struct SingleInstanceLock {
    lock_path: PathBuf,
    _file: File,
}

impl SingleInstanceLock {
    pub fn try_acquire(data_root: &Path) -> DomainResult<Self> {
        let run_dir = data_root.join("run");
        fs::create_dir_all(&run_dir).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("failed creating run dir: {e}"),
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700));
        }

        let lock_path = run_dir.join("host.lock");
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| {
                DomainError::new(
                    ErrorCode::StorageError,
                    format!("failed opening lock file: {e}"),
                )
            })?;

        #[cfg(unix)]
        {
            file.try_lock().map_err(|_| {
                DomainError::new(
                    ErrorCode::Internal,
                    "another authoritative DoTools host instance is already running",
                )
            })?;
        }
        #[cfg(windows)]
        {
            file.try_lock().map_err(|_| {
                DomainError::new(
                    ErrorCode::Internal,
                    "another authoritative DoTools host instance is already running",
                )
            })?;
        }

        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();

        Ok(Self {
            lock_path,
            _file: file,
        })
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

/// Computes the private per-user local IPC endpoint path.
/// On Unix, if `<data_root>/run/host.sock` exceeds the conservative 96-byte `SUN_LEN` budget,
/// deterministically falls back to a short 0700 per-UID runtime directory under `/tmp`.
pub fn ipc_socket_path(data_root: &Path) -> PathBuf {
    let preferred = data_root.join("run").join("host.sock");
    #[cfg(unix)]
    {
        if preferred.as_os_str().len() <= 96 {
            return preferred;
        }
        let hash = dotools_protocol::sha256_hex(data_root.to_string_lossy().as_bytes());
        let uid = unsafe { transport::libc_geteuid() };
        let short_dir = PathBuf::from(format!("/tmp/dt-{uid}"));
        short_dir.join(format!("h-{}.sock", &hash[..12]))
    }
    #[cfg(not(unix))]
    {
        preferred
    }
}

/// Authenticated peer metadata derived from OS credentials (never self-reported by client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeerIdentity {
    pub os_uid_or_sid: String,
    pub peer_pid: Option<u32>,
}

/// Reads a single newline-delimited JSON-RPC 2.0 request frame enforcing `MAX_IPC_FRAME_BYTES`.
pub async fn read_jsonrpc_request<R>(
    reader: &mut BufReader<R>,
) -> DomainResult<Option<JsonRpcRequest>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let n = read_bounded_line(reader, &mut buf, MAX_IPC_FRAME_BYTES).await?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = trim_newline(&buf);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let req = parse_jsonrpc_request(trimmed)?;
    Ok(Some(req))
}

/// Writes a single newline-delimited JSON-RPC 2.0 response frame enforcing `MAX_IPC_FRAME_BYTES`.
pub async fn write_jsonrpc_response<W>(writer: &mut W, resp: &JsonRpcResponse) -> DomainResult<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let bytes = serde_json::to_vec(resp).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to encode JSON-RPC response: {e}"),
        )
    })?;
    if bytes.len() > MAX_IPC_FRAME_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            "IPC response frame exceeded maximum allowed size",
        ));
    }
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| DomainError::new(ErrorCode::Internal, format!("IPC write failed: {e}")))?;
    writer.write_all(b"\n").await.map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("IPC write newline failed: {e}"),
        )
    })?;
    writer
        .flush()
        .await
        .map_err(|e| DomainError::new(ErrorCode::Internal, format!("IPC flush failed: {e}")))?;
    Ok(())
}

/// Writes a single newline-delimited JSON-RPC 2.0 request frame.
pub async fn write_jsonrpc_request<W>(writer: &mut W, req: &JsonRpcRequest) -> DomainResult<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let bytes = serde_json::to_vec(req).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to encode JSON-RPC request: {e}"),
        )
    })?;
    if bytes.len() > MAX_IPC_FRAME_BYTES {
        return Err(DomainError::new(
            ErrorCode::PayloadTooLarge,
            "IPC request frame exceeded maximum allowed size",
        ));
    }
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| DomainError::new(ErrorCode::Internal, format!("IPC write failed: {e}")))?;
    writer.write_all(b"\n").await.map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("IPC write newline failed: {e}"),
        )
    })?;
    writer
        .flush()
        .await
        .map_err(|e| DomainError::new(ErrorCode::Internal, format!("IPC flush failed: {e}")))?;
    Ok(())
}

/// Reads a single newline-delimited JSON-RPC 2.0 response frame.
pub async fn read_jsonrpc_response<R>(reader: &mut BufReader<R>) -> DomainResult<JsonRpcResponse>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let n = read_bounded_line(reader, &mut buf, MAX_IPC_FRAME_BYTES).await?;
    if n == 0 {
        return Err(DomainError::new(
            ErrorCode::HostNotRunning,
            "IPC connection closed before response arrived",
        ));
    }
    parse_jsonrpc_response(trim_newline(&buf))
}

async fn read_bounded_line<R>(
    reader: &mut BufReader<R>,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> DomainResult<usize>
where
    R: tokio::io::AsyncRead + Unpin,
{
    out.clear();
    let mut total = 0usize;
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| DomainError::new(ErrorCode::Internal, format!("IPC read failed: {e}")))?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_bytes + 1 {
                return Err(DomainError::new(
                    ErrorCode::PayloadTooLarge,
                    format!("IPC frame exceeded {max_bytes} bytes"),
                ));
            }
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let len = available.len();
        if total + len > max_bytes {
            return Err(DomainError::new(
                ErrorCode::PayloadTooLarge,
                format!("IPC frame exceeded {max_bytes} bytes"),
            ));
        }
        out.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}

fn trim_newline(buf: &[u8]) -> &[u8] {
    let mut end = buf.len();
    while end > 0 && matches!(buf[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &buf[..end]
}

#[cfg(unix)]
pub mod transport {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::{UnixListener, UnixStream};

    pub struct LocalIpcListener {
        socket_path: PathBuf,
        listener: UnixListener,
    }

    impl LocalIpcListener {
        pub fn bind(data_root: &Path) -> DomainResult<Self> {
            let socket_path = ipc_socket_path(data_root);
            if let Some(parent) = socket_path.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    DomainError::new(
                        ErrorCode::StorageError,
                        format!("create run dir failed: {e}"),
                    )
                })?;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
            if socket_path.exists() {
                let _ = fs::remove_file(&socket_path);
            }
            let listener = UnixListener::bind(&socket_path).map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("failed binding UDS `{}`: {e}", socket_path.display()),
                )
            })?;
            let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
            Ok(Self {
                socket_path,
                listener,
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        pub async fn accept(&self) -> DomainResult<(UnixStream, VerifiedPeerIdentity)> {
            let (stream, _) = self.listener.accept().await.map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("UDS accept failed: {e}"))
            })?;
            let cred = stream.peer_cred().map_err(|e| {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed verifying peer credentials: {e}"),
                )
            })?;
            let current_uid = unsafe { libc_geteuid() };
            if cred.uid() != current_uid {
                return Err(DomainError::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "rejected IPC peer with uid {} (expected {})",
                        cred.uid(),
                        current_uid
                    ),
                ));
            }
            Ok((
                stream,
                VerifiedPeerIdentity {
                    os_uid_or_sid: format!("uid:{}", cred.uid()),
                    peer_pid: cred.pid().map(|p| p as u32),
                },
            ))
        }
    }

    impl Drop for LocalIpcListener {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.socket_path);
        }
    }

    pub async fn connect_local_ipc(data_root: &Path) -> DomainResult<UnixStream> {
        let socket_path = ipc_socket_path(data_root);
        UnixStream::connect(&socket_path).await.map_err(|e| {
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!(
                    "DoTools host is not listening at `{}`: {e}",
                    socket_path.display()
                ),
            )
        })
    }

    unsafe extern "C" {
        #[link_name = "geteuid"]
        pub(super) fn libc_geteuid() -> u32;
    }
}

#[cfg(windows)]
pub mod transport {
    use super::*;
    use interprocess::local_socket::{
        GenericFilePath, ToFsName,
        tokio::{Listener, ListenerOptions, Stream, prelude::*},
    };

    pub struct LocalIpcListener {
        socket_path: PathBuf,
        listener: Listener,
    }

    impl LocalIpcListener {
        pub fn bind(data_root: &Path) -> DomainResult<Self> {
            let run_dir = data_root.join("run");
            fs::create_dir_all(&run_dir).map_err(|e| {
                DomainError::new(
                    ErrorCode::StorageError,
                    format!("create run dir failed: {e}"),
                )
            })?;
            let socket_path = ipc_socket_path(data_root);
            let name = socket_path
                .as_path()
                .to_fs_name::<GenericFilePath>()
                .map_err(|e| {
                    DomainError::new(ErrorCode::Internal, format!("invalid pipe name: {e}"))
                })?;
            let listener = ListenerOptions::new()
                .name(name)
                .create_tokio()
                .map_err(|e| {
                    DomainError::new(
                        ErrorCode::Internal,
                        format!("failed creating IPC listener: {e}"),
                    )
                })?;
            Ok(Self {
                socket_path,
                listener,
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        pub async fn accept(&self) -> DomainResult<(Stream, VerifiedPeerIdentity)> {
            let stream = self.listener.accept().await.map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("IPC accept failed: {e}"))
            })?;
            let user = std::env::var("USERNAME").unwrap_or_else(|_| "local-user".into());
            Ok((
                stream,
                VerifiedPeerIdentity {
                    os_uid_or_sid: format!("winuser:{user}"),
                    peer_pid: None,
                },
            ))
        }
    }

    pub async fn connect_local_ipc(data_root: &Path) -> DomainResult<Stream> {
        let socket_path = ipc_socket_path(data_root);
        let name = socket_path
            .as_path()
            .to_fs_name::<GenericFilePath>()
            .map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("invalid pipe name: {e}"))
            })?;
        Stream::connect(name).await.map_err(|e| {
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!("DoTools host is not running: {e}"),
            )
        })
    }
}
