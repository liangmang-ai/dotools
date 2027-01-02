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

    async fn search(&mut self, query: &str, limit: usize) -> (Vec<Value>, Duration) {
        let (result, elapsed) = self
            .rpc(
                "tools/call",
                json!({
                    "name": "search_items", "arguments": {"query": query, "limit": limit}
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
    let (mut proxy, child, host) = start(&service, &data).await;

    // Register this temporary client through IPC, and grant access to just the
    // fixture index through the same host API as the native privacy panel.
    assert!(proxy.search("预算", 5).await.0.is_empty());
    let clients = service.list_mcp_client_grants_ui().unwrap();
    assert_eq!(clients.len(), 1);
    service
        .update_client_grant_field_ui(&clients[0].client_id, ClientGrantField::SearchFiles, true)
        .unwrap();
    for query in ["预算", "xiangmuyusuan", "xmysmx"] {
        let mut times = Vec::with_capacity(samples);
        for trial in 0..=samples {
            let (items, elapsed) = proxy.search(query, 5).await;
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
    stop(proxy, child, host).await;
}

async fn start(
    service: &std::sync::Arc<AppService>,
    data: &std::path::Path,
) -> (
    Proxy,
    tokio::process::Child,
    tokio::task::JoinHandle<dotools_protocol::DomainResult<()>>,
) {
    let listener = LocalIpcListener::bind(data).unwrap();
    let host = tokio::spawn(serve_local_ipc(service.clone(), listener));
    let mut child = Command::new(env!("CARGO_BIN_EXE_dotools"))
        .arg("--data-dir")
        .arg(data)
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

    (proxy, child, host)
}

async fn stop(
    proxy: Proxy,
    mut child: tokio::process::Child,
    host: tokio::task::JoinHandle<dotools_protocol::DomainResult<()>>,
) {
    drop(proxy);
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    host.abort();
    let _ = host.await;
}

#[cfg(windows)]
mod windows_shortcuts {
    use super::*;
    use dotools_platform::apps::discover_apps_in;
    use std::path::Path;
    use windows::Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile,
        },
        UI::Shell::{IShellLinkW, ShellLink},
    };
    use windows::core::{HSTRING, Interface};

    fn shortcut(path: &Path, target: &Path, args: &str) {
        // SAFETY: the apartment is balanced on this thread, after releasing
        // both interfaces. These synthetic links are never executed.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            {
                let link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(&HSTRING::from(target.as_os_str())).unwrap();
                link.SetArguments(&HSTRING::from(args)).unwrap();
                let file: IPersistFile = link.cast().unwrap();
                file.Save(&HSTRING::from(path.as_os_str()), true).unwrap();
            }
            CoUninitialize();
        }
    }

    #[tokio::test]
    async fn mcp_shortcut_search() {
        let full = std::env::var("DOTOOLS_BENCH_FULL").as_deref() == Ok("1");
        if full {
            let _ = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(std::io::stderr)
                .with_env_filter("dotools_mcp_search=debug")
                .try_init();
        }
        let temp = tempfile::tempdir().unwrap();
        let data = normalize_path_absolute(temp.path()).join("profile");
        let apps = temp.path().join("apps");
        fs::create_dir(&apps).unwrap();
        let exe = std::env::current_exe().unwrap();
        fs::write(apps.join("dt00.exe"), []).unwrap();
        fs::write(apps.join("记事本.exe"), []).unwrap();
        let blocked = ["dt02", "dt05", "dt08", "jsq02"];
        for name in (1..10)
            .map(|i| format!("dt{i:02}"))
            .chain((0..3).map(|i| format!("jsq{i:02}")))
        {
            let args = if blocked.contains(&name.as_str()) {
                "extra"
            } else {
                ""
            };
            shortcut(&apps.join(format!("{name}.lnk")), &exe, args);
        }
        let mut catalog = discover_apps_in(std::slice::from_ref(&apps));
        assert_eq!(catalog.len(), 14);
        // Different title lengths prevent randomly generated profile paths
        // (and hence application IDs) breaking ties across separate runs.
        for app in &mut catalog {
            app.localized_name = None;
            let n = app
                .name
                .chars()
                .last()
                .and_then(|c| c.to_digit(10))
                .unwrap_or_default();
            app.name.push_str(&"x".repeat(n as usize));
        }
        let service = AppService::open_default(&data, true).unwrap();
        service.index_discovered_apps(&catalog).unwrap();
        let (mut proxy, child, host) = start(&service, &data).await;
        for (query, counts) in [
            ("no-match-712", [0, 0, 0, 0]),
            ("记事本", [1, 1, 1, 1]),
            ("jsq", [1, 2, 2, 2]),
            ("dt", [1, 2, 4, 7]),
        ] {
            for (limit, expected) in [1, 3, 5, 10].into_iter().zip(counts) {
                let mut reference = None;
                for cold in [true, false] {
                    let samples = if full { 30 } else { 1 };
                    let mut times = Vec::new();
                    for _ in 0..samples {
                        // "Cold" is the first request after a fresh catalog,
                        // with the same running proxy and OS disk cache.
                        if cold {
                            service.index_discovered_apps(&[]).unwrap();
                            service.index_discovered_apps(&catalog).unwrap();
                        }
                        let (items, elapsed) = proxy.search(query, limit).await;
                        assert_eq!(items.len(), expected, "{query} limit={limit}");
                        assert!(items.iter().all(|i| {
                            !blocked.contains(&i["title"].as_str().unwrap().trim_end_matches('x'))
                                && i["target"]["path"].as_str().is_none_or(str::is_empty)
                        }));
                        assert_eq!(&items, reference.get_or_insert_with(|| items.clone()));
                        times.push(elapsed);
                    }
                    if full {
                        times.sort_unstable();
                        let p50 = (times[samples / 2 - 1] + times[samples / 2]) / 2;
                        let p95 = times[(samples * 95).div_ceil(100) - 1];
                        eprintln!(
                            "MCP query={query} limit={limit} cold={cold} p50_us={} p95_us={}",
                            p50.as_micros(),
                            p95.as_micros()
                        );
                    }
                }
            }
        }
        let link = apps.join("dt01.lnk");
        assert_eq!(proxy.search("dt01", 1).await.0.len(), 1);
        shortcut(&link, &exe, "changed");
        assert!(proxy.search("dt01", 1).await.0.is_empty());
        shortcut(&link, &apps.join("dt00.exe"), "");
        assert!(proxy.search("dt01", 1).await.0.is_empty());
        shortcut(&link, &exe, "");
        assert_eq!(proxy.search("dt01", 1).await.0.len(), 1);
        fs::remove_file(link).unwrap();
        assert!(proxy.search("dt01", 1).await.0.is_empty());
        stop(proxy, child, host).await;
    }
}
