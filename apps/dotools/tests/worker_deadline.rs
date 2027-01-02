use dotools_plugin::quickjs_worker::TIME_LIMIT;
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

fn worker() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dotools-plugin-worker"));
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

#[tokio::test]
async fn worker_exits_even_without_quickjs_interrupts() {
    // Holding the pipe open without sending a line blocks in native read().
    // The worker must still exit, independently of any bytecode interrupts.
    let mut child = worker().spawn().unwrap();
    let _open_pipe = child.stdin.take().unwrap();
    let status = timeout(TIME_LIMIT + Duration::from_secs(2), child.wait()).await;
    let Ok(status) = status else {
        child.kill().await.unwrap();
        panic!("parent deadline expired before the worker watchdog");
    };
    assert_eq!(status.unwrap().code(), Some(124));
}

#[tokio::test]
async fn normal_frame_completes_before_watchdog() {
    let mut child = worker().spawn().unwrap();
    let request = serde_json::json!({
        "jsonrpc":"2.0", "id":"1", "method":"render",
        "params":{"source": "function main(){return {view:'detail',title:'ok',body:'done'}}"}
    });
    let output = timeout(TIME_LIMIT + Duration::from_secs(1), async {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        drop(stdin);
        child.wait_with_output().await.unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success());
    let frame: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(frame["result"]["body"], "done");
}
