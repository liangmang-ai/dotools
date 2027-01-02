#!/usr/bin/env python3
"""Benchmark a fresh release host and optionally compare running application trees.

GUI runs start hidden and wait for the 30-second cache trim. Comparison apps are
observed only. All sizes are MiB, and incomplete or inapplicable totals are null.
"""
import argparse
import ctypes as ct
import json
import math
import os
import platform
import queue
import stat
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections import defaultdict
from contextlib import ExitStack, contextmanager
from pathlib import Path
from typing import NamedTuple, Optional

REPO_ROOT = Path(__file__).resolve().parent.parent
RELEASE = Path(os.environ.get("CARGO_TARGET_DIR", REPO_ROOT / "target")).resolve() / "release"
EXE_EXT = ".exe" if os.name == "nt" else ""
BIN_MAIN = RELEASE / f"dotools{EXE_EXT}"
BIN_WORKER = RELEASE / f"dotools-plugin-worker{EXE_EXT}"
MIB = 1024 * 1024


class Process(NamedTuple):
    parent: int
    name: str
    path: Optional[Path] = None


class Sample(NamedTuple):
    path: Optional[Path]
    rss: Optional[int] = None
    footprint: Optional[int] = None
    private: Optional[int] = None


def bind(library, name, result, *args):
    function = getattr(library, name)
    function.restype = result
    function.argtypes = args
    return function


class MacProcesses:
    # sys/proc_info.h PROC_PIDT_SHORTBSDINFO and sys/resource.h RUSAGE_INFO_V0.
    class ShortInfo(ct.Structure):
        _fields_ = [
            ("pid", ct.c_uint32), ("ppid", ct.c_uint32), ("pgid", ct.c_uint32),
            ("status", ct.c_uint32), ("comm", ct.c_char * 16),
            ("flags_ids_reserved", ct.c_uint32 * 8),
        ]

    class Usage(ct.Structure):
        _fields_ = [
            ("uuid", ct.c_uint8 * 16), ("times_wakeups_pageins", ct.c_uint64 * 5),
            ("wired_size", ct.c_uint64), ("resident_size", ct.c_uint64),
            ("phys_footprint", ct.c_uint64), ("start_exit", ct.c_uint64 * 2),
        ]

    def __init__(self):
        lib = ct.CDLL("/usr/lib/libproc.dylib", use_errno=True)
        self.list_pids = bind(lib, "proc_listallpids", ct.c_int, ct.c_void_p, ct.c_int)
        self.info = bind(lib, "proc_pidinfo", ct.c_int, ct.c_int, ct.c_int, ct.c_uint64,
                         ct.c_void_p, ct.c_int)
        self.path = bind(lib, "proc_pidpath", ct.c_int, ct.c_int, ct.c_void_p, ct.c_uint32)
        self.usage = bind(lib, "proc_pid_rusage", ct.c_int, ct.c_int, ct.c_int, ct.c_void_p)

    def snapshot(self):
        capacity = self.list_pids(None, 0) + 128
        while True:
            pids = (ct.c_int * capacity)()
            count = self.list_pids(pids, ct.sizeof(pids))
            if count <= 0:
                raise OSError(ct.get_errno(), "proc_listallpids failed")
            if count < capacity:
                break
            capacity *= 2
        processes = {}
        for pid in pids[:count]:
            info = self.ShortInfo()
            if pid <= 0 or self.info(pid, 13, 0, ct.byref(info), ct.sizeof(info)) != ct.sizeof(info):
                continue
            buf = ct.create_string_buffer(4096)
            path = Path(os.fsdecode(buf.value)) if self.path(pid, buf, len(buf)) > 0 else None
            # The executable path preserves spaces and names longer than pbsi_comm.
            processes[pid] = Process(info.ppid, path.name if path else os.fsdecode(info.comm), path)
        return processes

    def sample(self, pid, process):
        usage = self.Usage()
        if self.usage(pid, 0, ct.byref(usage)) != 0:
            return Sample(process.path)
        return Sample(process.path, usage.resident_size, usage.phys_footprint)


class WindowsProcesses:
    # Explicit pointer-sized fields keep the layout correct on both Win32 and Win64.
    class ProcessEntry32W(ct.Structure):
        _fields_ = [
            ("dwSize", ct.c_uint32), ("cntUsage", ct.c_uint32), ("th32ProcessID", ct.c_uint32),
            ("th32DefaultHeapID", ct.c_size_t), ("th32ModuleID", ct.c_uint32),
            ("cntThreads", ct.c_uint32), ("th32ParentProcessID", ct.c_uint32),
            ("pcPriClassBase", ct.c_int32), ("dwFlags", ct.c_uint32),
            ("szExeFile", ct.c_wchar * 260),
        ]

    class MemoryCountersEx(ct.Structure):
        _fields_ = [
            ("cb", ct.c_uint32), ("PageFaultCount", ct.c_uint32),
            ("PeakWorkingSetSize", ct.c_size_t), ("WorkingSetSize", ct.c_size_t),
            ("QuotaPeakPagedPoolUsage", ct.c_size_t), ("QuotaPagedPoolUsage", ct.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ct.c_size_t), ("QuotaNonPagedPoolUsage", ct.c_size_t),
            ("PagefileUsage", ct.c_size_t), ("PeakPagefileUsage", ct.c_size_t),
            ("PrivateUsage", ct.c_size_t),
        ]

    def __init__(self):
        kernel = ct.WinDLL("kernel32", use_last_error=True)
        psapi = ct.WinDLL("psapi", use_last_error=True)
        handle, dword, boolean = ct.c_void_p, ct.c_uint32, ct.c_int32
        entry = ct.POINTER(self.ProcessEntry32W)
        self.snapshot_handle = bind(kernel, "CreateToolhelp32Snapshot", handle, dword, dword)
        self.first = bind(kernel, "Process32FirstW", boolean, handle, entry)
        self.next = bind(kernel, "Process32NextW", boolean, handle, entry)
        self.open = bind(kernel, "OpenProcess", handle, dword, boolean, dword)
        self.close = bind(kernel, "CloseHandle", boolean, handle)
        self.image = bind(kernel, "QueryFullProcessImageNameW", boolean, handle, dword,
                          ct.POINTER(ct.c_wchar), ct.POINTER(dword))
        self.memory = bind(psapi, "GetProcessMemoryInfo", boolean, handle,
                           ct.POINTER(self.MemoryCountersEx), dword)

    def snapshot(self):
        handle = self.snapshot_handle(0x00000002, 0)  # TH32CS_SNAPPROCESS
        if handle == ct.c_void_p(-1).value:
            raise ct.WinError(ct.get_last_error())
        try:
            processes = {}
            entry = self.ProcessEntry32W()
            entry.dwSize = ct.sizeof(entry)
            ok = self.first(handle, ct.byref(entry))
            while ok:
                if entry.th32ProcessID:
                    processes[entry.th32ProcessID] = Process(entry.th32ParentProcessID, entry.szExeFile)
                ok = self.next(handle, ct.byref(entry))
            error = ct.get_last_error()
            if error != 18:  # ERROR_NO_MORE_FILES
                raise ct.WinError(error)
            return processes
        finally:
            self.close(handle)

    def sample(self, pid, process):
        handle = self.open(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            return Sample(None)
        try:
            buf = ct.create_unicode_buffer(32768)
            length = ct.c_uint32(len(buf))
            path = Path(buf.value) if self.image(handle, 0, buf, ct.byref(length)) else None
            counters = self.MemoryCountersEx()
            counters.cb = ct.sizeof(counters)
            if not self.memory(handle, ct.byref(counters), counters.cb):
                return Sample(path)
            return Sample(path, counters.WorkingSetSize, private=counters.PrivateUsage)
        finally:
            self.close(handle)


def app_name(name):
    return name.casefold().removesuffix(".exe").removesuffix(".app")


def tree_pids(processes, roots):
    """Include descendants of every matching process exactly once, regardless of name."""
    children = defaultdict(list)
    for pid, process in processes.items():
        children[process.parent].append(pid)
    pending, found = list(roots), set()
    while pending:
        pid = pending.pop()
        if pid not in found:
            found.add(pid)
            pending.extend(children[pid])
    return sorted(found)


def disk_root(path):
    # Count the outer app bundle once, even for nested Electron helper bundles.
    for parent in reversed(path.parents):
        if parent.suffix.casefold() == ".app":
            return parent
    # Avoid attributing a shared bin directory (or System32) to a single app.
    if path.suffix.casefold() == ".exe" and path.parent.name.casefold() == path.stem.casefold():
        return path.parent
    return path


def disk_mib(paths):
    if not paths or None in paths:
        return None
    total, seen = 0, set()
    pending = list({disk_root(path) for path in paths})
    try:
        while pending:
            path = pending.pop()
            info = path.lstat()
            key = (info.st_dev, info.st_ino) if info.st_ino else path
            if key in seen or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                continue
            seen.add(key)
            if stat.S_ISDIR(info.st_mode):
                pending.extend(path.iterdir())
            elif stat.S_ISREG(info.st_mode):
                total += info.st_size
    except OSError:
        return None
    return round(total / MIB, 2)


def summarize(api, processes, roots):
    pids = tree_pids(processes, roots)
    # A launched PID is known even if process enumeration lacks its metadata.
    samples = [api.sample(pid, processes.get(pid, Process(0, ""))) for pid in pids]

    def total(field):
        values = [getattr(sample, field) for sample in samples]
        return round(sum(values) / MIB, 2) if values and None not in values else None

    return {
        "process_count": len(pids),
        "memory_sample_count": sum(sample.rss is not None for sample in samples),
        "rss_mib": total("rss"),
        "working_set_mib": total("rss") if isinstance(api, WindowsProcesses) else None,
        "private_usage_mib": total("private"),
        "phys_footprint_mib": total("footprint"),
        "disk_size_mib": disk_mib([sample.path for sample in samples]),
    }


def compare_app(api, processes, name):
    roots = [pid for pid, proc in processes.items() if app_name(proc.name) == app_name(name)]
    return {"name": name, **summarize(api, processes, roots)}


def stop_process(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


def wait_ready(host, data_dir, started):
    deadline = started + 10
    while time.perf_counter() < deadline:
        if host.poll() is not None:
            raise RuntimeError(f"DoTools host exited before IPC was ready (exit {host.returncode})")
        probe = subprocess.run(
            [BIN_MAIN, "--data-dir", data_dir, "diag"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=max(0.1, deadline - time.perf_counter()),
        )
        if probe.returncode == 0:
            return round((time.perf_counter() - started) * 1000, 2)
        time.sleep(0.02)
    raise RuntimeError("DoTools IPC did not become ready within 10 seconds")


def sample_calculator(rpc):
    """Measure only an instant calculator request over MCP, never file search."""
    query = "=12*34"
    latencies = []
    for request_id in range(10, 210):
        elapsed, result = rpc(request_id, "tools/call", {
            "name": "search_items", "arguments": {"query": query},
        })
        items = result.get("structuredContent", {}).get("items", [])
        if result.get("isError") or not any(
                item.get("kind") == "calculator" and item.get("title") == "408" for item in items):
            raise RuntimeError("MCP did not return the expected calculator result")
        latencies.append(elapsed)
    return {
        "mcp_calculator_query": query,
        "mcp_calculator_samples": len(latencies),
        "mcp_calculator_p50_ms": round(statistics.median(latencies), 2),
        "mcp_calculator_p95_ms": round(sorted(latencies)[math.ceil(len(latencies) * 0.95) - 1], 2),
    }


@contextmanager
def mcp_session(data_dir, name):
    cmd = [BIN_MAIN, "--data-dir", data_dir, "mcp", "--client-name", name]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          encoding="utf-8", stderr=subprocess.DEVNULL) as proxy:
        # Windows pipes cannot be passed to select(). Bound the wait on both platforms.
        frames = queue.Queue()

        def read_frames():
            try:
                for line in proxy.stdout:
                    frames.put(line)
            finally:
                frames.put(None)

        def send(frame):
            proxy.stdin.write(json.dumps(frame) + "\n")
            proxy.stdin.flush()

        def rpc(request_id, method, params):
            started = time.perf_counter()
            send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
            try:
                line = frames.get(timeout=10)
            except queue.Empty as error:
                raise RuntimeError(f"MCP timeout in {method}") from error
            elapsed = (time.perf_counter() - started) * 1000
            if line is None:
                raise RuntimeError(f"MCP closed stdout during {method}")
            reply = json.loads(line)
            if (reply.get("jsonrpc") != "2.0" or reply.get("id") != request_id
                    or "error" in reply or not isinstance(reply.get("result"), dict)):
                raise RuntimeError(f"Invalid response to {method}: {reply}")
            return elapsed, reply["result"]

        reader = threading.Thread(target=read_frames, daemon=True)
        reader.start()
        try:
            init_ms, _ = rpc(1, "initialize", {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": {"name": "bench", "version": "1.0"},
            })
            send({"jsonrpc": "2.0", "method": "notifications/initialized"})
            list_ms, listed = rpc(2, "tools/list", {})
            tools = listed.get("tools", [])
            if not any(tool.get("name") == "search_items" for tool in tools):
                raise RuntimeError("MCP did not advertise search_items")

            yield proxy, rpc, init_ms, list_ms, tools
            proxy.stdin.close()
            if proxy.wait(timeout=5):
                raise RuntimeError(f"MCP exited with status {proxy.returncode}")
        finally:
            stop_process(proxy)
            reader.join(timeout=2)


def benchmark_mcp(api, data_dir):
    with mcp_session(data_dir, "bench-client") as (proxy, rpc, init_ms, list_ms, tools):
        calculator = sample_calculator(rpc)
        proxy_tree = summarize(api, api.snapshot(), [proxy.pid])
    return {
        "mcp_proxy": proxy_tree,
        "mcp_proxy_rss_mib": proxy_tree["rss_mib"],
        "mcp_initialize_ms": round(init_ms, 2),
        "mcp_tools_list_ms": round(list_ms, 2),
        "mcp_tool_count": len(tools),
        **calculator,
    }


def proxy_lifecycle(api, host, data_dir):
    """Measure only the host and the two temporary proxies we own, in launch order."""
    stages = []

    def sample(label, *proxies):
        sessions = [host, *proxies]
        if any(proc.poll() is not None for proc in sessions):
            raise RuntimeError("A measured process exited before its sample")
        stages.append({"stage": label, **summarize(api, api.snapshot(), [p.pid for p in sessions])})

    def calculate(rpc, request_id):
        elapsed, result = rpc(request_id, "tools/call", {
            "name": "search_items", "arguments": {"query": "=12*34"},
        })
        items = result.get("structuredContent", {}).get("items", [])
        if result.get("isError") or not any(
                i.get("kind") == "calculator" and i.get("title") == "408" for i in items):
            raise RuntimeError("A proxy failed its calculator check")
        return round(elapsed, 2)

    sample("host")
    # Separate lifetimes so EOF on A is observed while B is still connected.
    with ExitStack() as remaining:
        with mcp_session(data_dir, "bench-a") as (first, rpc_a, *_):
            calculate(rpc_a, 10)
            sample("a", first)
            second, rpc_b, *_ = remaining.enter_context(mcp_session(data_dir, "bench-b"))
            calculate(rpc_b, 10)
            sample("a+b", first, second)
        latency = calculate(rpc_b, 11)
        sample("b", second)
    sample("host_after_eof")
    return {"stages": stages, "remaining_proxy_calculator_ms": latency}


def benchmark(api, report):
    if not BIN_MAIN.is_file() or not BIN_WORKER.is_file():
        raise RuntimeError("Build the release binaries with `cargo build --release --locked` first")
    main_size, worker_size = BIN_MAIN.stat().st_size, BIN_WORKER.stat().st_size
    report["binary_size_mib"] = {
        "dotools": round(main_size / MIB, 2),
        "dotools_plugin_worker": round(worker_size / MIB, 2),
        "total": round((main_size + worker_size) / MIB, 2),
    }
    headless = report["mode"] == "headless"
    report["idle_scenario"] = "headless" if headless else "never_shown_clipboard_off"
    report["idle_seconds"] = 2 if headless else 32
    with tempfile.TemporaryDirectory(prefix="dotools-bench-") as data_dir:
        args = [BIN_MAIN, "--headless" if headless else "--hidden", "--data-dir", data_dir]
        started = time.perf_counter()
        with subprocess.Popen(args, stdout=subprocess.DEVNULL) as host:
            try:
                report["cold_start_to_ipc_ready_ms"] = wait_ready(host, data_dir, started)
                time.sleep(report["idle_seconds"])
                if host.poll() is not None:
                    raise RuntimeError("DoTools exited before the idle sample")
                idle = summarize(api, api.snapshot(), [host.pid])
                report["idle_host"] = idle
                if headless:  # Preserve the original baseline fields for existing consumers.
                    report["idle_headless_host_rss_mib"] = idle["rss_mib"]
                    report["idle_headless_host_phys_footprint_mib"] = idle["phys_footprint_mib"]
                report.update(benchmark_mcp(api, data_dir))
                if report.get("measure_proxy_lifecycle"):
                    report["proxy_lifecycle"] = proxy_lifecycle(api, host, data_dir)
            finally:
                stop_process(host)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=["headless", "gui"], default="headless")
    parser.add_argument("--compare-app", metavar="NAME", action="append", default=[],
                        help="Exact running process name, with or without .exe or .app (repeatable)")
    parser.add_argument("--proxy-lifecycle", action="store_true",
                        help="Connect two temporary MCP proxies and check the survivor after EOF")
    args = parser.parse_args()
    report = {
        "platform": f"{platform.system()} {platform.release()} ({platform.machine()})",
        "mode": args.mode,
        "measure_proxy_lifecycle": args.proxy_lifecycle,
        "disk_scope": "unique app bundles, same-named Windows install directories, or executable files",
    }
    try:
        if sys.platform == "darwin":
            api = MacProcesses()
        elif sys.platform == "win32":
            api = WindowsProcesses()
        else:
            raise RuntimeError("This benchmark requires macOS or Windows")
        if args.compare_app:
            processes = api.snapshot()
            report["uncontrolled_process_snapshots"] = [
                compare_app(api, processes, name) for name in args.compare_app
            ]
        benchmark(api, report)
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError) as error:
        report["error"] = str(error)
    print(json.dumps(report, indent=2))
    return int("error" in report)


if __name__ == "__main__":
    sys.exit(main())
