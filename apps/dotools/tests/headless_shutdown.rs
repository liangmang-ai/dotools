#![cfg(unix)]

use std::time::Duration;
use tokio::process::Command;

#[tokio::test]
async fn sigterm_releases_the_socket_and_host_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = tmp.path().join("long-profile".repeat(10));
    let command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_dotools"));
        c.arg("--data-dir").arg(&profile).kill_on_drop(true);
        c
    };
    for _ in 0..2 {
        let mut child = command()
            .args(["--headless", "--no-index"])
            .spawn()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                assert!(child.try_wait().unwrap().is_none());
                if command()
                    .arg("diag")
                    .output()
                    .await
                    .unwrap()
                    .status
                    .success()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        let socket =
            dotools_platform::ipc_socket_path(&dotools_platform::normalize_path_absolute(&profile));
        assert!(socket.exists());
        let status = Command::new("kill")
            .arg("-TERM")
            .arg(child.id().unwrap().to_string())
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let exit = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(exit.success(), "{exit}");
        assert!(!socket.exists());
        dotools_platform::SingleInstanceLock::try_acquire(&profile).unwrap();
    }
}
