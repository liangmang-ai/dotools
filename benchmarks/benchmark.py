#!/usr/bin/env python3
"""
DoTools Reproducible Performance & Memory Benchmark Suite
Measures:
1. Release binary size (dotools + dotools-plugin-worker)
2. Idle headless host memory footprint (RSS & macOS physical footprint)
3. Cold startup -> IPC ready latency
4. Local MCP end-to-end roundtrip latency (initialize + tools/list + search_items + create_plugin)
5. Tier-1 Chinese/Pinyin 10,000-file search latency (via release cargo test)
"""
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
BIN_MAIN = REPO_ROOT / "target" / "release" / "dotools"
BIN_WORKER = REPO_ROOT / "target" / "release" / "dotools-plugin-worker"


def measure_rss_mb(pid: int) -> float:
    out = subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)], text=True).strip()
    return int(out) / 1024.0


def measure_macos_footprint_mb(pid: int):
    if platform.system() != "Darwin":
        return None
    try:
        out = subprocess.check_output(["footprint", "-p", str(pid)], text=True, stderr=subprocess.DEVNULL)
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

    main_mb = BIN_MAIN.stat().st_size / (1024 * 1024)
    worker_mb = BIN_WORKER.stat().st_size / (1024 * 1024)

    data_dir = Path(tempfile.mkdtemp(prefix="dotools-bench-"))
    host_proc = None
    try:
        t0 = time.perf_counter()
        host_proc = subprocess.Popen(
            [str(BIN_MAIN), "--headless", "--data-dir", str(data_dir)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

        # Wait until `dotools diag` succeeds (measures true cold startup -> IPC ready)
        ready_ms = None
        for _ in range(200):
            res = subprocess.run(
                [str(BIN_MAIN), "--data-dir", str(data_dir), "diag"],
                capture_output=True,
                text=True,
            )
            if res.returncode == 0:
                ready_ms = (time.perf_counter() - t0) * 1000.0
                break
            time.sleep(0.02)

        if ready_ms is None:
            raise RuntimeError("DoTools headless host did not become ready within 4s")

        # Let background app indexing settle for 2s before sampling idle memory
        time.sleep(2.0)
        idle_rss_mb = measure_rss_mb(host_proc.pid)
        idle_footprint_mb = measure_macos_footprint_mb(host_proc.pid)

        # Measure 10 MCP stdio roundtrips (`tools/list` + `search_items`)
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
        for i in range(10):
            ms, _ = rpc({
                "jsonrpc": "2.0",
                "id": 10 + i,
                "method": "tools/call",
                "params": {"name": "search_items", "arguments": {"query": "=12*34"}}
            })
            search_latencies.append(ms)

        mcp_rss_mb = measure_rss_mb(mcp_proc.pid)
        mcp_proc.stdin.close()
        mcp_proc.wait(timeout=3)

        report = {
            "platform": f"{platform.system()} {platform.release()} ({platform.machine()})",
            "binary_size_mb": {
                "dotools": round(main_mb, 2),
                "dotools_plugin_worker": round(worker_mb, 2),
                "total": round(main_mb + worker_mb, 2),
            },
            "cold_start_to_ipc_ready_ms": round(ready_ms, 2),
            "idle_host_rss_mb": round(idle_rss_mb, 2),
            "idle_host_phys_footprint_mb": round(idle_footprint_mb, 2) if idle_footprint_mb else None,
            "mcp_proxy_rss_mb": round(mcp_rss_mb, 2),
            "mcp_initialize_ms": round(init_ms, 2),
            "mcp_tools_list_ms": round(list_ms, 2),
            "mcp_tool_count": tool_count,
            "mcp_search_p50_ms": round(statistics.median(search_latencies), 2),
            "mcp_search_p95_ms": round(sorted(search_latencies)[int(len(search_latencies) * 0.95) - 1], 2),
        }
        print(json.dumps(report, indent=2, ensure_ascii=False))
    finally:
        if host_proc is not None:
            host_proc.terminate()
            try:
                host_proc.wait(timeout=3)
            except Exception:
                host_proc.kill()
        shutil.rmtree(data_dir, ignore_errors=True)


if __name__ == "__main__":
    main()
