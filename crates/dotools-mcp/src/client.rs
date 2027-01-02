use dotools_platform::{
    ipc::read_jsonrpc_response_timeout, transport::connect_local_ipc, write_jsonrpc_request,
};
use dotools_protocol::{
    DEFAULT_IPC_TIMEOUT_MS, DomainError, DomainResult, ErrorCode, HelloReply, HelloRequest,
    IPC_PROTOCOL_VERSION, IpcCommand, IpcParams, IpcPayload, IpcResult, IpcVersions,
    JsonRpcRequest, JsonRpcResponse, RequestMeta, SUPPORTED_IPC_VERSIONS, SessionCredential,
};
use std::{
    ffi::OsString, fs::File, io::ErrorKind, path::PathBuf, process::Stdio, sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    process::Command,
    sync::Mutex,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

use dotools_platform::mcp_setup::identity::ConfiguredIdentity;

const DEFAULT_TIMEOUT: Duration = Duration::from_millis(DEFAULT_IPC_TIMEOUT_MS);

/// Only the embedding application selects the executable and arguments.
/// The launched host must take the platform single-instance lock before opening storage.
#[derive(Debug, Clone, Default)]
pub enum AutoWakeConfig {
    #[default]
    Disabled,
    Enabled {
        binary: PathBuf,
        args: Vec<OsString>,
        timeout: Duration,
        poll_interval: Duration,
    },
}

impl AutoWakeConfig {
    pub fn enabled(binary: impl Into<PathBuf>) -> Self {
        Self::Enabled {
            binary: binary.into(),
            args: Vec::new(),
            timeout: DEFAULT_TIMEOUT,
            poll_interval: Duration::from_millis(100),
        }
    }
}

/// A cloneable, lazy connection factory. Each call owns a fresh session so a
/// pending workflow never blocks a concurrent cancel and aborted reads cannot
/// leave a stale response for the next caller. No command is ever replayed.
#[derive(Debug, Clone)]
pub struct HostClient {
    data_root: PathBuf,
    client_name: String,
    pub(crate) stdio_proxy: bool,
    credential: SessionCredential,
    configured_identity: Option<ConfiguredIdentity>,
    wake: AutoWakeConfig,
    starting: Arc<Mutex<()>>,
    #[cfg(all(test, unix))]
    pub(crate) sockets: crate::tests::SocketPairs,
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

pub struct HostSession {
    stream: BufReader<Box<dyn Stream>>,
    hello: HelloReply,
}

fn mismatch() -> DomainError {
    DomainError::new(
        ErrorCode::ProtocolMismatch,
        "unexpected IPC response or request ID",
    )
}

fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::HostNotRunning,
        "DoTools host is not running or did not become ready",
    )
}

fn timed_out() -> DomainError {
    DomainError::new(ErrorCode::Timeout, "host IPC deadline exceeded")
}

impl HostClient {
    /// Select the vault entry explicitly provisioned in this installation's
    /// configuration. A raw `--client-name` never opts into credential reuse.
    pub fn use_identity_slot(&mut self, slot: &str) -> DomainResult<()> {
        let slot = Uuid::parse_str(slot)
            .ok()
            .filter(|id| id.get_version_num() == 4)
            .ok_or_else(|| {
                DomainError::new(ErrorCode::ValidationFailed, "Invalid MCP identity slot")
            })?;
        // Do not touch the OS vault before MCP initialize and tools/list.
        self.configured_identity = Some(ConfiguredIdentity::new(slot));
        Ok(())
    }

    pub fn new(
        data_root: impl Into<PathBuf>,
        client_name: impl Into<String>,
        wake: AutoWakeConfig,
    ) -> Self {
        // All clones and concurrent connections of this proxy use the same
        // capability. Independent launches never load credentials by label.
        let mut bytes = [0; 32];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self {
            credential: SessionCredential(bytes),
            configured_identity: None,
            data_root: data_root.into(),
            client_name: client_name.into(),
            stdio_proxy: false,
            wake,
            starting: Arc::new(Mutex::new(())),
            #[cfg(all(test, unix))]
            sockets: Default::default(),
        }
    }

    async fn open(&self) -> DomainResult<Box<dyn Stream>> {
        #[cfg(all(test, unix))]
        if let Some(stream) = self.sockets.connect() {
            return Ok(Box::new(stream));
        }
        connect_local_ipc(&self.data_root)
            .await
            .map(|s| Box::new(s) as Box<dyn Stream>)
            .map_err(|e| {
                if e.code == ErrorCode::HostNotRunning {
                    unavailable()
                } else {
                    e
                }
            })
    }

    // This is a hint only: the host's exclusive lock remains authoritative.
    // Never acquire a shared lock here, even briefly, as it can cause a
    // concurrent host's nonblocking exclusive lock to fail.
    fn host_starting(&self) -> DomainResult<bool> {
        use std::io::Read;

        let lock_path = self.data_root.join("run/host.lock");
        if let Ok(meta) = lock_path.symlink_metadata()
            && !meta.is_file()
        {
            return Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "invalid host lock",
            ));
        }
        let mut pid = [0u8; 16];
        match File::open(lock_path).and_then(|mut file| file.read(&mut pid)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            // LockFileEx denies reads of an exclusively locked region.
            #[cfg(windows)]
            Err(e)
                if e.raw_os_error()
                    == Some(windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION as i32) =>
            {
                Ok(true)
            }
            #[cfg(windows)]
            Ok(_) => Ok(false),
            #[cfg(unix)]
            Ok(len) => {
                // Unix flock is advisory. The PID is written only after
                // acquisition, cleared on release and may be stale after a crash.
                let Some(pid) = std::str::from_utf8(&pid[..len])
                    .ok()
                    .and_then(|raw| raw.trim().parse::<libc::pid_t>().ok())
                    .filter(|pid| *pid > 0)
                else {
                    return Ok(false);
                };
                // SAFETY: signal 0 checks for a live positive PID without delivering a signal.
                Ok(unsafe { libc::kill(pid, 0) } == 0)
            }
            Err(_) => Err(DomainError::new(
                ErrorCode::PermissionDenied,
                "cannot inspect host lock",
            )),
        }
    }

    async fn wait_for_host(&self, interval: Duration) -> DomainResult<Box<dyn Stream>> {
        loop {
            sleep(interval.max(Duration::from_millis(1))).await;
            match self.open().await {
                Err(e) if e.code == ErrorCode::HostNotRunning => continue,
                result => return result,
            }
        }
    }

    async fn open_or_wake(&self) -> DomainResult<Box<dyn Stream>> {
        match self.open().await {
            Err(e) if e.code == ErrorCode::HostNotRunning => (),
            result => return result,
        }
        let AutoWakeConfig::Enabled {
            binary,
            args,
            poll_interval,
            timeout: _budget,
        } = &self.wake
        else {
            return Err(unavailable());
        };
        let _guard = self.starting.lock().await;
        match self.open().await {
            Err(e) if e.code == ErrorCode::HostNotRunning => (),
            result => return result,
        }
        if self.host_starting()? {
            #[cfg(windows)]
            return self.wait_for_host(*poll_interval).await;
            // A live Unix PID can belong to an unrelated process after a
            // crash. Give a starting host a head start, then let the real
            // exclusive lock arbitrate the launch within the original budget.
            #[cfg(unix)]
            if let Ok(result) = timeout(
                (*_budget / 3).min(Duration::from_secs(1)),
                self.wait_for_host(*poll_interval),
            )
            .await
            {
                return result;
            }
        }
        if !binary.is_absolute() {
            return Err(DomainError::new(
                ErrorCode::ValidationFailed,
                "host binary path must be absolute",
            ));
        }
        let mut command = Command::new(binary);
        command
            .args(args)
            .env("DOTOOLS_DATA_DIR", &self.data_root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        // SAFETY: after fork, setsid and errno access are async-signal-safe.
        // No allocation, logging or other runtime activity before exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
            };
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        let mut child = command.spawn().map_err(|e| {
            DomainError::new(
                ErrorCode::HostNotRunning,
                format!("failed to start DoTools host: {e}"),
            )
        })?;
        // Keep reaping the child if this request completes or is cancelled.
        let exit = tokio::spawn(async move { child.wait().await });
        let ready = self.wait_for_host(*poll_interval);
        tokio::pin!(ready);
        tokio::select! {
            result = &mut ready => result,
            status = exit => {
                let status = status.map_err(|_| unavailable())?.map_err(|_| unavailable())?;
                // A second launcher may lose the exclusive lock to a real host.
                // Successful wrapper processes can also exit before it binds.
                if !status.success() && !self.host_starting()? {
                    return Err(DomainError::new(
                        ErrorCode::HostNotRunning,
                        format!("DoTools host exited before becoming ready ({status})"),
                    ));
                }
                ready.await
            }
        }
    }

    pub(crate) fn persistent_identity(&self) -> bool {
        self.configured_identity.is_some()
    }

    pub async fn connect(&self) -> DomainResult<HostSession> {
        // A configured proxy never falls back to an ephemeral capability.
        // Resolve before opening IPC or starting a host.
        let credential = match &self.configured_identity {
            Some(identity) => identity.resolve(&self.credential).await?,
            None => self.credential.clone(),
        };
        let budget = match self.wake {
            AutoWakeConfig::Disabled => DEFAULT_TIMEOUT,
            AutoWakeConfig::Enabled { timeout, .. } => timeout,
        };
        let started = Instant::now();
        let stream = timeout(budget, self.open_or_wake())
            .await
            .map_err(|_| unavailable())??;
        let mut stream = BufReader::new(stream);
        let req = JsonRpcRequest::hello(
            Uuid::new_v4().to_string(),
            HelloRequest {
                protocol_version: IPC_PROTOCOL_VERSION,
                supported_versions: Some(SUPPORTED_IPC_VERSIONS),
                client_name: self.client_name.clone(),
                credential: Some(credential),
                client_version: if self.stdio_proxy {
                    concat!(env!("CARGO_PKG_VERSION"), "+mcp-stdio")
                } else {
                    env!("CARGO_PKG_VERSION")
                }
                .into(),
                pid: std::process::id(),
            },
        );
        let remaining = budget
            .saturating_sub(started.elapsed())
            .min(DEFAULT_TIMEOUT);
        let result = exchange(&mut stream, &req, remaining).await.map_err(|error| {
            // Older hosts reject the handshake without advertising their range.
            if error.code == ErrorCode::ProtocolMismatch && error.message == "unsupported IPC version" {
                DomainError::new(ErrorCode::ProtocolMismatch, format!(
                    "客户端支持 IPC {}..={}，旧宿主未报告支持的版本。请更新并重启 DoTools，然后重启 AI 客户端。",
                    SUPPORTED_IPC_VERSIONS.min, SUPPORTED_IPC_VERSIONS.max))
            } else {
                error
            }
        })?;
        let IpcResult::Hello(hello) = result else {
            return Err(mismatch());
        };
        let host = hello
            .supported_versions
            .unwrap_or(IpcVersions::exact(hello.protocol_version));
        if SUPPORTED_IPC_VERSIONS.highest_common(host) != Some(hello.protocol_version) {
            return Err(SUPPORTED_IPC_VERSIONS.mismatch(host));
        }
        if hello.host_version.trim().is_empty() || hello.assigned_client_id.trim().is_empty() {
            return Err(mismatch());
        }
        Ok(HostSession { stream, hello })
    }

    /// Send caller-supplied tracing and idempotency metadata unchanged.
    pub async fn send(&self, meta: RequestMeta, command: IpcCommand) -> DomainResult<IpcPayload> {
        self.connect().await?.send(meta, command).await
    }

    pub async fn command(&self, command: IpcCommand) -> DomainResult<IpcPayload> {
        self.send(
            RequestMeta {
                request_id: Uuid::new_v4().to_string(),
                idempotency_key: None,
                timeout_ms: None,
            },
            command,
        )
        .await
    }

    /// Adapter for `dotools_cli::run_plugin_command(command, host.sender())`.
    pub fn sender(&self) -> impl AsyncFn(IpcCommand) -> DomainResult<IpcPayload> + '_ {
        async move |cmd| self.command(cmd).await
    }
}

impl HostSession {
    pub fn hello(&self) -> &HelloReply {
        &self.hello
    }

    pub fn assigned_client_id(&self) -> &str {
        &self.hello.assigned_client_id
    }

    pub async fn send(
        mut self,
        meta: RequestMeta,
        command: IpcCommand,
    ) -> DomainResult<IpcPayload> {
        // Leave the host time to deliver a structured timeout or operation ID.
        let budget = meta.command_budget(&command)? + Duration::from_secs(1);
        let req = JsonRpcRequest::command(meta, command);
        match exchange(&mut self.stream, &req, budget).await? {
            IpcResult::Payload(payload) if matches!(&req.params, IpcParams::Command {command, meta} if accepts(command, &payload, meta, self.assigned_client_id())) => {
                Ok(*payload)
            }
            _ => Err(mismatch()),
        }
    }
}

// A valid response for a different command must never become a resource or
// tool result merely because its JSON-RPC id matches.
fn accepts(command: &IpcCommand, payload: &IpcPayload, meta: &RequestMeta, client: &str) -> bool {
    use IpcCommand as C;
    use IpcPayload as P;
    let replay = matches!(payload, P::Operation { operation }
        if meta.idempotency_key.is_some()
            && operation.client_id == client
            && operation.kind == command.method_name()
            && operation.status.is_terminal());
    match command {
        C::Ping => matches!(payload, P::Pong { .. }),
        C::GetPluginSchema => matches!(payload, P::Schema { .. }),
        C::ListPlugins { .. } => matches!(payload, P::Plugins { .. }),
        C::GetPlugin { .. } => matches!(payload, P::PluginDetail { .. }),
        C::CreatePlugin { as_draft: true, .. } => matches!(payload, P::DraftCreated { .. }),
        C::UpdatePlugin {
            draft_id: Some(_), ..
        } => replay || matches!(payload, P::DraftCreated { .. }),
        C::CreatePlugin { .. }
        | C::UpdatePlugin { .. }
        | C::CommitDraft { .. }
        | C::TogglePlugin { .. }
        | C::DeletePlugin { .. }
        | C::RestorePlugin { .. } => replay || matches!(payload, P::PluginMutated { .. }),
        C::TestPlugin { .. } => matches!(payload, P::TestResult { result } if result.dry_run),
        C::RunPlugin { .. } => matches!(payload, P::RunResult { .. }),
        C::GetPluginLogs { .. } => matches!(payload, P::Logs { .. }),
        C::GetOperation { .. } | C::CancelOperation { .. } => {
            matches!(payload, P::Operation { .. })
        }
        C::ListPendingOperations => matches!(payload, P::Operations { .. }),
        C::ListReminders { .. } => matches!(payload, P::Reminders { .. }),
        C::CreateReminder { .. } | C::UpdateReminder { .. } => {
            matches!(payload, P::ReminderMutated { .. })
        }
        C::DeleteReminder { .. } => matches!(payload, P::ReminderDeleted { .. }),
        C::SendNotification { .. } => matches!(payload, P::NotificationSent { .. }),
        C::SearchItems { .. } => matches!(payload, P::SearchResults { .. }),
        C::ListRecentHistory { .. } => matches!(payload, P::History { .. }),
        C::ClipboardRead { .. } => matches!(payload, P::ClipboardEntries { .. }),
        C::ClipboardWrite { .. } => matches!(payload, P::ClipboardWritten),
        C::GetDiagnostics => matches!(payload, P::Diagnostics { .. }),
        C::GetActivity { .. } => matches!(payload, P::Activity { .. }),
    }
}

#[test]
fn terminal_replays_require_matching_lifecycle_request_and_identity() {
    let command = IpcCommand::TogglePlugin {
        plugin_id: "test".into(),
        enabled: true,
        expected_revision: 1,
    };
    let payload: IpcPayload = IpcPayload::Operation {
        operation: serde_json::from_value(serde_json::json!({
            "operation_id": "op", "client_id": "a", "kind": "toggle_plugin",
            "status": "rejected", "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:01Z"
        })).unwrap()
    };
    let mut meta = RequestMeta {
        request_id: "test".into(),
        idempotency_key: Some("key".into()),
        timeout_ms: None,
    };
    assert!(accepts(&command, &payload, &meta, "a"));
    assert!(!accepts(&command, &payload, &meta, "b"));
    assert!(!accepts(&IpcCommand::Ping, &payload, &meta, "a"));
    meta.idempotency_key = None;
    assert!(!accepts(&command, &payload, &meta, "a"));
}

// A single deadline includes both writes (even when a peer stops reading)
// and the complete bounded response. The platform parser checks JSON-RPC 2.0,
// frame size, newline termination and result/error exclusivity.
async fn exchange(
    stream: &mut BufReader<Box<dyn Stream>>,
    req: &JsonRpcRequest,
    budget: Duration,
) -> DomainResult<IpcResult> {
    let response = timeout(budget, async {
        write_jsonrpc_request(stream.get_mut(), req).await?;
        read_jsonrpc_response_timeout(stream, budget).await
    })
    .await
    .unwrap_or_else(|_| Err(timed_out()))
    .map_err(|err| {
        // Only a transport failure is ambiguous. Preserve an explicit host
        // response (including a definitive timeout before dispatch) intact.
        if matches!(err.code, ErrorCode::Timeout | ErrorCode::HostNotRunning)
            && matches!(&req.params, IpcParams::Command { command, .. } if !command.is_read_only())
        {
            DomainError::new(
                ErrorCode::OutcomeUnknown,
                "Write may have taken effect. Check list_pending_operations / get_operation before retrying.",
            )
        } else {
            err
        }
    })?;
    match response {
        JsonRpcResponse::Ok { id, result, .. } if id == req.id => Ok(*result),
        JsonRpcResponse::Err { id, error, .. }
            if id == req.id && error.code == error.data.code.to_jsonrpc_code() =>
        {
            Err(error.data)
        }
        _ => Err(mismatch()),
    }
}

#[test]
fn startup_probe_never_prevents_an_exclusive_host_lock() {
    use dotools_platform::SingleInstanceLock;
    use std::sync::Barrier;
    let root = std::env::temp_dir().join(format!("host-probe-{}", Uuid::new_v4()));
    let client = HostClient::new(&root, "probe", AutoWakeConfig::Disabled);
    let gate = Barrier::new(2);
    std::thread::scope(|scope| {
        let probe = scope.spawn(|| {
            gate.wait();
            for _ in 0..300 {
                let _ = client.host_starting().unwrap();
            }
        });
        gate.wait();
        for _ in 0..100 {
            let lock = SingleInstanceLock::try_acquire(&root).expect("probe must not hold a lock");
            assert!(client.host_starting().unwrap());
            drop(lock);
            assert!(!client.host_starting().unwrap());
        }
        probe.join().unwrap();
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn credential_lives_only_for_the_proxy_and_its_clones() {
    let new = || HostClient::new("test", "codex", AutoWakeConfig::Disabled);
    let client = new();
    assert_eq!(client.credential, client.clone().credential);
    assert_ne!(client.credential, new().credential);
    assert_eq!(format!("{:?}", client.credential), "[redacted]");
    assert!(!format!("{client:?}").contains(&format!("{:?}", client.credential.0)));
}
