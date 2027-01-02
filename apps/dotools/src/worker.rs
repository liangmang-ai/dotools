use dotools_plugin::quickjs_worker::{TIME_LIMIT, run_once};
use std::{
    io,
    process::{self, ExitCode},
    thread,
    time::{Duration, Instant},
};

/// Isolated L2 QuickJS plugin worker subprocess (`dotools-plugin-worker`).
/// The entire one-shot worker, including input and output, shares a wall deadline.
/// A watchdog expiry means exit status 124 and no guaranteed response frame.
fn main() -> ExitCode {
    // Native QuickJS functions and blocking pipe operations cannot be interrupted
    // by the bytecode callback. Keep this process-wide limit out of the library.
    // Leave the interrupt handler time to unwind QuickJS and flush its
    // structured timeout response before terminating a stuck native call.
    let deadline = Instant::now() + TIME_LIMIT + Duration::from_millis(500);
    if thread::Builder::new()
        .name("worker-deadline".into())
        .spawn(move || {
            thread::sleep(deadline.saturating_duration_since(Instant::now()));
            process::exit(124);
        })
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    match run_once(stdin.lock(), stdout.lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dotools-plugin-worker error: {e}");
            ExitCode::FAILURE
        }
    }
}
