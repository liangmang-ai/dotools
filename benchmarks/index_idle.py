"""Sample Windows process read counters for isolated headless DoTools hosts.

Run after cargo build --locked -p dotools --bin dotools. A debug build with
RUST_LOG=dotools_index=debug also emits aggregate-only refresh counts.
No GUI, existing profiles, external monitoring tools or network are required.
"""

import argparse
from contextlib import ExitStack
import ctypes
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


if __package__:
    from .benchmark import WindowsProcesses, bind
else:
    from benchmark import WindowsProcesses, bind


class IoCounters(ctypes.Structure):
    _fields_ = [(field, ctypes.c_ulonglong) for field in (
        "read_operations", "write_operations", "other_operations",
        "read_bytes", "write_bytes", "other_bytes",
    )]


def read_bytes(child, api, read_io):
    if child.poll() is not None:
        raise RuntimeError(f"test host exited early with code {child.returncode}")
    handle = api.open(0x1000, False, child.pid)  # limited query rights
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        counters = IoCounters()
        if not read_io(handle, ctypes.byref(counters)):
            raise ctypes.WinError(ctypes.get_last_error())
        return counters.read_bytes
    finally:
        api.close(handle)


def stop(child, mode):
    child.stdin.close()
    child.stdin = None
    try:
        _, log = child.communicate(timeout=10)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
        raise RuntimeError(f"{mode} test host did not shut down") from None
    for event in refreshes(log):
        print(f"# {mode} {event}")
    if child.returncode:
        raise RuntimeError(f"{mode} test host exited with {child.returncode}")


def refreshes(log):
    # Keep only the numeric fields and known event names, never a log line.
    for line in log.decode(errors="replace").splitlines():
        line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        if "dotools_index" not in line:
            continue
        event = re.search(r"\b(apps|files)\b", line)
        values = dict(re.findall(r"\b(scanned|changed|elapsed_us|discovery_us)=(\d+)", line))
        if event and {"scanned", "changed", "elapsed_us"} <= values.keys():
            discovery = f" discovery_us={values['discovery_us']}" if "discovery_us" in values else ""
            yield (f"{event.group()} scanned={values['scanned']} "
                   f"changed={values['changed']} elapsed_us={values['elapsed_us']}{discovery}")


def measure(binary, seconds):
    api = WindowsProcesses()
    read_io = bind(ctypes.WinDLL("kernel32", use_last_error=True),
                   "GetProcessIoCounters", ctypes.c_int32,
                   ctypes.c_void_p, ctypes.POINTER(IoCounters))
    with tempfile.TemporaryDirectory(prefix="dotools-idle-") as directory, ExitStack() as cleanup:
        children = []
        for mode, flags in [("default", []), ("no-index", ["--no-index"])]:
            child = subprocess.Popen(
                [str(binary), "--headless", "--exit-on-stdin-close",
                 "--data-dir", str(Path(directory) / mode), *flags],
                env=dict(os.environ, RUST_LOG="dotools_index=debug"),
                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            cleanup.callback(stop, child, mode)
            children.append(child)

        print("elapsed_seconds,default_read_bytes,no_index_read_bytes", flush=True)
        start = time.monotonic()
        for tick in range(0, seconds + 1, 2):
            time.sleep(max(0, start + tick - time.monotonic()))
            values = [read_bytes(child, api, read_io) for child in children]
            print(f"{time.monotonic() - start:.3f}", *values, sep=",", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, nargs="?", default=Path("target/debug/dotools.exe"))
    parser.add_argument("--seconds", type=int, default=360)
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("Windows is required")
    if args.seconds < 2 or args.seconds % 2:
        parser.error("--seconds must be an even integer of at least 2")
    measure(args.binary.resolve(strict=True), args.seconds)
