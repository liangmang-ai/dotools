#![cfg_attr(windows, windows_subsystem = "windows")]

mod shutdown;

use clap::{Parser, Subcommand, ValueEnum};
use dotools_core::{AppService, ipc::supervise_local_ipc};
use dotools_mcp::{AutoWakeConfig, HostClient, run_stdio_server};
use dotools_platform::{
    McpClientTarget, McpRemovalOptions, SingleInstanceLock, default_data_dir, detect_all_clients,
    install_client_config, normalize_path_absolute, render_snippet,
    resolve_custom_profile_data_dir, resolve_dotools_binary, transport::LocalIpcListener,
    uninstall_client_config_with_options,
};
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

    /// Start native GUI host hidden in the system tray (used by MCP auto-wake).
    #[arg(long)]
    hidden: bool,

    /// Run authoritative host daemon without opening a GPUI window (for headless/CI/server use).
    #[arg(long)]
    headless: bool,

    /// Skip application discovery and file indexing, including the system desktop.
    #[arg(long, conflicts_with = "index_dirs")]
    no_index: bool,

    /// Stop a supervised headless host cleanly when its parent's input pipe closes.
    #[arg(long, requires = "headless")]
    exit_on_stdin_close: bool,

    /// Index this directory in addition to the desktop. Repeat for multiple directories.
    #[arg(long = "index-dir", value_name = "PATH")]
    index_dirs: Vec<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum McpTargetArg {
    Codex,
    ClaudeDesktop,
    Cursor,
    ClaudeCode,
}

impl From<McpTargetArg> for McpClientTarget {
    fn from(value: McpTargetArg) -> Self {
        match value {
            McpTargetArg::Codex => Self::Codex,
            McpTargetArg::ClaudeDesktop => Self::ClaudeDesktop,
            McpTargetArg::Cursor => Self::Cursor,
            McpTargetArg::ClaudeCode => Self::ClaudeCode,
        }
    }
}

#[derive(Debug, Subcommand)]
enum McpAction {
    /// Automatically configure DoTools MCP in Codex, Claude Desktop, Cursor, or Claude Code.
    Install {
        /// Target AI client to configure.
        #[arg(long, value_enum)]
        target: McpTargetArg,

        /// Preview changes without writing to disk.
        #[arg(long)]
        dry_run: bool,

        /// Remove only the `dotools` MCP entry from the target client config.
        #[arg(long)]
        uninstall: bool,

        /// Also remove verified, unmodified DoTools backups for this client.
        #[arg(long, requires = "uninstall")]
        delete_backups: bool,

        /// Delete this connection's OS credential instead of remembering its identity.
        #[arg(long, requires = "uninstall")]
        forget_identity: bool,
    },
    /// Show detected AI clients, their config paths, and current DoTools MCP installation status.
    Status,
    /// Print the copy-ready TOML/JSON snippet for a specific AI client.
    Snippet {
        /// Target AI client.
        #[arg(long, value_enum)]
        target: McpTargetArg,
    },
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the local MCP stdio proxy, or manage one-click AI client integration (`install`, `status`, `snippet`).
    Mcp {
        #[command(subcommand)]
        action: Option<McpAction>,

        /// Stable client label configured by the caller (e.g. "codex", "claude-desktop", "cursor").
        #[arg(long, default_value = "mcp-stdio-client")]
        client_name: String,

        /// Random slot in the OS credential store, created by MCP installation.
        #[arg(long)]
        identity_slot: Option<String>,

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
    Diag {
        /// Return this client's recent runs and audit events instead of health.
        #[arg(long)]
        activity: bool,
        /// Include retained revisions and filter activity by this plugin.
        #[arg(long)]
        plugin_id: Option<String>,
        /// Use an existing client configuration to inspect its scoped history.
        #[arg(long, requires = "identity_slot")]
        client_name: Option<String>,
        #[arg(long, requires = "client_name")]
        identity_slot: Option<String>,
    },
}

fn init_stderr_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

#[test]
fn backup_deletion_requires_explicit_client_removal() {
    let args = [
        "dotools",
        "mcp",
        "install",
        "--target",
        "codex",
        "--delete-backups",
    ];
    let mut forget = args;
    forget[5] = "--forget-identity";
    assert!(Cli::try_parse_from(forget).is_err());
    assert!(Cli::try_parse_from(forget.into_iter().chain(["--uninstall"])).is_ok());
    assert!(Cli::try_parse_from(args).is_err());
    assert!(Cli::try_parse_from(args.into_iter().chain(["--uninstall", "--dry-run"])).is_ok());
}

#[test]
fn accepts_multiple_index_directories_for_the_host() {
    let cli = Cli::try_parse_from([
        "dotools",
        "--headless",
        "--index-dir",
        "documents",
        "--index-dir",
        "project files",
    ])
    .unwrap();
    assert_eq!(
        cli.index_dirs,
        [PathBuf::from("documents"), PathBuf::from("project files")]
    );
}

#[test]
fn supervised_host_options_are_opt_in() {
    let defaults = Cli::try_parse_from(["dotools", "--headless"]).unwrap();
    assert!(!defaults.no_index && !defaults.exit_on_stdin_close);
    assert!(Cli::try_parse_from(["dotools", "--exit-on-stdin-close"]).is_err());
    assert!(Cli::try_parse_from(["dotools", "--no-index", "--index-dir", "."]).is_err());
    let cli = Cli::try_parse_from([
        "dotools",
        "--headless",
        "--no-index",
        "--exit-on-stdin-close",
    ])
    .unwrap();
    assert!(cli.no_index && cli.exit_on_stdin_close);
}

fn resolve_data_dir(cli_dir: Option<PathBuf>) -> PathBuf {
    let raw = cli_dir.unwrap_or_else(default_data_dir);
    normalize_path_absolute(&raw)
}

#[test]
fn empty_profile_env_never_selects_the_working_directory() {
    // Test each environment in its own process without mutating other tests.
    if std::env::var_os("DOTOOLS_TEST_EMPTY_PROFILE").is_some() {
        assert_eq!(
            resolve_data_dir(None),
            normalize_path_absolute(&dotools_platform::unconfigured_default_data_dir())
        );
        return;
    }
    for value in ["", "  \t"] {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "empty_profile_env_never_selects_the_working_directory"
                ])
                .env("DOTOOLS_TEST_EMPTY_PROFILE", "1")
                .env("DOTOOLS_DATA_DIR", value)
                .status()
                .unwrap()
                .success()
        );
    }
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

#[cfg(windows)]
fn attach_cli_console() {
    use windows_sys::Win32::System::{
        Console::{ATTACH_PARENT_PROCESS, AttachConsole},
        Threading::{GetStartupInfoW, STARTF_USESTDHANDLES, STARTUPINFOW},
    };
    let mut startup = STARTUPINFOW::default();
    // SAFETY: the output buffer is a writable STARTUPINFOW with the expected layout.
    unsafe { GetStartupInfoW(&mut startup) };
    if startup.dwFlags & STARTF_USESTDHANDLES == 0 {
        // SAFETY: use only the calling shell's existing console. An MCP client
        // with inherited pipes or a detached host with null handles skips this.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn main() -> ExitCode {
    let parsed = Cli::try_parse();
    #[cfg(windows)]
    if !matches!(
        &parsed,
        Ok(Cli {
            headless: false,
            command: None,
            ..
        })
    ) {
        attach_cli_console();
    }
    init_stderr_logging();
    let cli = parsed.unwrap_or_else(|err| err.exit());
    if cli.command.is_none() {
        dotools_ui::startup::initialize(None);
    }
    let data_dir = resolve_data_dir(cli.data_dir);

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            return startup_failure(
                cli.command.is_none() && !cli.headless && !cli.hidden,
                dotools_ui::startup::runtime(e),
            );
        }
    };

    match cli.command {
        Some(Command::Mcp {
            action: Some(mcp_action),
            ..
        }) => {
            let binary = match resolve_dotools_binary() {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("Error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let custom_data_dir = resolve_custom_profile_data_dir(&data_dir);
            let custom_data_dir_ref = custom_data_dir.as_deref();
            match mcp_action {
                McpAction::Install {
                    target,
                    dry_run,
                    uninstall,
                    delete_backups,
                    forget_identity,
                } => {
                    let res = if uninstall {
                        uninstall_client_config_with_options(
                            target.into(),
                            &binary,
                            custom_data_dir_ref,
                            dry_run,
                            McpRemovalOptions {
                                delete_backups,
                                forget_identity,
                            },
                        )
                    } else {
                        install_client_config(target.into(), &binary, custom_data_dir_ref, dry_run)
                    };
                    match res {
                        Ok(outcome) => {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&outcome).unwrap_or_default()
                            );
                            ExitCode::SUCCESS
                        }
                        Err(e) => {
                            eprintln!("MCP install error: {e}");
                            ExitCode::FAILURE
                        }
                    }
                }
                McpAction::Status => {
                    let statuses = detect_all_clients(&binary, custom_data_dir_ref);
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&statuses).unwrap_or_default()
                    );
                    ExitCode::SUCCESS
                }
                McpAction::Snippet { target } => {
                    println!(
                        "{}",
                        render_snippet(target.into(), &binary, custom_data_dir_ref)
                    );
                    ExitCode::SUCCESS
                }
            }
        }
        Some(Command::Mcp {
            action: None,
            client_name,
            identity_slot,
            auto_wake,
            auto_wake_headless,
        }) => {
            let wake = build_auto_wake(auto_wake, auto_wake_headless, &data_dir);
            let mut host = HostClient::new(&data_dir, client_name, wake);
            if let Some(slot) = identity_slot
                && let Err(error) = host.use_identity_slot(&slot)
            {
                eprintln!("MCP identity error: {error}");
                return ExitCode::FAILURE;
            }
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
        Some(Command::Diag {
            activity,
            plugin_id,
            client_name,
            identity_slot,
        }) => {
            let mut host = HostClient::new(
                &data_dir,
                client_name.as_deref().unwrap_or("dotools-diag"),
                AutoWakeConfig::Disabled,
            );
            let command = if activity || plugin_id.is_some() {
                IpcCommand::GetActivity { plugin_id }
            } else {
                IpcCommand::GetDiagnostics
            };
            let result = identity_slot
                .as_deref()
                .map(|id| host.use_identity_slot(id))
                .transpose()
                .and_then(|_| rt.block_on(host.command(command)));
            match result {
                Ok(payload) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap_or_default()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    let mut data = serde_json::json!(e);
                    data["suggestion"] = serde_json::json!(e.recovery_hint());
                    eprintln!("{data}");
                    ExitCode::FAILURE
                }
            }
        }
        None => run_host(
            rt,
            data_dir,
            cli.safe_mode,
            cli.headless,
            cli.hidden,
            (!cli.no_index).then_some(cli.index_dirs),
            cli.exit_on_stdin_close,
        ),
    }
}

fn startup_failure(show_dialog: bool, details: String) -> ExitCode {
    eprintln!("{details}");
    if show_dialog {
        dotools_platform::show_startup_error(dotools_ui::startup::title(), &details);
    }
    ExitCode::FAILURE
}

fn run_host(
    rt: tokio::runtime::Runtime,
    data_dir: PathBuf,
    safe_mode: bool,
    headless: bool,
    start_hidden: bool,
    index_dirs: Option<Vec<PathBuf>>,
    exit_on_stdin_close: bool,
) -> ExitCode {
    let interactive = !headless && !start_hidden;
    let failure = |details| startup_failure(interactive, details);
    let instance_lock = match SingleInstanceLock::try_acquire_or_running(&data_dir) {
        Ok(Some(lock)) => lock,
        Ok(None) if interactive => {
            return match rt.block_on(dotools_core::ipc::request_running_launcher(&data_dir)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => failure(dotools_ui::startup::reopen(e)),
            };
        }
        Ok(None) => return failure("DoTools host is already running".into()),
        Err(e) => {
            return failure(dotools_ui::startup::lock(&data_dir, e));
        }
    };

    let service: Arc<AppService> = match AppService::open_default(&data_dir, safe_mode) {
        Ok(svc) => svc,
        Err(e) => {
            return failure(dotools_ui::startup::profile(&data_dir, e));
        }
    };

    if !headless {
        dotools_ui::startup::initialize(Some(&service));
    }
    let launcher_requests = (!headless).then(|| service.subscribe_launcher_requests());

    // Bind local IPC listener BEFORE starting background workers so failed bind exits cleanly.
    let listener = match rt.block_on(LocalIpcListener::bind_for_startup(&data_dir)) {
        Ok(l) => l,
        Err(e) => return failure(dotools_ui::startup::ipc(e)),
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Supervised IPC server
    let ipc_task = {
        let svc = service.clone();
        let mut rx = shutdown_rx.clone();
        rt.spawn(async move {
            tokio::select! {
                _ = supervise_local_ipc(svc, listener) => {}
                _ = rx.changed() => {}
            }
        })
    };

    // Background OS application + common user directory Tier-1 indexing (never blocks startup/UI)
    let index_task = index_dirs.map(|mut index_dirs| {
        let svc = service.clone();
        let rx = shutdown_rx.clone();
        if let Some(desktop) = dirs::desktop_dir() {
            index_dirs.insert(0, desktop);
        }
        rt.spawn_blocking(move || svc.monitor_indexes(index_dirs, rx))
    });

    // Clipboard access can block on another app. Never delay reminder delivery.
    let clipboard_task = rt.spawn(service.clone().monitor_clipboard(shutdown_rx.clone()));
    let retention_task = rt.spawn(service.clone().maintain_history(shutdown_rx.clone()));
    let bg_task = rt.spawn(service.clone().monitor_reminders(shutdown_rx));

    let handle = rt.handle().clone();
    let finish = move || {
        // Stop IPC and background workers before releasing the profile lock.
        let _ = shutdown_tx.send(true);
        shutdown::drain(rt, Duration::from_secs(2), async {
            let index = async {
                if let Some(task) = index_task {
                    let _ = task.await;
                }
            };
            let _ = tokio::join!(ipc_task, bg_task, clipboard_task, retention_task, index);
        });
        drop(instance_lock);
    };
    if let Some(requests) = launcher_requests {
        match dotools_ui::run_gui(
            service,
            handle,
            start_hidden,
            requests,
            finish,
            move |error| {
                let _ = startup_failure(interactive, dotools_ui::startup::window(error));
            },
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        }
    } else {
        tracing::info!(
            "DoTools headless host running (data_dir={})",
            data_dir.display()
        );
        let exit_code = match handle.block_on(shutdown::wait_for_request(exit_on_stdin_close)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("headless shutdown signal failed: {error}");
                ExitCode::FAILURE
            }
        };
        finish();
        exit_code
    }
}
