use clap::{Parser, Subcommand};
use dotools_core::{AppService, ipc::serve_local_ipc};
use dotools_mcp::{AutoWakeConfig, HostClient, run_stdio_server};
use dotools_platform::{SingleInstanceLock, default_data_dir, transport::LocalIpcListener};
use dotools_protocol::IpcCommand;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "dotools",
    version,
    about = "DoTools — Pure-Rust GPUI native launcher, local automation engine, and authoritative MCP host"
)]
struct Cli {
    /// Override per-user local data directory (also honors DOTOOLS_DATA_DIR).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    /// Start host in Safe Mode (disables all third-party plugins & startup workflows).
    #[arg(long)]
    safe_mode: bool,

    /// Start native GUI host hidden in the system tray (used by MCP auto-wake so Approval UI stays reachable).
    #[arg(long)]
    hidden: bool,

    /// Run authoritative host daemon without opening a GPUI window (for headless/CI/server use).
    #[arg(long)]
    headless: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the local MCP stdio proxy (forwards strictly over verified local IPC to the single host).
    Mcp {
        /// Stable client label configured by the caller (e.g. "codex", "claude-desktop", "cursor").
        #[arg(long, default_value = "mcp-stdio-client")]
        client_name: String,

        /// Automatically launch the local host if not already running (uses hidden GUI tray host by default).
        #[arg(long)]
        auto_wake: bool,

        /// When combined with `--auto-wake`, launch `--headless` instead of hidden GUI host.
        #[arg(long)]
        auto_wake_headless: bool,
    },
    /// Developer CLI for initializing, validating, hot-reloading, and packing plugins.
    #[command(subcommand)]
    Plugin(dotools_cli::PluginCommand),
    /// Print redacted host diagnostics as JSON.
    Diag,
}

fn init_stderr_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

fn resolve_data_dir(cli_dir: Option<PathBuf>) -> PathBuf {
    cli_dir
        .or_else(|| std::env::var_os("DOTOOLS_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(default_data_dir)
}

fn build_auto_wake(enabled: bool, headless: bool, data_dir: &Path) -> AutoWakeConfig {
    if !enabled {
        return AutoWakeConfig::Disabled;
    }
    let Ok(exe) = std::env::current_exe() else {
        return AutoWakeConfig::Disabled;
    };
    let mode_flag = if headless { "--headless" } else { "--hidden" };
    AutoWakeConfig::Enabled {
        binary: exe,
        args: vec![
            mode_flag.into(),
            "--data-dir".into(),
            data_dir.to_path_buf().into_os_string(),
        ],
        timeout: Duration::from_secs(10),
        poll_interval: Duration::from_millis(80),
    }
}

fn main() -> ExitCode {
    init_stderr_logging();
    let cli = Cli::parse();
    let data_dir = resolve_data_dir(cli.data_dir);

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to start async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    match cli.command {
        Some(Command::Mcp {
            client_name,
            auto_wake,
            auto_wake_headless,
        }) => {
            let wake = build_auto_wake(auto_wake, auto_wake_headless, &data_dir);
            let host = HostClient::new(&data_dir, client_name, wake);
            match rt.block_on(run_stdio_server(host)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("MCP server error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Plugin(cmd)) => {
            let host = HostClient::new(&data_dir, "dotools-cli", AutoWakeConfig::Disabled);
            match rt.block_on(dotools_cli::run_plugin_command(cmd, host.sender())) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Some(Command::Diag) => {
            let host = HostClient::new(&data_dir, "dotools-diag", AutoWakeConfig::Disabled);
            let result = rt.block_on(host.command(IpcCommand::GetDiagnostics));
            match result {
                Ok(payload) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Diagnostics error (is DoTools host running?): {e}");
                    ExitCode::FAILURE
                }
            }
        }
        None => run_host(rt, data_dir, cli.safe_mode, cli.headless, cli.hidden),
    }
}

fn run_host(
    rt: tokio::runtime::Runtime,
    data_dir: PathBuf,
    safe_mode: bool,
    headless: bool,
    start_hidden: bool,
) -> ExitCode {
    let _instance_lock = match SingleInstanceLock::try_acquire(&data_dir) {
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("DoTools host already running or lock failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    let service: Arc<AppService> = match AppService::open_default(&data_dir, safe_mode) {
        Ok(svc) => svc,
        Err(e) => {
            eprintln!("Failed to initialize DoTools host: {e}");
            return ExitCode::FAILURE;
        }
    };

    // P1-09: Bind local IPC listener BEFORE starting background workers so failed bind exits cleanly.
    let listener = match rt.block_on(async { LocalIpcListener::bind(&data_dir) }) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to bind local IPC listener: {e}");
            return ExitCode::FAILURE;
        }
    };

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    // Supervised IPC server
    let ipc_task = {
        let svc = service.clone();
        let mut rx = shutdown_rx.clone();
        rt.spawn(async move {
            tokio::select! {
                res = serve_local_ipc(svc, listener) => {
                    if let Err(e) = res {
                        tracing::error!("local IPC server exited with error: {e}");
                    }
                }
                _ = rx.changed() => {}
            }
        })
    };

    // Background OS application + common user directory Tier-1 indexing (never blocks startup/UI)
    let index_task = {
        let svc = service.clone();
        rt.spawn_blocking(move || {
            if let Err(e) = svc.scan_os_apps() {
                tracing::warn!("OS app scan failed: {e}");
            }
            if let Some(desktop) = dirs::desktop_dir()
                && desktop.is_dir()
                && let Err(e) = svc.scan_user_directory(&desktop)
            {
                tracing::warn!("Desktop file scan failed: {e}");
            }
        })
    };

    // Supervised reminder reconciliation, clipboard poll & periodic retention sweep loop
    let bg_task = {
        let svc = service.clone();
        rt.spawn(async move {
            let mut rem_tick = tokio::time::interval(Duration::from_secs(5));
            let mut cb_tick = tokio::time::interval(Duration::from_millis(1500));
            let mut prune_tick = tokio::time::interval(Duration::from_secs(300));
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = rem_tick.tick() => {
                        if let Err(e) = svc.reminders.reconcile_due(chrono::Utc::now()).await {
                            tracing::warn!("reminder reconcile error: {e}");
                        }
                    }
                    _ = cb_tick.tick() => {
                        if let Err(e) = svc.poll_clipboard_once() {
                            tracing::warn!("clipboard poll error: {e}");
                        }
                    }
                    _ = prune_tick.tick() => {
                        if let Err(e) = svc.prune_expired_clipboard_now() {
                            tracing::warn!("clipboard retention sweep error: {e}");
                        }
                    }
                }
            }
        })
    };

    let exit_code = if headless {
        tracing::info!(
            "DoTools headless host running (data_dir={})",
            data_dir.display()
        );
        let _ = rt.block_on(tokio::signal::ctrl_c());
        ExitCode::SUCCESS
    } else {
        let handle = rt.handle().clone();
        match dotools_ui::run_gui(service, handle, start_hidden) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("GPUI launcher exited with error: {e}");
                ExitCode::FAILURE
            }
        }
    };

    // P1-09: Gracefully stop background workers & IPC before releasing SingleInstanceLock
    let _ = shutdown_tx.send(true);
    rt.block_on(async {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            let _ = ipc_task.await;
            let _ = bg_task.await;
            let _ = index_task.await;
        })
        .await;
    });

    exit_code
}
