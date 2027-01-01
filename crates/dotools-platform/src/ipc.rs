use dotools_protocol::{
    DEFAULT_IPC_TIMEOUT_MS, DomainError, DomainResult, ErrorCode, JsonRpcRequest, JsonRpcResponse,
    MAX_IPC_FRAME_BYTES, parse_jsonrpc_request, parse_jsonrpc_response,
};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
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
            fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed setting 0700 on run dir: {e}"),
                )
            })?;
        }

        let lock_path = run_dir.join("host.lock");
        if let Ok(meta) = fs::symlink_metadata(&lock_path)
            && meta.file_type().is_symlink()
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "refusing to open symlinked host.lock",
            ));
        }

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

        file.try_lock().map_err(|e| {
            DomainError::new(
                ErrorCode::Internal,
                format!("failed acquiring host single-instance lock: {e}"),
            )
        })?;

        file.set_len(0).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("truncate lock failed: {e}"),
            )
        })?;
        writeln!(file, "{}", std::process::id()).map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("write lock PID failed: {e}"),
            )
        })?;
        file.flush().map_err(|e| {
            DomainError::new(
                ErrorCode::StorageError,
                format!("flush lock PID failed: {e}"),
            )
        })?;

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
/// deterministically falls back to a verified 0700 per-UID runtime directory under `/tmp`.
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

/// Reads a single newline-delimited JSON-RPC 2.0 request frame with timeout & strict EOF handling (PF-12).
pub async fn read_jsonrpc_request<R>(
    reader: &mut BufReader<R>,
) -> DomainResult<Option<JsonRpcRequest>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    read_jsonrpc_request_timeout(reader, Duration::from_millis(DEFAULT_IPC_TIMEOUT_MS)).await
}

pub async fn read_jsonrpc_request_timeout<R>(
    reader: &mut BufReader<R>,
    timeout: Duration,
) -> DomainResult<Option<JsonRpcRequest>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let res = tokio::time::timeout(
        timeout,
        read_bounded_line(reader, &mut buf, MAX_IPC_FRAME_BYTES),
    )
    .await
    .map_err(|_| DomainError::new(ErrorCode::Timeout, "IPC request frame read timed out"))??;

    match res {
        LineRead::Eof => Ok(None),
        LineRead::PartialEof => Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "unexpected EOF in the middle of an IPC request frame",
        )),
        LineRead::Line => {
            let trimmed = trim_newline(&buf);
            if trimmed.is_empty() {
                return Err(DomainError::new(
                    ErrorCode::ValidationFailed,
                    "empty JSON-RPC frame is not allowed",
                ));
            }
            let req = parse_jsonrpc_request(trimmed)?;
            Ok(Some(req))
        }
    }
}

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

pub async fn read_jsonrpc_response<R>(reader: &mut BufReader<R>) -> DomainResult<JsonRpcResponse>
where
    R: tokio::io::AsyncRead + Unpin,
{
    read_jsonrpc_response_timeout(reader, Duration::from_millis(DEFAULT_IPC_TIMEOUT_MS)).await
}

pub async fn read_jsonrpc_response_timeout<R>(
    reader: &mut BufReader<R>,
    timeout: Duration,
) -> DomainResult<JsonRpcResponse>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    let res = tokio::time::timeout(
        timeout,
        read_bounded_line(reader, &mut buf, MAX_IPC_FRAME_BYTES),
    )
    .await
    .map_err(|_| DomainError::new(ErrorCode::Timeout, "IPC response frame read timed out"))??;

    match res {
        LineRead::Eof => Err(DomainError::new(
            ErrorCode::HostNotRunning,
            "IPC connection closed before response arrived",
        )),
        LineRead::PartialEof => Err(DomainError::new(
            ErrorCode::ValidationFailed,
            "truncated JSON-RPC response frame before newline",
        )),
        LineRead::Line => parse_jsonrpc_response(trim_newline(&buf)),
    }
}

enum LineRead {
    Eof,
    PartialEof,
    Line,
}

async fn read_bounded_line<R>(
    reader: &mut BufReader<R>,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> DomainResult<LineRead>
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
            return if total == 0 {
                Ok(LineRead::Eof)
            } else {
                Ok(LineRead::PartialEof)
            };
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
            return Ok(LineRead::Line);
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
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tokio::net::{UnixListener, UnixStream};

    /// Verifies that `dir` is a real directory owned by `expected_uid` with strict 0700 mode (PF-03).
    fn ensure_verified_private_dir(dir: &Path, expected_uid: u32) -> DomainResult<()> {
        if !dir.exists() {
            fs::create_dir_all(dir).map_err(|e| {
                DomainError::new(
                    ErrorCode::StorageError,
                    format!("create run dir failed: {e}"),
                )
            })?;
        }
        let meta = fs::symlink_metadata(dir).map_err(|e| {
            DomainError::new(
                ErrorCode::PermissionDenied,
                format!("stat run dir failed: {e}"),
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "IPC directory `{}` must be a real directory, not a symlink",
                    dir.display()
                ),
            ));
        }
        if meta.uid() != expected_uid {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "IPC directory `{}` is owned by uid {}, expected {}",
                    dir.display(),
                    meta.uid(),
                    expected_uid
                ),
            ));
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
            DomainError::new(
                ErrorCode::PermissionDenied,
                format!("failed securing IPC directory permissions: {e}"),
            )
        })?;
        Ok(())
    }

    pub struct LocalIpcListener {
        socket_path: PathBuf,
        bound_ino: u64,
        listener: UnixListener,
    }

    impl LocalIpcListener {
        /// Binds the UDS after verifying directory ownership/mode and verifying no live host listens on an old path (PF-03, PF-04).
        pub fn bind(data_root: &Path) -> DomainResult<Self> {
            let current_uid = unsafe { libc_geteuid() };
            let socket_path = ipc_socket_path(data_root);
            if let Some(parent) = socket_path.parent() {
                ensure_verified_private_dir(parent, current_uid)?;
            }
            if socket_path.exists() {
                // Only remove stale socket if connecting fails (PF-04)
                if std::os::unix::net::UnixStream::connect(&socket_path).is_ok() {
                    return Err(DomainError::new(
                        ErrorCode::Internal,
                        "another DoTools IPC listener is actively accepting connections",
                    ));
                }
                fs::remove_file(&socket_path).map_err(|e| {
                    DomainError::new(
                        ErrorCode::StorageError,
                        format!(
                            "failed removing stale socket `{}`: {e}",
                            socket_path.display()
                        ),
                    )
                })?;
            }
            let listener = UnixListener::bind(&socket_path).map_err(|e| {
                DomainError::new(
                    ErrorCode::Internal,
                    format!("failed binding UDS `{}`: {e}", socket_path.display()),
                )
            })?;
            fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
                DomainError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed setting 0600 on socket: {e}"),
                )
            })?;
            let bound_ino = fs::symlink_metadata(&socket_path)
                .map(|m| m.ino())
                .unwrap_or(0);
            Ok(Self {
                socket_path,
                bound_ino,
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
            // Only remove socket if inode still matches our bound instance (PF-04)
            if let Ok(meta) = fs::symlink_metadata(&self.socket_path)
                && meta.ino() == self.bound_ino
            {
                let _ = fs::remove_file(&self.socket_path);
            }
        }
    }

    /// Connects to the local UDS and verifies the server's peer UID matches our own (PF-03).
    pub async fn connect_local_ipc(data_root: &Path) -> DomainResult<UnixStream> {
        let current_uid = unsafe { libc_geteuid() };
        let socket_path = ipc_socket_path(data_root);
        let stream = UnixStream::connect(&socket_path).await.map_err(|e| {
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!("DoTools host is not running: {e}"),
            )
        })?;
        let cred = stream.peer_cred().map_err(|e| {
            DomainError::new(
                ErrorCode::PermissionDenied,
                format!("failed verifying host peer UID: {e}"),
            )
        })?;
        if cred.uid() != current_uid {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "refusing to talk to IPC server owned by uid {} (expected {})",
                    cred.uid(),
                    current_uid
                ),
            ));
        }
        Ok(stream)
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
        GenericNamespaced, ListenerOptions, ToNsName,
        tokio::{Listener, Stream, prelude::*},
    };

    fn windows_pipe_name(data_root: &Path) -> String {
        let hash = dotools_protocol::sha256_hex(data_root.to_string_lossy().as_bytes());
        format!("dotools-host-{}", &hash[..16])
    }

    pub struct LocalIpcListener {
        socket_path: PathBuf,
        listener: Listener,
    }

    impl LocalIpcListener {
        pub fn bind(data_root: &Path) -> DomainResult<Self> {
            let pipe_name = windows_pipe_name(data_root);
            let ns_name = pipe_name
                .as_str()
                .to_ns_name::<GenericNamespaced>()
                .map_err(|e| {
                    DomainError::new(ErrorCode::Internal, format!("invalid pipe name: {e}"))
                })?;
            let listener = ListenerOptions::new()
                .name(ns_name)
                .create_tokio()
                .map_err(|e| {
                    DomainError::new(
                        ErrorCode::Internal,
                        format!("failed creating Windows Named Pipe listener: {e}"),
                    )
                })?;
            Ok(Self {
                socket_path: PathBuf::from(format!(r"\\.\pipe\{pipe_name}")),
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
            Ok((
                stream,
                VerifiedPeerIdentity {
                    os_uid_or_sid: "win-local-session".into(),
                    peer_pid: None,
                },
            ))
        }
    }

    pub async fn connect_local_ipc(data_root: &Path) -> DomainResult<Stream> {
        let pipe_name = windows_pipe_name(data_root);
        let ns_name = pipe_name
            .as_str()
            .to_ns_name::<GenericNamespaced>()
            .map_err(|e| {
                DomainError::new(ErrorCode::Internal, format!("invalid pipe name: {e}"))
            })?;
        Stream::connect(ns_name).await.map_err(|e| {
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!("DoTools host is not running: {e}"),
            )
        })
    }
}
