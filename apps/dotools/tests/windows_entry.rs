#![cfg(windows)]

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    process::{Command, Stdio},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const EXE: &str = env!("CARGO_BIN_EXE_dotools");

#[test]
fn launcher_pe_uses_the_windows_gui_subsystem() {
    let mut exe = File::open(EXE).unwrap();
    let mut bytes = [0; 4];
    exe.seek(SeekFrom::Start(0x3c)).unwrap();
    exe.read_exact(&mut bytes).unwrap();
    let pe_offset = u64::from(u32::from_le_bytes(bytes));
    exe.seek(SeekFrom::Start(pe_offset)).unwrap();
    exe.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"PE\0\0");
    // The optional header follows the signature and 20-byte COFF file header.
    // Subsystem is at offset 68 in both PE32 and PE32+.
    exe.seek(SeekFrom::Start(pe_offset + 4 + 20 + 68)).unwrap();
    let mut subsystem = [0; 2];
    exe.read_exact(&mut subsystem).unwrap();
    assert_eq!(u16::from_le_bytes(subsystem), 2);
}

#[test]
fn cli_preserves_redirected_output_and_exit_status() {
    let help = Command::new(EXE).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("plugin"));
    let bad = Command::new(EXE).arg("--invalid-option").output().unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("--invalid-option"));
}

#[tokio::test]
async fn mcp_preserves_redirected_stdin_and_stdout() {
    let mut child = tokio::process::Command::new(EXE)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let initialize = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" }
        }
    });
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        input
            .write_all(format!("{initialize}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        output.read_line(&mut line).await.unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], 1);
        assert_eq!(response["result"]["serverInfo"]["name"], "dotools");
        input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        drop(input);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .unwrap();
}
