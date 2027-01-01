#!/usr/bin/env python3
"""
DoTools Reproducible Performance & Memory Benchmark Suite
Measures (in MiB and ms):
1. Release binary size (dotools + dotools-plugin-worker)
2. Idle headless host memory footprint (RSS & macOS physical footprint)
3. Cold startup -> IPC ready latency
4. Local MCP end-to-end roundtrip latency (initialize + tools/list + search_items verified result)
"""
import json
import math
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
EXE_EXT = ".exe" if platform.system() == "Windows" else ""
BIN_MAIN = REPO_ROOT / "target" / "release" / f"dotools{EXE_EXT}"
BIN_WORKER = REPO_ROOT / "target" / "release" / f"dotools-plugin-worker{EXE_EXT}"


def measure_rss_mib(pid: int):
    if platform.system() == "Windows":
        return None
    out = subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True, timeout=5).strip()
    return int(out) / 1024.0


def measure_macos_footprint_mib(pid: int):
    if platform.system() != "Darwin":
        return None
    try:
        out = subprocess.check_output(
            ["footprint", "-p", str(pid)],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        for line in out.splitlines():
            if "phys_footprint:" in line:
                parts = line.split("phys_footprint:")[1].strip().split()
                val = float(parts[0])
                unit = parts[1].upper() if len(parts) > 1 else "MB"
                if unit.startswith("KB") or unit.startswith("K"):
                    return val / 1024.0
                if unit.startswith("GB") or unit.startswith("G"):
                    return val * 1024.0
                return val
    except Exception:
        return None
    return None


def main():
    if not BIN_MAIN.exists() or not BIN_WORKER.exists():
        print("Release binaries not found. Run `cargo build --release` first.", file=sys.stderr)
        sys.exit(1)

    main_mib = BIN_MAIN.stat().st_size / (1024 * 1024)
    worker_mib = BIN_WORKER.stat().st_size / (1024 * 1024)

    data_dir = Path(tempfile.mkdtemp(prefix="dotools-bench-"))
    host_proc = None
    mcp_proc = None
    try:
        t0 = time.perf_counter()
        host_proc = subprocess.Popen(
            [str(BIN_MAIN), "--headless", "--data-dir", str(data_dir)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

        ready_ms = None
        for _ in range(200):
            res = subprocess.run(
                [str(BIN_MAIN), "--data-dir", str(data_dir), "diag"],
                capture_output=True,
                text=True,
                timeout=5,
            )
            if res.returncode == 0:
                ready_ms = (time.perf_counter() - t0) * 1000.0
                break
            time.sleep(0.02)

        if ready_ms is None:
            raise RuntimeError("DoTools headless host did not become ready within 4s")

        time.sleep(2.0)
        idle_rss_mib = measure_rss_mib(host_proc.pid)
        idle_footprint_mib = measure_macos_footprint_mib(host_proc.pid)

        mcp_proc = subprocess.Popen(
            [str(BIN_MAIN), "--data-dir", str(data_dir), "mcp", "--client-name", "bench-client"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        assert mcp_proc.stdin and mcp_proc.stdout

        def rpc(obj):
            s = time.perf_counter()
            mcp_proc.stdin.write(json.dumps(obj) + "\n")
            mcp_proc.stdin.flush()
            line = mcp_proc.stdout.readline()
            if not line:
                raise RuntimeError("MCP proxy closed stdout unexpectedly")
            return (time.perf_counter() - s) * 1000.0, json.loads(line)

        init_ms, _ = rpc({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "bench", "version": "1.0"}
            }
        })
        mcp_proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        mcp_proc.stdin.flush()

        list_ms, list_resp = rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        tool_count = len(list_resp.get("result", {}).get("tools", []))

        search_latencies = []
        for i in range(20):
            ms, resp = rpc({
                "jsonrpc": "2.0",
                "id": 10 + i,
                "method": "tools/call",
                "params": {"name": "search_items", "arguments": {"query": "=12*34"}}
            })
            assert not resp.get("result", {}).get("isError", False), resp
            assert "408" in json.dumps(resp), resp
            search_latencies.append(ms)

        mcp_rss_mib = measure_rss_mib(mcp_proc.pid)
        mcp_proc.stdin.close()
        mcp_proc.wait(timeout=3)
        mcp_proc = None

        sorted_lat = sorted(search_latencies)
        p95_idx = min(len(sorted_lat) - 1, max(0, math.ceil(0.95 * len(sorted_lat)) - 1))

        report = {
            "platform": f"{platform.system()} {platform.release()} ({platform.machine()})",
            "mode": "headless_baseline",
            "binary_size_mib": {
                "dotools": round(main_mib, 2),
                "dotools_plugin_worker": round(worker_mib, 2),
                "total": round(main_mib + worker_mib, 2),
            },
            "cold_start_to_ipc_ready_ms": round(ready_ms, 2),
            "idle_headless_host_rss_mib": round(idle_rss_mib, 2) if idle_rss_mib is not None else None,
            "idle_headless_host_phys_footprint_mib": round(idle_footprint_mib, 2) if idle_footprint_mib is not None else None,
            "mcp_proxy_rss_mib": round(mcp_rss_mib, 2) if mcp_rss_mib is not None else None,
            "mcp_initialize_ms": round(init_ms, 2),
            "mcp_tools_list_ms": round(list_ms, 2),
            "mcp_tool_count": tool_count,
            "mcp_search_samples": len(sorted_lat),
            "mcp_search_p50_ms": round(statistics.median(sorted_lat), 2),
            "mcp_search_p95_ms": round(sorted_lat[p95_idx], 2),
        }
        print(json.dumps(report, indent=2, ensure_ascii=False))
    finally:
        if mcp_proc is not None:
            mcp_proc.terminate()
            try:
                mcp_proc.wait(timeout=3)
            except Exception:
                mcp_proc.kill()
        if host_proc is not None:
            host_proc.terminate()
            try:
                host_proc.wait(timeout=3)
            except Exception:
                host_proc.kill()
        shutil.rmtree(data_dir, ignore_errors=True)


if __name__ == "__main__":
    main()
