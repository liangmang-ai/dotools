use std::io;
use std::process::ExitCode;

/// Isolated L2 QuickJS plugin worker subprocess (`dotools-plugin-worker`).
/// Reads a single JSON request line from stdin, executes JS under strict 32 MiB / 3s limits,
/// writes a single JSON `ViewSpec` response line to stdout, and exits.
fn main() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    match dotools_plugin::quickjs_worker::run_once(stdin.lock(), stdout.lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dotools-plugin-worker error: {e}");
            ExitCode::FAILURE
        }
    }
}
