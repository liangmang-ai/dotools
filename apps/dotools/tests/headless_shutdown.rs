#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio::process::Command;

#[tokio::test]
async fn sigterm_releases_the_socket_and_host_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = tmp.path().join("long-profile".repeat(10));
    // Like a GUI host and a separately launched CLI, use different short,
    // private runtime bases even when macOS TMPDIR itself is very long.
    let host_runtime = tempfile::tempdir_in("/tmp").unwrap();
    let client_runtime = tempfile::tempdir_in("/tmp").unwrap();
    for dir in [&host_runtime, &client_runtime] {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let link = profile.join("run/host.sock");
    std::fs::create_dir_all(profile.join("run")).unwrap();
    std::os::unix::fs::symlink(host_runtime.path().join("stale.sock"), &link).unwrap();
    let command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_dotools"));
        c.arg("--data-dir").arg(&profile).kill_on_drop(true);
        c
    };
    for _ in 0..2 {
        let mut child = command()
            .env("XDG_RUNTIME_DIR", host_runtime.path())
            .args(["--headless", "--no-index"])
            .spawn()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                assert!(child.try_wait().unwrap().is_none());
                if command()
                    .env("XDG_RUNTIME_DIR", client_runtime.path())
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
        assert!(socket.starts_with(host_runtime.path()));
        assert_eq!(std::fs::read_link(&link).unwrap(), socket);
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
        assert!(!link.is_symlink());
        dotools_platform::SingleInstanceLock::try_acquire(&profile).unwrap();
    }
}
