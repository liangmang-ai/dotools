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

#[cfg(unix)]
impl Drop for SingleInstanceLock {
    fn drop(&mut self) {
        // Clear the startup hint while still holding the exclusive lock.
        // Never unlink the file: concurrent opens must observe the same inode.
        let _ = self._file.set_len(0);
        // A concurrent process spawn can retain our open file description
        // between fork and exec. Do not wait for the last descriptor to close.
        let _ = self._file.unlock();
    }
}

#[cfg(unix)]
#[test]
fn releasing_host_lock_does_not_wait_for_inherited_descriptors() {
    let root = std::env::temp_dir().join(format!("lock-inherit-{}", uuid::Uuid::new_v4()));
    let guard = SingleInstanceLock::try_acquire(&root).unwrap();
    let inherited = guard._file.try_clone().unwrap();
    assert!(SingleInstanceLock::try_acquire(&root).is_err());
    drop(guard);
    let replacement = SingleInstanceLock::try_acquire(&root).unwrap();
    drop(inherited);
    assert!(SingleInstanceLock::try_acquire(&root).is_err());
    drop(replacement);
    std::fs::remove_dir_all(root).unwrap();
}

impl SingleInstanceLock {
    pub fn try_acquire(data_root: &Path) -> DomainResult<Self> {
        Self::try_acquire_or_running(data_root)?
            .ok_or_else(|| DomainError::new(ErrorCode::Internal, "DoTools host is already running"))
    }

    /// Only lock contention returns None. I/O failures must be reported as such.
    pub fn try_acquire_or_running(data_root: &Path) -> DomainResult<Option<Self>> {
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

        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => {
                return Err(DomainError::new(
                    ErrorCode::StorageError,
                    format!("failed acquiring host single-instance lock: {error}"),
                ));
            }
        }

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

        Ok(Some(Self {
            lock_path,
            _file: file,
        }))
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

#[test]
fn relative_and_absolute_profile_names_identify_one_endpoint() {
    for relative in [
        PathBuf::from("./profile"),
        PathBuf::from("relative-profile".repeat(9)),
    ] {
        let absolute = crate::normalize_path_absolute(&relative);
        assert_eq!(ipc_socket_path(&relative), ipc_socket_path(&absolute));
    }
}

/// Prefer the profile's own socket. Long Unix paths need a short, user-owned
/// runtime directory shared by the GUI host and the MCP proxy.
pub fn ipc_socket_path(data_root: &Path) -> PathBuf {
    // Direct transport users may bypass CLI normalization. Choose the short
    // socket fallback and its hash from the same absolute path on both sides.
    let data_root = crate::normalize_path_absolute(data_root);
    let preferred = data_root.join("run").join("host.sock");
    #[cfg(unix)]
    if preferred.as_os_str().len() > 96 {
        let candidates = [
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            Some(std::env::temp_dir()),
            dirs::home_dir(),
        ];
        // A GUI host and the MCP client can inherit different XDG_RUNTIME_DIR
        // and TMPDIR values. Only consult the host's link inside a trusted run
        // directory, and validate its destination again before using it.
        let published = preferred
            .parent()
            .filter(|dir| usable_ipc_base(dir))
            .and_then(|_| fs::read_link(&preferred).ok())
            .filter(|path| {
                use std::os::unix::fs::FileTypeExt;
                path.is_absolute()
                    && fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
            });
        if let Some(path) = short_socket_path(
            &data_root,
            published.as_deref(),
            candidates.into_iter().flatten(),
            usable_ipc_base,
        ) {
            return path;
        }
        // Fail closed on systems without a suitable directory. Never create or
        // trust a predictable per-UID directory under a shared writable parent.
    }
    preferred
}

#[cfg(unix)]
fn usable_ipc_base(base: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes no arguments and always returns the process effective UID.
    let uid = unsafe { transport::libc_geteuid() };
    base.is_absolute()
        && fs::symlink_metadata(base)
            .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid && meta.mode() & 0o022 == 0)
}

#[cfg(any(unix, test))]
fn short_socket_path(
    data_root: &Path,
    published: Option<&Path>,
    bases: impl Iterator<Item = PathBuf>,
    usable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let hash = dotools_protocol::sha256_hex(data_root.as_os_str().as_encoded_bytes());
    let name = format!("{}.sock", &hash[..16]);
    if let Some(path) = published
        && path.as_os_str().len() <= 96
        && let Some(dir) = path.parent()
        && let Some(base) = dir.parent()
        && path == base.join(".dotools-ipc").join(&name)
        && usable(base)
        && usable(dir)
    {
        return Some(path.to_owned());
    }
    bases
        .filter(|base| usable(base))
        .map(|base| base.join(".dotools-ipc").join(&name))
        .find(|path| path.as_os_str().len() <= 96)
}

#[test]
fn long_profile_finds_host_even_when_client_runtime_dir_differs() {
    let profile = PathBuf::from("long-profile".repeat(10));
    let host_base = PathBuf::from("gui-runtime");
    let client_base = PathBuf::from("cli-runtime");
    let host =
        short_socket_path(&profile, None, [host_base.clone()].into_iter(), |_| true).unwrap();
    let client = |hint: &Path, allow_host: bool| {
        short_socket_path(
            &profile,
            Some(hint),
            [client_base.clone()].into_iter(),
            |base| allow_host || !base.starts_with(&host_base),
        )
        .unwrap()
    };
    assert_eq!(client(&host, true), host);
    assert!(client(&host, false).starts_with(&client_base));
    assert!(client(&host.with_file_name("other.sock"), true).starts_with(&client_base));
}

#[cfg(unix)]
#[test]
fn long_socket_path_skips_shared_writable_and_symlinked_bases() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = std::env::temp_dir().join(format!(
        "dt-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    ));
    // Keep the fixture short even on macOS with its long private TMPDIR.
    let root = if root.as_os_str().len() + 38 > 96 {
        PathBuf::from("/tmp").join(format!("dt-test-{}", uuid::Uuid::new_v4()))
    } else {
        root
    };
    fs::create_dir(&root).unwrap();
    // Make the trusted fixture independent of the contributor's umask.
    // Never change the process-wide mask while other tests run.
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // A directory created with the common umask 002 is group writable.
    let group = root.join("group");
    fs::create_dir(&group).unwrap();
    fs::set_permissions(&group, fs::Permissions::from_mode(0o775)).unwrap();
    assert!(!usable_ipc_base(&group));
    let shared = root.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    let link = root.join("link");
    symlink(&root, &link).unwrap();
    let path = short_socket_path(
        &root.join("x".repeat(100)),
        None,
        [shared, group, link, root.clone()].into_iter(),
        usable_ipc_base,
    )
    .unwrap();
    assert!(path.starts_with(root.join(".dotools-ipc")));
    assert!(path.as_os_str().len() <= 96);
    fs::remove_dir_all(root).unwrap();
}

/// Authenticated peer metadata derived from OS credentials (never self-reported by client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeerIdentity {
    pub os_uid_or_sid: String,
    pub peer_pid: Option<u32>,
}

/// Reads a single newline-delimited JSON-RPC 2.0 request frame with timeout & strict EOF handling.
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
    let search = tracing::enabled!(target: "dotools_mcp_search", tracing::Level::DEBUG)
        && matches!(resp, JsonRpcResponse::Ok { result, .. }
            if matches!(result.as_ref(), dotools_protocol::IpcResult::Payload(payload)
                if matches!(payload.as_ref(), dotools_protocol::IpcPayload::SearchResults { .. })));
    let timing = search.then(std::time::Instant::now);
    let bytes = serde_json::to_vec(resp).map_err(|e| {
        DomainError::new(
            ErrorCode::Internal,
            format!("failed to encode JSON-RPC response: {e}"),
        )
    })?;
    if let Some(start) = timing {
        tracing::debug!(target: "dotools_mcp_search", encode_ns = start.elapsed().as_nanos() as u64);
    }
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

fn accept_error(error: std::io::Error) -> DomainError {
    use std::io::ErrorKind;
    // Keep a healthy endpoint through process or system resource exhaustion.
    // Invalid handles and non-listening sockets require a fresh bind.
    #[cfg(unix)]
    let invalid_handle = error.raw_os_error() == Some(9); // EBADF on macOS
    #[cfg(windows)]
    let invalid_handle =
        error.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE as i32);
    let code = if invalid_handle
        || matches!(
            error.kind(),
            ErrorKind::InvalidInput | ErrorKind::NotConnected | ErrorKind::Unsupported
        ) {
        ErrorCode::HostNotRunning
    } else {
        ErrorCode::Internal
    };
    DomainError::new(code, format!("IPC accept failed: {error}"))
}

#[test]
fn only_a_broken_listener_requires_rebinding() {
    use std::io::ErrorKind;
    assert_eq!(
        accept_error(ErrorKind::ConnectionAborted.into()).code,
        ErrorCode::Internal
    );
    assert_eq!(
        accept_error(ErrorKind::NotConnected.into()).code,
        ErrorCode::HostNotRunning
    );
    #[cfg(unix)]
    assert_eq!(
        accept_error(std::io::Error::from_raw_os_error(24)).code,
        ErrorCode::Internal
    ); // EMFILE
}

#[cfg(unix)]
pub mod transport {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tokio::net::{UnixListener, UnixStream};

    pub type LocalIpcStream = UnixStream;

    /// Verifies that `dir` is a real directory owned by `expected_uid` with strict 0700 mode.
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
        profile_link: Option<PathBuf>,
        bound_ino: u64,
        listener: UnixListener,
    }

    impl LocalIpcListener {
        /// Binds the UDS after verifying directory ownership/mode and verifying no live host listens on an old path.
        pub fn bind(data_root: &Path) -> DomainResult<Self> {
            // SAFETY: geteuid takes no arguments and always returns the process effective UID.
            let current_uid = unsafe { libc_geteuid() };
            let socket_path = ipc_socket_path(data_root);
            if let Some(parent) = socket_path.parent() {
                ensure_verified_private_dir(parent, current_uid)?;
            }
            if socket_path.exists() {
                // Only remove stale socket if connecting fails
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
            let mut bound = Self {
                socket_path,
                profile_link: None,
                bound_ino,
                listener,
            };
            let run = crate::normalize_path_absolute(data_root).join("run");
            let link = run.join("host.sock");
            if link != bound.socket_path {
                ensure_verified_private_dir(&run, current_uid)?;
                // The single-instance lock serializes publishers. Replace only
                // a stale link from a prior host, never a regular file.
                if fs::read_link(&link).is_ok() {
                    fs::remove_file(&link).map_err(|e| {
                        DomainError::new(
                            ErrorCode::StorageError,
                            format!("remove stale IPC link: {e}"),
                        )
                    })?;
                }
                std::os::unix::fs::symlink(&bound.socket_path, &link).map_err(|e| {
                    DomainError::new(ErrorCode::StorageError, format!("publish IPC socket: {e}"))
                })?;
                bound.profile_link = Some(link);
            }
            Ok(bound)
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        pub async fn accept(&self) -> DomainResult<(UnixStream, VerifiedPeerIdentity)> {
            let (stream, _) = self.listener.accept().await.map_err(accept_error)?;
            let peer = verify_unix_peer(&stream)?;
            Ok((stream, peer))
        }
    }

    pub(crate) fn verify_unix_peer(stream: &UnixStream) -> DomainResult<VerifiedPeerIdentity> {
        let cred = stream.peer_cred().map_err(|e| {
            DomainError::new(
                ErrorCode::PermissionDenied,
                format!("failed verifying peer credentials: {e}"),
            )
        })?;
        // SAFETY: geteuid takes no arguments and always returns the process effective UID.
        let current_uid = unsafe { libc_geteuid() };
        if cred.uid() != current_uid {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "rejected IPC peer with uid {} (expected {current_uid})",
                    cred.uid()
                ),
            ));
        }
        Ok(VerifiedPeerIdentity {
            os_uid_or_sid: format!("uid:{}", cred.uid()),
            peer_pid: cred.pid().map(|p| p as u32),
        })
    }

    impl Drop for LocalIpcListener {
        fn drop(&mut self) {
            // Only remove socket if inode still matches our bound instance
            if let Ok(meta) = fs::symlink_metadata(&self.socket_path)
                && meta.ino() == self.bound_ino
            {
                if let Some(link) = &self.profile_link
                    && fs::read_link(link).is_ok_and(|target| target == self.socket_path)
                {
                    let _ = fs::remove_file(link);
                }
                let _ = fs::remove_file(&self.socket_path);
            }
        }
    }

    /// Connects to the local UDS and verifies the server's peer UID matches our own.
    pub async fn connect_local_ipc(data_root: &Path) -> DomainResult<UnixStream> {
        let socket_path = ipc_socket_path(data_root);
        let stream = UnixStream::connect(&socket_path).await.map_err(|e| {
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!("DoTools host is not running: {e}"),
            )
        })?;
        verify_unix_peer(&stream)?;
        Ok(stream)
    }

    unsafe extern "C" {
        #[link_name = "geteuid"]
        pub(super) fn libc_geteuid() -> u32;
    }
}

#[cfg(target_os = "windows")]
pub mod transport {
    use super::*;
    use crate::windows::process_user_sid;
    use interprocess::local_socket::{
        GenericNamespaced, ListenerOptions, ToNsName,
        tokio::{Listener, Stream, prelude::*},
    };
    use interprocess::os::windows::{
        local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
    };
    use widestring::U16CString;

    pub type LocalIpcStream = Stream;

    fn auth_error(error: impl std::fmt::Display) -> DomainError {
        DomainError::new(
            ErrorCode::PermissionDenied,
            format!("named pipe authentication failed: {error}"),
        )
    }

    fn verify_peer(stream: &Stream, expected_sid: &str) -> DomainResult<VerifiedPeerIdentity> {
        // Interprocess uses GetNamedPipeClientProcessId on accepted pipes and
        // GetNamedPipeServerProcessId on connected pipes. Never trust hello.pid.
        let pid = stream
            .peer_creds()
            .map_err(auth_error)?
            .pid()
            .filter(|pid| *pid != 0)
            .ok_or_else(|| auth_error("missing peer PID"))?;
        let sid = process_user_sid(pid).map_err(auth_error)?;
        if sid != expected_sid {
            return Err(auth_error("peer belongs to a different user"));
        }
        Ok(VerifiedPeerIdentity {
            os_uid_or_sid: sid,
            peer_pid: Some(pid),
        })
    }

    #[test]
    fn pipe_name_agrees_for_external_and_verbatim_paths() {
        let dir = std::env::current_dir().unwrap();
        let verbatim = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(windows_pipe_name(&dir), windows_pipe_name(&verbatim));
    }

    fn windows_pipe_name(data_root: &Path) -> String {
        let data_root = crate::normalize_path_absolute(data_root);
        let hash = dotools_protocol::sha256_hex(data_root.to_string_lossy().as_bytes());
        format!("dotools-host-{}", &hash[..16])
    }

    pub struct LocalIpcListener {
        socket_path: PathBuf,
        listener: Listener,
        owner_sid: String,
    }

    impl LocalIpcListener {
        pub fn bind(data_root: &Path) -> DomainResult<Self> {
            let owner_sid = process_user_sid(std::process::id()).map_err(auth_error)?;
            // Protected DACL with one ACE for the token user, even if the default
            // owner is a group. Interprocess calls ConvertStringSecurityDescriptorToSecurityDescriptorW,
            // owns the resulting ACL and applies it to every new pipe instance.
            let sddl =
                U16CString::from_str(format!("D:P(A;;GA;;;{owner_sid})")).map_err(auth_error)?;
            let descriptor = SecurityDescriptor::deserialize(&sddl).map_err(auth_error)?;
            let pipe_name = windows_pipe_name(data_root);
            let ns_name = pipe_name
                .as_str()
                .to_ns_name::<GenericNamespaced>()
                .map_err(|e| {
                    DomainError::new(ErrorCode::Internal, format!("invalid pipe name: {e}"))
                })?;
            let listener = ListenerOptions::new()
                .name(ns_name)
                .security_descriptor(descriptor)
                .create_tokio()
                .map_err(|e| {
                    DomainError::new(
                        if e.kind() == std::io::ErrorKind::PermissionDenied {
                            ErrorCode::PermissionDenied
                        } else {
                            ErrorCode::Internal
                        },
                        format!("failed creating Windows Named Pipe listener: {e}"),
                    )
                })?;
            Ok(Self {
                socket_path: PathBuf::from(format!(r"\\.\pipe\{pipe_name}")),
                listener,
                owner_sid,
            })
        }

        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        pub async fn accept(&self) -> DomainResult<(Stream, VerifiedPeerIdentity)> {
            let stream = self.listener.accept().await.map_err(accept_error)?;
            let peer = verify_peer(&stream, &self.owner_sid)?;
            Ok((stream, peer))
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
        let stream = Stream::connect(ns_name).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return auth_error(e);
            }
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!("DoTools host is not running: {e}"),
            )
        })?;
        let owner_sid = process_user_sid(std::process::id()).map_err(auth_error)?;
        verify_peer(&stream, &owner_sid)?;
        Ok(stream)
    }

    #[cfg(test)]
    #[tokio::test]
    async fn restarting_host_waits_for_pipe_release_but_never_shares_a_live_pipe() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let old = LocalIpcListener::bind(&root).unwrap();
        let restart = LocalIpcListener::bind_for_startup(&root);
        tokio::pin!(restart);
        // Hold a real first instance past the first bind, then release it.
        let first =
            std::future::poll_fn(|cx| std::task::Poll::Ready(restart.as_mut().poll(cx))).await;
        assert!(first.is_pending());
        drop(old);
        let replacement = tokio::time::timeout(Duration::from_secs(2), restart)
            .await
            .unwrap()
            .unwrap();
        let blocked = tokio::time::timeout(
            Duration::from_secs(2),
            LocalIpcListener::bind_for_startup(&root),
        )
        .await
        .unwrap();
        assert!(matches!(blocked, Err(e) if e.code == ErrorCode::PermissionDenied));
        drop(replacement);
    }

    #[cfg(test)]
    #[tokio::test]
    async fn named_pipe_verifies_child_pid_and_rejects_wrong_sid() {
        use tokio::io::AsyncReadExt;

        const CHILD_ROOT: &str = "DOTOOLS_TEST_NAMED_PIPE_CHILD";
        let deadline = Duration::from_secs(10);
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let mut client = connect_local_ipc(Path::new(&root)).await.unwrap();
            // Stay alive until the server has opened our process token.
            let ack = tokio::time::timeout(deadline, client.read_u8())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(ack, 1);
            return;
        }
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let listener = LocalIpcListener::bind(&root).unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ipc::transport::named_pipe_verifies_child_pid_and_rejects_wrong_sid",
            ])
            .env(CHILD_ROOT, &root)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (mut stream, peer) = tokio::time::timeout(deadline, listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer.peer_pid, child.id());
        assert_eq!(peer.os_uid_or_sid, listener.owner_sid);
        assert_eq!(
            verify_peer(&stream, "S-1-0-0").unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        stream.write_u8(1).await.unwrap();
        assert!(
            tokio::time::timeout(deadline, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

impl transport::LocalIpcListener {
    /// Bind after acquiring the profile lock, including during a fast restart.
    pub async fn bind_for_startup(data_root: &Path) -> DomainResult<Self> {
        // Windows may report access denied while overlapped I/O on a prior
        // instance drains. Keep first-instance exclusivity and the same DACL
        // on every attempt. Persistent conflicts must still fail startup.
        #[cfg(target_os = "windows")]
        for ms in [10, 20, 40, 80, 160] {
            match Self::bind(data_root) {
                Err(e) if e.code == ErrorCode::PermissionDenied => {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                result => return result,
            }
        }
        Self::bind(data_root)
    }
}
