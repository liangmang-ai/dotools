//! Exercise the real stdio proxy and local IPC with an isolated file corpus.
//! The default debug test is a smoke test. Release measures 200 calls per query.

use dotools_core::{AppService, ClientGrantField, ipc::serve_local_ipc};
use dotools_platform::{normalize_path_absolute, transport::LocalIpcListener};
use serde_json::{Value, json};
use std::{
    fs,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

struct Proxy {
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    id: usize,
}

impl Proxy {
    async fn rpc(&mut self, method: &str, params: Value) -> (Value, Duration) {
        self.id += 1;
        let frame = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        let bytes = format!("{frame}\n");
        let start = Instant::now();
        self.input.write_all(bytes.as_bytes()).await.unwrap();
        self.input.flush().await.unwrap();
        let line = timeout(Duration::from_secs(10), self.output.next_line())
            .await
            .expect("MCP response timeout")
            .unwrap()
            .expect("MCP proxy exited");
        let elapsed = start.elapsed();
        let mut reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], self.id, "{reply}");
        assert!(reply.get("error").is_none(), "{reply}");
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        (reply["result"].take(), elapsed)
    }

    async fn search(&mut self, query: &str) -> (Vec<Value>, Duration) {
        let (result, elapsed) = self
            .rpc(
                "tools/call",
                json!({
                    "name": "search_items", "arguments": {"query": query, "limit": 5}
                }),
            )
            .await;
        let items = result["structuredContent"]["items"]
            .as_array()
            .expect("search results");
        (items.clone(), elapsed)
    }
}

#[tokio::test]
async fn mcp_file_search() {
    let full = !cfg!(debug_assertions) || std::env::var("DOTOOLS_BENCH_FULL").as_deref() == Ok("1");
    let (files, samples) = if full { (10_000, 200) } else { (32, 2) };
    let temp = tempfile::tempdir().unwrap();
    let data = normalize_path_absolute(temp.path()).join("profile");
    let docs = temp.path().join("documents");
    fs::create_dir(&docs).unwrap();
    let stems = ["项目预算明细", "团队会议纪要", "客户合同", "产品设计"];
    for i in 0..files {
        fs::write(
            docs.join(format!("{}-{i:05}.xlsx", stems[i % stems.len()])),
            [],
        )
        .unwrap();
    }
    let service = AppService::open_default(&data, true).unwrap();
    assert_eq!(service.scan_user_directory(&docs).unwrap(), files);
    let listener = LocalIpcListener::bind(&data).unwrap();
    let host = tokio::spawn(serve_local_ipc(service.clone(), listener));
    let mut child = Command::new(env!("CARGO_BIN_EXE_dotools"))
        .arg("--data-dir")
        .arg(&data)
        .args(["mcp", "--client-name", "bench-client"])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut proxy = Proxy {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()).lines(),
        id: 0,
    };
    proxy
        .rpc(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"bench","version":"1.0"}
            }),
        )
        .await;
    proxy
        .input
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();

    // Register this temporary client through IPC, and grant access to just the
    // fixture index through the same host API as the native privacy panel.
    assert!(proxy.search("预算").await.0.is_empty());
    let clients = service.list_mcp_client_grants_ui().unwrap();
    assert_eq!(clients.len(), 1);
    service
        .update_client_grant_field_ui(&clients[0].client_id, ClientGrantField::SearchFiles, true)
        .unwrap();
    for query in ["预算", "xiangmuyusuan", "xmysmx"] {
        let mut times = Vec::with_capacity(samples);
        for trial in 0..=samples {
            let (items, elapsed) = proxy.search(query).await;
            assert_eq!(items.len(), 5, "{query}");
            assert!(items.iter().all(|item| item["kind"] == "file"
                && item["title"].as_str().unwrap().starts_with("项目预算明细-")));
            if trial != 0 {
                times.push(elapsed);
            }
        }
        times.sort_unstable();
        if full {
            let profile = if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            };
            let median = (times[samples / 2 - 1] + times[samples / 2]) / 2;
            let p95 = times[(samples * 95).div_ceil(100) - 1];
            eprintln!(
                "MCP {profile} files={files} query={query} samples={samples} P50={median:?} P95={p95:?}"
            );
        }
    }
    drop(proxy);
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    host.abort();
    let _ = host.await;
}
