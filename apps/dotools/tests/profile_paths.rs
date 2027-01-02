use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

fn command(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dotools"));
    cmd.current_dir(cwd)
        .kill_on_drop(true)
        .env_remove("DOTOOLS_DATA_DIR")
        .env("HOME", cwd)
        .env("USERPROFILE", cwd);
    cmd
}

async fn verify_host(mut host: Command, mut client: Command) {
    let mut host = host
        .args(["--headless", "--no-index", "--exit-on-stdin-close"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    client.arg("diag");
    timeout(Duration::from_secs(15), async {
        loop {
            assert!(
                host.try_wait().unwrap().is_none(),
                "host exited before serving diagnostics"
            );
            let result = client.output().await.unwrap();
            if result.status.success() {
                let response: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(response["report"]["ipc_online"], true);
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("client failed to locate profile");
    drop(host.stdin.take());
    assert!(
        timeout(Duration::from_secs(5), host.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn relative_host_and_absolute_client_share_the_same_database_both_ways() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path();
    let profile = cwd.join("profile");
    let mut relative = command(cwd);
    relative.arg("--data-dir").arg("./profile");
    let mut absolute = command(cwd);
    absolute.env("DOTOOLS_DATA_DIR", &profile);
    verify_host(relative, absolute).await;
    assert!(profile.join("data.db").is_file());
    let mut absolute = command(cwd);
    absolute.arg("--data-dir").arg(&profile);
    let mut relative = command(cwd);
    relative.env("DOTOOLS_DATA_DIR", "./profile");
    verify_host(absolute, relative).await;
    assert!(!cwd.join("data.db").exists());
}

#[tokio::test]
async fn blank_environment_produces_no_profile_override_or_working_directory_data() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path();
    for blank in ["", "  "] {
        // Windows resolves Known Folders outside an overridden USERPROFILE.
        // Exercise the real CLI without opening the user's default database.
        let snippet = command(cwd)
            .env("DOTOOLS_DATA_DIR", blank)
            .args(["mcp", "snippet", "--target", "codex"])
            .output()
            .await
            .unwrap();
        assert!(snippet.status.success());
        let text = String::from_utf8(snippet.stdout).unwrap();
        assert!(
            text.contains("--client-name") && !text.contains("--data-dir"),
            "{text}"
        );

        #[cfg(unix)]
        {
            let mut host = command(cwd);
            host.env("DOTOOLS_DATA_DIR", blank);
            let mut client = command(cwd);
            client.arg("--data-dir").arg(cwd.join(".dotools"));
            verify_host(host, client).await;
            assert!(cwd.join(".dotools/data.db").is_file());
        }
        for name in ["run", "store", "backups", "data.db"] {
            assert!(
                !cwd.join(name).exists(),
                "created {name} in the working directory"
            );
        }
    }
}
