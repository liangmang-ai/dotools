use super::*;
use dotools_platform::{
    SingleInstanceLock, read_jsonrpc_request,
    transport::{LocalIpcListener, LocalIpcStream},
    write_jsonrpc_response,
};
use dotools_protocol::*;
use rmcp::{ServiceExt, model::CallToolRequestParams};
use serde_json::{Value, json};
#[cfg(unix)]
use std::sync::{Arc, OnceLock};
use std::{collections::HashSet, fs, path::PathBuf, time::Duration};
#[cfg(unix)]
use tokio::sync::{Mutex, mpsc};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    time::{sleep, timeout},
};
use uuid::Uuid;

#[test]
fn unsupported_notification_links_are_never_advertised_or_forwarded() {
    for name in ["create_reminder", "send_notification"] {
        let tool = crate::tools::TOOLS
            .iter()
            .find(|tool| tool.name == name)
            .unwrap();
        assert!(
            tool.input_schema["properties"]
                .get("on_click_url")
                .is_none()
        );
        let args = json!({"title":"hello", "body":"world", "on_click_url":"https://example.org"});
        let err = crate::tools::route(name, args.as_object().unwrap().clone()).unwrap_err();
        assert_eq!(err.code, ErrorCode::PlatformUnsupported);
    }
}

#[test]
fn tool_validation_identifies_nested_fields_without_echoing_values() {
    for (name, args, path, hint) in [
        (
            "create_reminder",
            json!({"title":"tea","schedule":{"kind":"daily","hour":9,"minute":0}}),
            "/schedule/timezone",
            "timezone",
        ),
        (
            "create_reminder",
            json!({"title":"tea","schedule":{"kind":"absolute","fire_at":"private-value","timezone":"UTC"}}),
            "/schedule/fire_at",
            "RFC 3339",
        ),
        (
            "update_reminder",
            json!({"reminder_id":"r1","expected_revision":0,"schedule":{"kind":"relative_seconds","delay_seconds":1,"extra":"private-value"}}),
            "/schedule/extra",
            "Remove",
        ),
        (
            "create_plugin",
            json!({"manifest_json":{"secret":"private-value"}}),
            "/manifest_json",
            "JSON string",
        ),
        (
            "create_reminder",
            json!({"title":"tea","schedule":{"kind":"daily","hour":24,"minute":0,"timezone":"UTC"}}),
            "/schedule/hour",
            "23",
        ),
        (
            "get_plugin",
            json!({"plugin_id":"id","a/b~":"private-value"}),
            "/a~1b~0",
            "Remove",
        ),
    ] {
        let error = crate::tools::route(name, args.as_object().unwrap().clone()).unwrap_err();
        let detail = &error.issues[0];
        assert_eq!(detail.path, path);
        assert!(
            detail.suggestion.as_ref().unwrap().contains(hint),
            "{detail:?}"
        );
        assert!(!format!("{error:?}").contains("private-value"));
        if name.ends_with("reminder") {
            assert!(!format!("{error:?}").contains("plugin"));
        }
    }
}

#[test]
fn daily_tools_advertise_and_honor_named_timezone_by_default() {
    for tool in crate::tools::TOOLS
        .iter()
        .filter(|tool| matches!(tool.name.as_ref(), "create_reminder" | "update_reminder"))
    {
        let choices = tool.input_schema["properties"]["schedule"]["oneOf"]
            .as_array()
            .unwrap();
        assert!(
            choices
                .iter()
                .any(|s| s["properties"]["kind"]["const"] == "weekdays")
        );
        let daily = choices
            .iter()
            .find(|s| s["properties"]["kind"]["const"] == "daily")
            .unwrap();
        assert_eq!(
            daily["properties"]["follow_current_timezone"]["default"],
            false
        );
    }
    let mut args = json!({"title":"report","schedule":{"kind":"weekdays","hour":18,"minute":0,"timezone":"Asia/Shanghai"}});
    let (_, command) =
        crate::tools::route("create_reminder", args.as_object().unwrap().clone()).unwrap();
    assert!(matches!(
        command,
        IpcCommand::CreateReminder {
            schedule: ScheduleSpec::Weekdays {
                follow_current_timezone: false,
                ..
            },
            ..
        }
    ));
    args["schedule"]["kind"] = json!("daily");
    let (_, command) =
        crate::tools::route("create_reminder", args.as_object().unwrap().clone()).unwrap();
    assert!(matches!(
        command,
        IpcCommand::CreateReminder {
            schedule: ScheduleSpec::Daily {
                follow_current_timezone: false,
                ..
            },
            ..
        }
    ));
}

// Prefer the real filesystem listener and the platform connector. Sandboxed
// macOS builds can deny bind(2) even for private writable directories. There
// use real, anonymous AF_UNIX streams and keep all framing and I/O identical.
#[cfg(unix)]
#[derive(Debug, Default, Clone)]
pub(crate) struct SocketPairs(Arc<OnceLock<mpsc::UnboundedSender<LocalIpcStream>>>);
#[cfg(unix)]
impl SocketPairs {
    pub(crate) fn connect(&self) -> Option<LocalIpcStream> {
        let sender = self.0.get()?;
        let (client, server) = LocalIpcStream::pair().unwrap();
        sender.send(server).unwrap();
        Some(client)
    }
}

enum Listener {
    Named(LocalIpcListener),
    #[cfg(unix)]
    Anonymous(Mutex<mpsc::UnboundedReceiver<LocalIpcStream>>),
}

impl Listener {
    async fn accept(&self) -> LocalIpcStream {
        match self {
            Self::Named(l) => {
                let (stream, peer) = l.accept().await.unwrap();
                assert!(!peer.os_uid_or_sid.is_empty());
                stream
            }
            #[cfg(unix)]
            Self::Anonymous(rx) => rx.lock().await.recv().await.unwrap(),
        }
    }
}

struct Root(PathBuf, #[cfg(unix)] SocketPairs);
impl Root {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("dt-mcp-{}", Uuid::new_v4()));
        Self(
            path,
            #[cfg(unix)]
            SocketPairs::default(),
        )
    }
    fn listen(&self) -> Listener {
        match LocalIpcListener::bind(&self.0) {
            Ok(l) => Listener::Named(l),
            #[cfg(unix)]
            Err(e)
                if cfg!(target_os = "macos")
                    && e.message.starts_with("failed binding UDS")
                    && e.message.contains("(os error 1)") =>
            {
                eprintln!("Sandbox denied UDS bind, using an AF_UNIX socket pair.");
                let (tx, rx) = mpsc::unbounded_channel();
                self.1.0.set(tx).unwrap();
                Listener::Anonymous(Mutex::new(rx))
            }
            Err(e) => panic!("{e}"),
        }
    }
    fn with_policy(&self, wake: AutoWakeConfig) -> HostClient {
        #[cfg(unix)]
        {
            let mut client = HostClient::new(&self.0, "configured-client", wake);
            client.sockets = self.1.clone();
            client
        }
        #[cfg(not(unix))]
        {
            HostClient::new(&self.0, "configured-client", wake)
        }
    }
    fn client(&self) -> HostClient {
        self.with_policy(AutoWakeConfig::Disabled)
    }
    fn wake(&self, binary: PathBuf, ms: u64) -> HostClient {
        self.with_policy(AutoWakeConfig::Enabled {
            binary,
            args: vec!["--list".into()],
            timeout: Duration::from_millis(ms),
            poll_interval: Duration::from_millis(10),
        })
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hello() -> HelloReply {
    HelloReply {
        protocol_version: IPC_PROTOCOL_VERSION,
        supported_versions: Some(dotools_protocol::SUPPORTED_IPC_VERSIONS),
        host_version: "test-host".into(),
        safe_mode: true,
        assigned_client_id: "verified-123".into(),
    }
}

async fn accept(listener: &Listener) -> (BufReader<LocalIpcStream>, String) {
    let stream = listener.accept().await;
    let mut r = BufReader::new(stream);
    let request = read_jsonrpc_request(&mut r).await.unwrap().unwrap();
    let IpcParams::Hello(h) = request.params else {
        panic!("hello required")
    };
    assert_eq!(h.protocol_version, IPC_PROTOCOL_VERSION);
    assert_eq!(
        h.supported_versions,
        Some(dotools_protocol::SUPPORTED_IPC_VERSIONS)
    );
    assert_eq!(h.client_name, "configured-client");
    assert!(h.credential.is_some());
    assert!(!h.client_version.is_empty());
    assert!(h.pid > 0);
    (r, request.id)
}

async fn receive(listener: &Listener) -> (LocalIpcStream, RequestMeta, IpcCommand) {
    let (mut r, id) = accept(listener).await;
    write_jsonrpc_response(
        r.get_mut(),
        &JsonRpcResponse::ok(id, IpcResult::Hello(hello())),
    )
    .await
    .unwrap();
    let request = read_jsonrpc_request(&mut r).await.unwrap().unwrap();
    let IpcParams::Command { meta, command } = request.params else {
        panic!("command required")
    };
    assert_eq!(request.id, meta.request_id);
    assert_eq!(request.method, command.method_name());
    (r.into_inner(), meta, command)
}

async fn reply(stream: &mut LocalIpcStream, meta: RequestMeta, payload: IpcPayload) {
    write_jsonrpc_response(
        stream,
        &JsonRpcResponse::ok(meta.request_id, IpcResult::Payload(Box::new(payload))),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn disabled_missing_binary_and_startup_deadline_never_write_host_data() {
    let root = Root::new();
    for client in [
        root.client(),
        root.wake(root.0.join("missing.exe"), 500),
        root.wake(std::env::current_exe().unwrap(), 80),
    ] {
        let error = client.command(IpcCommand::Ping).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::HostNotRunning);
        assert!(!root.0.exists());
    }
}

#[cfg(unix)] // Uses /bin/sh as the stub launcher.
#[tokio::test]
async fn auto_wake_launches_host_polls_and_negotiates() {
    check_auto_wake(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn auto_wake_recovers_when_stale_lock_names_a_live_unrelated_process() {
    check_auto_wake(true).await;
}

#[cfg(unix)]
async fn check_auto_wake(stale_pid: bool) {
    let root = Root::new();
    fs::create_dir_all(&root.0).unwrap();
    if stale_pid {
        let lock = SingleInstanceLock::try_acquire(&root.0).unwrap();
        drop(lock);
        fs::write(root.0.join("run/host.lock"), std::process::id().to_string()).unwrap();
    }
    let wake = AutoWakeConfig::Enabled {
        binary: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            r#"printf ready > "$DOTOOLS_DATA_DIR/ready""#.into(),
        ],
        timeout: Duration::from_secs(3),
        poll_interval: Duration::from_millis(10),
    };
    let host = root.with_policy(wake);
    let serve = async {
        while !root.0.join("ready").is_file() {
            sleep(Duration::from_millis(10)).await;
        }
        let _lock = SingleInstanceLock::try_acquire(&root.0).unwrap();
        sleep(Duration::from_millis(40)).await;
        let listener = root.listen();
        let (mut stream, meta, cmd) = receive(&listener).await;
        assert_eq!(cmd, IpcCommand::Ping);
        reply(
            &mut stream,
            meta,
            IpcPayload::Pong {
                host_version: "launched".into(),
            },
        )
        .await;
    };
    let ((), reply) = timeout(Duration::from_secs(4), async {
        tokio::join!(serve, host.command(IpcCommand::Ping))
    })
    .await
    .unwrap();
    assert_eq!(
        reply.unwrap(),
        IpcPayload::Pong {
            host_version: "launched".into()
        }
    );
}

#[tokio::test]
async fn running_host_lock_avoids_a_second_launch() {
    let root = Root::new();
    let _lock = SingleInstanceLock::try_acquire(&root.0).unwrap();
    let host = root.wake(root.0.join("must-not-spawn.exe"), 1000);
    let serve = async {
        sleep(Duration::from_millis(45)).await;
        let listener = root.listen();
        let (mut r, id) = accept(&listener).await;
        write_jsonrpc_response(
            r.get_mut(),
            &JsonRpcResponse::ok(id, IpcResult::Hello(hello())),
        )
        .await
        .unwrap();
    };
    let (session, ()) = tokio::join!(host.connect(), serve);
    assert_eq!(session.unwrap().assigned_client_id(), "verified-123");
}

#[tokio::test]
async fn verified_handshake_and_command_forwarding() {
    let root = Root::new();
    let listener = root.listen();
    let meta = RequestMeta {
        request_id: "request:123".into(),
        idempotency_key: Some("key".into()),
        timeout_ms: Some(1000),
    };
    let serve = async {
        let (mut stream, received, cmd) = receive(&listener).await;
        assert_eq!(meta, received);
        assert_eq!(cmd, IpcCommand::ListPendingOperations);
        reply(
            &mut stream,
            received,
            IpcPayload::Operations { operations: vec![] },
        )
        .await;
    };
    let call = async {
        let session = root.client().connect().await.unwrap();
        assert_eq!(session.hello(), &hello());
        assert_eq!(
            session
                .send(meta.clone(), IpcCommand::ListPendingOperations)
                .await
                .unwrap(),
            IpcPayload::Operations { operations: vec![] }
        );
    };
    tokio::join!(serve, call);
}

#[tokio::test]
async fn client_checks_host_range_and_handles_legacy_rejections() {
    use dotools_protocol::IpcVersions;
    let root = Root::new();
    let listener = root.listen();
    for case in ["newer", "legacy", "disjoint", "unsupported"] {
        let serve = async {
            let (mut r, id) = accept(&listener).await;
            let mut reply = hello();
            reply.supported_versions = match case {
                "newer" => Some(IpcVersions {
                    min: IPC_PROTOCOL_VERSION,
                    max: IPC_PROTOCOL_VERSION + 1,
                }),
                "disjoint" => Some(IpcVersions::exact(8192)),
                _ => None,
            };
            let frame = if case == "unsupported" {
                JsonRpcResponse::err(
                    id,
                    DomainError::new(ErrorCode::ProtocolMismatch, "unsupported IPC version"),
                )
            } else {
                JsonRpcResponse::ok(id, IpcResult::Hello(reply))
            };
            write_jsonrpc_response(r.get_mut(), &frame).await.unwrap();
        };
        let client = root.client();
        let ((), result) = tokio::join!(serve, client.connect());
        if matches!(case, "newer" | "legacy") {
            assert!(result.is_ok());
        } else {
            let error = result.err().unwrap();
            assert_eq!(error.code, ErrorCode::ProtocolMismatch);
            assert!(error.message.contains("重启 AI 客户端"));
            if case == "disjoint" {
                assert!(error.message.contains("8192"));
            }
        }
    }
}

#[tokio::test]
async fn rejects_wrong_id_version_envelope_truncation_and_hello_shape() {
    let root = Root::new();
    let listener = root.listen();
    for (case, code) in [
        ("id", ErrorCode::ProtocolMismatch),
        ("version", ErrorCode::ProtocolMismatch),
        ("protocol", ErrorCode::ProtocolMismatch),
        ("blank", ErrorCode::ProtocolMismatch),
        ("both", ErrorCode::ValidationFailed),
        ("truncated", ErrorCode::ValidationFailed),
        ("payload", ErrorCode::ProtocolMismatch),
        ("error-id", ErrorCode::ProtocolMismatch),
    ] {
        let serve = async {
            let (r, id) = accept(&listener).await;
            let mut frame = json!(JsonRpcResponse::ok(&id, IpcResult::Hello(hello())));
            match case {
                "id" => frame["id"] = json!("wrong"),
                "error-id" => {
                    frame = json!(JsonRpcResponse::err(
                        "wrong",
                        DomainError::new(ErrorCode::NotFound, "not found")
                    ))
                }
                "version" => frame["jsonrpc"] = json!("1.0"),
                "protocol" => frame["result"]["protocol_version"] = json!(99),
                "blank" => frame["result"]["assigned_client_id"] = json!("  "),
                "both" => frame["error"] = Value::Null,
                "payload" => {
                    frame["result"] =
                        json!(IpcResult::Payload(Box::new(IpcPayload::ClipboardWritten)))
                }
                _ => (),
            }
            let mut raw = frame.to_string();
            if case != "truncated" {
                raw.push('\n');
            }
            r.into_inner().write_all(raw.as_bytes()).await.unwrap();
        };
        let client = root.client();
        let ((), result) = tokio::join!(serve, client.connect());
        assert_eq!(result.err().unwrap().code, code, "{case}");
    }
}

#[tokio::test]
async fn command_deadline_does_not_block_cancel_or_retry_a_write() {
    let root = Root::new();
    let listener = root.listen();
    let client = root.client();
    let serve = async {
        let (_slow, _, cmd) = receive(&listener).await;
        assert!(matches!(cmd, IpcCommand::RunPlugin { .. }));
        let (mut stream, meta, cmd) = receive(&listener).await;
        assert!(matches!(cmd, IpcCommand::CancelOperation { .. }));
        write_jsonrpc_response(
            &mut stream,
            &JsonRpcResponse::err(
                meta.request_id,
                DomainError::new(ErrorCode::NotFound, "missing"),
            ),
        )
        .await
        .unwrap();
        assert!(
            timeout(Duration::from_millis(1350), listener.accept())
                .await
                .is_err()
        );
    };
    let run = client.send(
        RequestMeta {
            request_id: "slow".into(),
            idempotency_key: None,
            timeout_ms: Some(100),
        },
        IpcCommand::RunPlugin {
            plugin_id: "p1".into(),
            input: None,
        },
    );
    let cancel = async {
        sleep(Duration::from_millis(15)).await;
        client
            .command(IpcCommand::CancelOperation {
                operation_id: "a".into(),
            })
            .await
    };
    let ((), run, cancel) = tokio::join!(serve, run, cancel);
    let err = run.unwrap_err();
    assert_eq!(err.code, ErrorCode::OutcomeUnknown);
    assert!(err.message.contains("list_pending_operations"));
    assert_eq!(cancel.unwrap_err().code, ErrorCode::NotFound);
}

fn cases() -> Vec<(&'static str, Value)> {
    let raw = r#"{"id":"original","id":"duplicate"}"#;
    vec![
        (
            "list_plugins",
            json!({"runtime":"declarative","status":"active","keyword":"项目"}),
        ),
        ("get_plugin_schema", json!({})),
        ("get_plugin", json!({"plugin_id":"xj"})),
        (
            "create_plugin",
            json!({"manifest_json":raw,"as_draft":true}),
        ),
        (
            "update_plugin",
            json!({"plugin_id":"xj","manifest_json":raw,"expected_revision":4,"draft_id":"d1"}),
        ),
        (
            "commit_draft",
            json!({"draft_id":"d1","expected_draft_revision":5}),
        ),
        (
            "toggle_plugin",
            json!({"plugin_id":"xj","enabled":false,"expected_revision":6}),
        ),
        (
            "delete_plugin",
            json!({"plugin_id":"xj","expected_revision":7}),
        ),
        (
            "restore_plugin",
            json!({"plugin_id":"xj","expected_revision":8,"target_revision":3}),
        ),
        (
            "test_plugin",
            json!({"target":{"target":"active_plugin","plugin_id":"xj"},"mock_input":"a"}),
        ),
        (
            "test_plugin",
            json!({"target":{"target":"draft","draft_id":"d1"}}),
        ),
        (
            "test_plugin",
            json!({"target":{"target":"candidate_json","manifest_json":raw}}),
        ),
        ("run_plugin", json!({"plugin_id":"xj","input":"go"})),
        ("get_plugin_logs", json!({"plugin_id":"xj","limit":7})),
        ("get_operation", json!({"operation_id":"o1"})),
        ("list_pending_operations", json!({})),
        ("cancel_operation", json!({"operation_id":"o1"})),
        (
            "list_reminders",
            json!({"include_inactive":true,"offset":10,"limit":5}),
        ),
        (
            "create_reminder",
            json!({"title":"tea","body":"break","schedule":{"kind":"relative_seconds","delay_seconds":20}}),
        ),
        (
            "create_reminder",
            json!({"title":"early","schedule":{"kind":"absolute","fire_at":"2035-01-01T01:02:03Z","timezone":"UTC"}}),
        ),
        (
            "update_reminder",
            json!({"reminder_id":"r1","expected_revision":9,"title":"title","body":"body","schedule":{"kind":"daily","hour":1,"minute":5,"timezone":"Asia/Shanghai","follow_current_timezone":false}}),
        ),
        (
            "delete_reminder",
            json!({"reminder_id":"r1","expected_revision":10}),
        ),
        ("send_notification", json!({"title":"tea","body":"time"})),
        ("search_items", json!({"query":"xj","limit":3})),
        ("clipboard_read", json!({"limit":2})),
        ("clipboard_write", json!({"text":"中文\nnew line"})),
        ("get_diagnostics", json!({})),
        ("get_activity", json!({"plugin_id":"xj"})),
    ]
}

async fn rpc(io: &mut BufReader<DuplexStream>, id: u64, method: &str, params: Value) -> Value {
    let frame = json!({"jsonrpc":"2.0","method":method,"id":id,"params":params});
    io.get_mut()
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    timeout(Duration::from_secs(5), io.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let result: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(result["jsonrpc"], "2.0");
    assert_eq!(result["id"], id);
    result
}

fn transport(host: HostClient) -> BufReader<DuplexStream> {
    let (server, stream) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        McpServer::new(host)
            .serve(server)
            .await
            .unwrap()
            .waiting()
            .await
            .unwrap();
    });
    BufReader::new(stream)
}

async fn start_server(host: HostClient) -> BufReader<DuplexStream> {
    let mut io = transport(host);
    let init = rpc(&mut io, 1, "initialize", json!({
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"untrusted-name","version":"1"}
    })).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "dotools");
    let instructions = init["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("get_plugin_schema"));
    assert!(instructions.contains("dotools://schema/plugin"));
    io.get_mut()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    io
}

#[cfg(any(windows, target_os = "macos"))]
#[tokio::test]
async fn denied_credential_still_initializes_and_returns_an_actionable_tool_error() {
    use keyring::credential::{Credential, CredentialBuilderApi};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static READS: AtomicUsize = AtomicUsize::new(0);
    struct Locked;
    impl CredentialBuilderApi for Locked {
        fn build(&self, _: Option<&str>, _: &str, _: &str) -> keyring::Result<Box<Credential>> {
            READS.fetch_add(1, Ordering::SeqCst);
            Err(keyring::Error::NoStorageAccess(Box::new(
                std::io::Error::other("private"),
            )))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    // No real system credential is read. This test binary otherwise uses
    // unconfigured proxy clients or explicitly injected mock entries.
    keyring::set_default_credential_builder(Box::new(Locked));
    let root = Root::new();
    let mut host = root.client();
    let slot = Uuid::new_v4().to_string();
    host.use_identity_slot(&slot).unwrap();
    let mut io = start_server(host).await;
    let list = rpc(&mut io, 2, "tools/list", json!({})).await;
    assert!(list["result"]["tools"].is_array());
    assert_eq!(READS.load(Ordering::SeqCst), 0);
    let call = rpc(
        &mut io,
        3,
        "tools/call",
        json!({"name":"get_plugin_schema","arguments":{}}),
    )
    .await;
    assert_eq!(call["result"]["isError"], true);
    let details = &call["result"]["structuredContent"];
    assert_eq!(details["code"], "credential_unavailable");
    assert!(details["suggestion"].as_str().unwrap().contains("Keychain"));
    assert!(!call.to_string().contains(&slot));
    assert!(!call.to_string().contains("private"));
    let read = rpc(
        &mut io,
        4,
        "resources/read",
        json!({"uri":"dotools://schema/plugin"}),
    )
    .await;
    assert_eq!(read["error"]["data"]["code"], "credential_unavailable");
    assert_eq!(READS.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn schema_guidance_works_for_clients_with_tools_only() {
    let root = Root::new();
    let listener = root.listen();
    let mut io = start_server(root.client()).await;
    let list = rpc(&mut io, 2, "tools/list", json!({})).await;
    let listed = list["result"]["tools"].as_array().unwrap();
    for name in ["create_plugin", "test_plugin"] {
        let tool = listed.iter().find(|t| t["name"] == name).unwrap();
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains("get_plugin_schema"));
        let (_, example) = description.split_once("Example manifest_json: ").unwrap();
        parse_strict_plugin_str(example).expect("example must pass full host validation");
    }
    assert!(listed.iter().any(|t| t["name"] == "get_plugin_schema"));
    let payload = IpcPayload::Schema {
        json_schema: PLUGIN_JSON_SCHEMA_2020_12.into(),
    };
    let serve = async {
        let (mut stream, meta, command) = receive(&listener).await;
        assert_eq!(command, IpcCommand::GetPluginSchema);
        reply(&mut stream, meta, payload.clone()).await;
    };
    let call = rpc(
        &mut io,
        3,
        "tools/call",
        json!({"name":"get_plugin_schema","arguments":{}}),
    );
    let ((), frame) = timeout(Duration::from_secs(5), async { tokio::join!(serve, call) })
        .await
        .unwrap();
    assert_eq!(frame["result"]["structuredContent"], json!(payload));
}

#[tokio::test]
async fn plugin_preflight_and_activation_guidance_reach_structured_mcp_clients() {
    let root = Root::new();
    let listener = root.listen();
    let mut io = start_server(root.client()).await;
    let raw = include_str!("../../../examples/plugins/temperature-converter/plugin.json");
    let mut preflight = parse_strict_plugin_str(raw).unwrap().preflight();
    preflight.host_checked = true;
    let payload=IpcPayload::TestResult{result:serde_json::from_value(json!({
        "dry_run":true,"valid":true,"detected_permissions":[],"requires_approval":false,"warnings":["JS disabled"],"preflight":preflight
    })).unwrap()};
    let serve = async {
        let (mut stream, meta, request) = receive(&listener).await;
        assert!(matches!(request, IpcCommand::TestPlugin { .. }));
        reply(&mut stream, meta, payload).await;
        let (mut stream, meta, request) = receive(&listener).await;
        assert!(matches!(request, IpcCommand::CreatePlugin { .. }));
        write_jsonrpc_response(
            &mut stream,
            &JsonRpcResponse::err(
                meta.request_id,
                DomainError::new(ErrorCode::PlatformUnsupported, "Host operation failed."),
            ),
        )
        .await
        .unwrap();
    };
    let client = async {
        let frame=rpc(&mut io,2,"tools/call",json!({"name":"test_plugin","arguments":{"target":{"target":"candidate_json","manifest_json":raw}}})).await;
        let report = &frame["result"]["structuredContent"]["result"];
        assert_eq!(report["valid"], true);
        assert_eq!(report["preflight"], json!(preflight));
        let frame = rpc(
            &mut io,
            3,
            "tools/call",
            json!({"name":"create_plugin","arguments":{"manifest_json":raw,"as_draft":false}}),
        )
        .await;
        let error = &frame["result"]["structuredContent"];
        assert_eq!(error["code"], "platform_unsupported");
        let hint = error["suggestion"].as_str().unwrap();
        assert!(hint.contains("open_url") && hint.contains("dotools-plugin-worker"));
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(serve, client)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn every_tool_routes_over_rmcp_and_local_ipc_with_lossless_errors() {
    let root = Root::new();
    let listener = root.listen();
    let mut io = start_server(root.client()).await;
    let list = rpc(&mut io, 2, "tools/list", json!({})).await;
    let listed = list["result"]["tools"].as_array().unwrap();
    assert_eq!(listed.len(), 25);
    assert_eq!(
        listed
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<HashSet<_>>(),
        cases().iter().map(|(name, _)| *name).collect()
    );
    let mut request_ids = HashSet::new();
    for (index, (name, original)) in cases().into_iter().enumerate() {
        let mut args = original.clone();
        let schema = &listed.iter().find(|t| t["name"] == name).unwrap()["inputSchema"];
        assert_eq!(schema["additionalProperties"], false);
        let with_key = schema["properties"].get("idempotency_key").is_some();
        if with_key {
            args["idempotency_key"] = json!("retry-safe");
        }
        args["timeout_ms"] = json!(2500);
        let mut error = DomainError::revision_conflict(2, 7);
        error.operation_id = Some("op-id".into());
        error.issues.push(ValidationIssue::new(
            "/action",
            "invalid",
            "bad action",
            Some("fix".into()),
        ));
        let serve = async {
            let (mut stream, meta, command) = receive(&listener).await;
            assert!(request_ids.insert(meta.request_id.clone()));
            assert_eq!(
                meta.idempotency_key.as_deref(),
                with_key.then_some("retry-safe")
            );
            assert_eq!(meta.timeout_ms, Some(2500));
            let mut expected = original;
            expected["op"] = json!(name);
            assert_eq!(json!(command), expected);
            write_jsonrpc_response(
                &mut stream,
                &JsonRpcResponse::err(meta.request_id, error.clone()),
            )
            .await
            .unwrap();
        };
        let call = rpc(
            &mut io,
            index as u64 + 3,
            "tools/call",
            json!({"name":name,"arguments":args}),
        );
        let ((), frame) = timeout(Duration::from_secs(5), async { tokio::join!(serve, call) })
            .await
            .unwrap();
        let result = &frame["result"];
        assert_eq!(result["isError"], true, "{name}: {frame}");
        let mut expected = json!(error);
        expected["suggestion"] = json!(error.recovery_hint());
        assert!(error.recovery_hint().contains("expected_revision"));
        assert_eq!(result["structuredContent"], expected);
        assert_eq!(result["content"][0]["text"], expected.to_string());
    }
}

#[tokio::test]
async fn all_resources_forward_and_history_denial_is_structured() {
    let root = Root::new();
    let listener = root.listen();
    let mut io = start_server(root.client()).await;
    let list = rpc(&mut io, 2, "resources/list", json!({})).await;
    let resources = list["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 4);
    for (i, (uri, cmd, payload)) in [
        (
            "dotools://schema/plugin",
            IpcCommand::GetPluginSchema,
            IpcPayload::Schema {
                json_schema: PLUGIN_JSON_SCHEMA_2020_12.into(),
            },
        ),
        (
            "dotools://plugins/index",
            IpcCommand::ListPlugins {
                runtime: None,
                status: None,
                keyword: None,
            },
            IpcPayload::Plugins { plugins: vec![] },
        ),
        (
            "dotools://reminders/active",
            IpcCommand::ListReminders {
                limit: None,
                offset: 0,
                include_inactive: false,
            },
            IpcPayload::Reminders {
                next_offset: None,
                reminders: vec![],
                occurrences: vec![],
                permission_status: NotificationPermissionStatus::Denied,
            },
        ),
        (
            "dotools://history/recent",
            IpcCommand::ListRecentHistory { limit: None },
            IpcPayload::History { entries: vec![] },
        ),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(resources.iter().any(|r| r["uri"] == uri));
        let serve = async {
            let (mut stream, meta, command) = receive(&listener).await;
            assert_eq!(cmd, command);
            reply(&mut stream, meta, payload.clone()).await;
        };
        let ((), response) = tokio::join!(
            serve,
            rpc(&mut io, 3 + i as u64, "resources/read", json!({"uri":uri}))
        );
        let content = &response["result"]["contents"][0];
        assert_eq!(content["uri"], uri);
        assert_eq!(content["mimeType"], "application/json");
        let text = content["text"].as_str().unwrap();
        if i == 0 {
            assert_eq!(text, PLUGIN_JSON_SCHEMA_2020_12);
        } else {
            assert_eq!(serde_json::from_str::<Value>(text).unwrap(), json!(payload));
        }
    }
    let serve = async {
        let (mut stream, meta, _) = receive(&listener).await;
        write_jsonrpc_response(
            &mut stream,
            &JsonRpcResponse::err(
                meta.request_id,
                DomainError::new(ErrorCode::PermissionDenied, "private"),
            ),
        )
        .await
        .unwrap();
    };
    let ((), denial) = tokio::join!(
        serve,
        rpc(
            &mut io,
            7,
            "resources/read",
            json!({"uri":"dotools://history/recent"})
        )
    );
    assert_eq!(denial["error"]["data"]["code"], "permission_denied");
    assert_eq!(
        denial["error"]["code"],
        ErrorCode::PermissionDenied.to_jsonrpc_code()
    );
    let unknown = rpc(
        &mut io,
        8,
        "resources/read",
        json!({"uri":"file:///private"}),
    )
    .await;
    assert_eq!(unknown["error"]["data"]["code"], "not_found");
}

#[tokio::test]
async fn offline_discovery_and_validation_never_dispatch_unlisted_commands() {
    let root = Root::new();
    let server = McpServer::new(root.client());
    for (name, args) in [
        ("create_plugin", json!({"manifest_json":{"id":"lost"}})),
        ("list_plugins", json!({"op":"clipboard_read"})),
        ("delete_plugin", json!({"plugin_id":"missing-cas"})),
        ("search_items", json!({"query":"x","client_id":"host_ui"})),
        (
            "test_plugin",
            json!({"target":{"target":"draft","draft_id":"id","manifest_json":"{}"}}),
        ),
        ("get_diagnostics", json!({"timeout_ms":0})),
        ("clipboard_read", json!({"limit":u64::MAX})),
        (
            "test_plugin",
            json!({"target":{"target":"draft","draft_id":" "}}),
        ),
        (
            "create_reminder",
            json!({"schedule":{"kind":"other"},"title":"bad"}),
        ),
    ] {
        let req =
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
        let res = server.invoke(req).await.unwrap();
        assert_eq!(res.structured_content.unwrap()["code"], "validation_failed");
    }
    for name in ["decide_approval", "ping", "list_recent_history", "hello"] {
        assert!(
            server
                .invoke(CallToolRequestParams::new(name))
                .await
                .is_err()
        );
    }
    let err = server
        .invoke(CallToolRequestParams::new("list_plugins"))
        .await
        .unwrap();
    assert_eq!(err.structured_content.unwrap()["code"], "host_not_running");
    assert!(!root.0.exists());
}

#[tokio::test]
async fn stateless_mcp_without_initialize_returns_structured_tool_success() {
    let root = Root::new();
    let listener = root.listen();
    let mut io = transport(root.client());
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientInfo":{"name":"untrusted","version":"1"},
        "io.modelcontextprotocol/clientCapabilities":{}
    });
    let list = rpc(&mut io, 1, "tools/list", json!({"_meta":meta})).await;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 25);
    let serve = async {
        let (mut stream, meta, command) = receive(&listener).await;
        assert_eq!(
            command,
            IpcCommand::ListPlugins {
                runtime: None,
                status: None,
                keyword: None
            }
        );
        reply(&mut stream, meta, IpcPayload::Plugins { plugins: vec![] }).await;
    };
    let call = rpc(
        &mut io,
        2,
        "tools/call",
        json!({"_meta":meta,"name":"list_plugins","arguments":{}}),
    );
    let ((), frame) = timeout(Duration::from_secs(5), async { tokio::join!(serve, call) })
        .await
        .unwrap();
    assert_eq!(frame["result"]["isError"], false);
    assert_eq!(
        frame["result"]["structuredContent"],
        json!({"kind":"plugins","plugins":[]})
    );
}

#[tokio::test]
async fn mismatched_command_payload_or_error_code_is_never_forwarded() {
    let root = Root::new();
    let listener = root.listen();
    let client = root.client();
    for case in ["kind", "error", "id", "repeat-hello"] {
        let serve = async {
            let (mut stream, meta, _) = receive(&listener).await;
            let mut response = JsonRpcResponse::ok(
                &meta.request_id,
                IpcResult::Payload(Box::new(IpcPayload::History { entries: vec![] })),
            );
            match case {
                "error" => {
                    response = JsonRpcResponse::err(
                        &meta.request_id,
                        DomainError::new(ErrorCode::PermissionDenied, "private"),
                    );
                    if let JsonRpcResponse::Err { error, .. } = &mut response {
                        error.code = -1;
                    }
                }
                "id" => {
                    response = JsonRpcResponse::ok(
                        "another-command",
                        IpcResult::Payload(Box::new(IpcPayload::Pong {
                            host_version: "1".into(),
                        })),
                    )
                }
                "repeat-hello" => {
                    response = JsonRpcResponse::ok(&meta.request_id, IpcResult::Hello(hello()))
                }
                _ => (),
            }
            write_jsonrpc_response(&mut stream, &response)
                .await
                .unwrap();
        };
        let ((), reply) = tokio::join!(serve, client.command(IpcCommand::Ping));
        assert_eq!(
            reply.unwrap_err().code,
            ErrorCode::ProtocolMismatch,
            "{case}"
        );
    }
}

#[tokio::test]
async fn silent_peer_times_out_during_handshake_without_waking_again() {
    let root = Root::new();
    let listener = root.listen();
    let client = root.wake(root.0.join("missing.exe"), 90);
    let serve = async {
        let (_r, _id) = accept(&listener).await;
        sleep(Duration::from_millis(180)).await;
    };
    let ((), result) = tokio::join!(serve, client.connect());
    assert_eq!(result.err().unwrap().code, ErrorCode::Timeout);
}

#[tokio::test]
async fn auto_wake_host_survives_proxy_shutdown() {
    const PROXY_ROOT: &str = "DOTOOLS_TEST_ISOLATED_PROXY_ROOT";
    const TEST_NAME: &str = "tests::auto_wake_host_survives_proxy_shutdown";
    let limit = Duration::from_secs(10);
    async fn wait_for(path: PathBuf) {
        timeout(Duration::from_secs(5), async {
            while !path.is_file() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("did not observe {}", path.display()));
    }

    if let Some(dir) = std::env::var_os(PROXY_ROOT) {
        let root = PathBuf::from(dir);
        if std::env::var_os("DOTOOLS_DATA_DIR").as_deref() == Some(root.as_os_str()) {
            // The host can only acknowledge the second marker after its proxy has exited.
            #[cfg(unix)]
            // SAFETY: getsid(0) only queries the current process.
            let detached = unsafe { libc::getsid(0) } as u32 == std::process::id();
            #[cfg(windows)]
            // SAFETY: GetConsoleCP has no parameters and reports zero without a console.
            let detached = unsafe { windows_sys::Win32::System::Console::GetConsoleCP() } == 0;
            fs::write(root.join("ready"), detached.to_string()).unwrap();
            wait_for(root.join("proxy-exited")).await;
            fs::write(root.join("survived"), []).unwrap();
        } else {
            let wake = AutoWakeConfig::Enabled {
                binary: std::env::current_exe().unwrap(),
                args: vec!["--exact".into(), TEST_NAME.into()],
                timeout: limit,
                poll_interval: Duration::from_millis(30),
            };
            let _ = HostClient::new(&root, "test-proxy", wake).connect().await;
        }
        return;
    }

    let root = Root::new();
    fs::create_dir_all(&root.0).unwrap();
    let mut proxy = tokio::process::Command::new(std::env::current_exe().unwrap());
    proxy
        .args(["--exact", TEST_NAME])
        .env(PROXY_ROOT, &root.0)
        .env_remove("DOTOOLS_DATA_DIR")
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    proxy.process_group(0);
    let mut proxy = proxy.spawn().unwrap();
    wait_for(root.0.join("ready")).await;
    #[cfg(unix)]
    {
        let pid: libc::pid_t = proxy.id().unwrap().try_into().unwrap();
        assert!(pid > 1);
        // SAFETY: process_group(0) creates a private group led by this child.
        // Never signal the test runner's own process group.
        assert_eq!(unsafe { libc::getpgid(pid) }, pid);
        // SAFETY: The asserted private child process group is still owned by this test.
        assert_eq!(unsafe { libc::killpg(pid, libc::SIGTERM) }, 0);
    }
    #[cfg(windows)]
    proxy.start_kill().unwrap();
    timeout(limit, proxy.wait()).await.unwrap().unwrap();
    fs::write(root.0.join("proxy-exited"), []).unwrap();
    wait_for(root.0.join("survived")).await;
    assert_eq!(fs::read_to_string(root.0.join("ready")).unwrap(), "true");
}

#[tokio::test]
async fn auto_wake_reports_early_host_failure_before_the_poll_deadline() {
    let root = Root::new();
    let host = root.with_policy(AutoWakeConfig::Enabled {
        binary: std::env::current_exe().unwrap(),
        args: vec!["--invalid-host-startup-argument".into()],
        timeout: Duration::from_secs(10),
        poll_interval: Duration::from_secs(5),
    });
    let failed = timeout(Duration::from_secs(3), host.command(IpcCommand::Ping))
        .await
        .expect("early failure should wake the client immediately")
        .unwrap_err();
    assert_eq!(failed.code, ErrorCode::HostNotRunning);
    assert!(failed.message.contains("exited"), "{failed:?}");
    assert!(!root.0.exists());
}

#[tokio::test]
async fn host_timeout_details_survive_the_client_deadline() {
    let root = Root::new();
    let listener = root.listen();
    let client = root.client();
    let mut expected = DomainError::new(ErrorCode::OutcomeUnknown, "host is finalizing");
    expected.operation_id = Some("op-42".into());
    let serve = async {
        let (mut stream, meta, cmd) = receive(&listener).await;
        assert!(matches!(cmd, IpcCommand::RunPlugin { .. }));
        assert_eq!(meta.timeout_ms, Some(40));
        sleep(Duration::from_millis(90)).await;
        let _ = write_jsonrpc_response(
            &mut stream,
            &JsonRpcResponse::err(meta.request_id, expected.clone()),
        )
        .await;
    };
    let run = client.send(
        RequestMeta {
            request_id: "run".into(),
            idempotency_key: None,
            timeout_ms: Some(40),
        },
        IpcCommand::RunPlugin {
            plugin_id: "wf".into(),
            input: None,
        },
    );
    let ((), result) = tokio::join!(serve, run);
    assert_eq!(result.unwrap_err(), expected);
}

#[tokio::test]
async fn silent_read_only_command_still_reports_timeout() {
    let root = Root::new();
    let listener = root.listen();
    let client = root.client();
    let serve = async {
        let (_stream, _, cmd) = receive(&listener).await;
        assert_eq!(cmd, IpcCommand::Ping);
        sleep(Duration::from_millis(1300)).await;
    };
    let ping = client.send(
        RequestMeta {
            request_id: "read".into(),
            idempotency_key: None,
            timeout_ms: Some(20),
        },
        IpcCommand::Ping,
    );
    let ((), result) = tokio::join!(serve, ping);
    assert_eq!(result.unwrap_err().code, ErrorCode::Timeout);
}

#[test]
fn guidance_schedule_errors_include_the_field_limits_and_safe_examples() {
    let args = json!({"title":"private-value","schedule":{"kind":"weekdays","hour":26,"minute":0,"timezone":"UTC"}});
    let error =
        crate::tools::route("create_reminder", args.as_object().unwrap().clone()).unwrap_err();
    assert!(
        error.message.contains("schedule.hour") && error.message.contains("23"),
        "{error:?}"
    );
    for (schedule, path, example) in [
        (
            ScheduleSpec::Absolute {
                fire_at: chrono::Utc::now() - chrono::Duration::days(1),
                timezone: "UTC".into(),
            },
            "schedule.fire_at",
            "future",
        ),
        (
            ScheduleSpec::Daily {
                hour: 8,
                minute: 0,
                timezone: "private-value".into(),
                follow_current_timezone: false,
            },
            "schedule.timezone",
            "Asia/Shanghai",
        ),
    ] {
        let error = schedule.validate(chrono::Utc::now()).unwrap_err();
        assert!(
            error.message.contains(path) && error.message.contains(example),
            "{error:?}"
        );
        assert!(!json!(error).to_string().contains("private-value"));
    }
}

#[test]
fn guidance_uses_configured_identity_mode_not_the_self_reported_name() {
    use rmcp::ServerHandler;
    let root = Root::new();
    let mut host = root.client();
    let info = McpServer::new(host.clone())
        .get_info()
        .instructions
        .unwrap();
    assert!(info.contains("temporary identity") && info.contains("--identity-slot"));
    host.use_identity_slot(&Uuid::new_v4().to_string()).unwrap();
    let info = McpServer::new(host).get_info().instructions.unwrap();
    assert!(info.contains("persistent identity") && !info.contains("temporary identity"));
}
