#!/usr/bin/env python3
"""Smoke-test the staged DoTools binary and its adjacent worker without a desktop."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


@contextmanager
def supervised(command, env, stdout=subprocess.DEVNULL):
    with subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=stdout,
                          text=True, encoding="utf-8") as process:
        try:
            yield process
        finally:
            try:
                process.stdin.close()
            except BrokenPipeError:
                pass
            try:
                status = process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
                raise RuntimeError(f"{command[0]} did not exit on EOF") from None
            check(status == 0, f"{command[0]} exited with status {status}")


def exercise_proxy(proxy, previous=None):
    # Read asynchronously so missing protocol replies also time out on Windows.
    responses = queue.Queue()

    def read_lines():
        for line in proxy.stdout:
            responses.put(line)
        responses.put(None)

    reader = threading.Thread(target=read_lines, daemon=True)
    reader.start()
    sequence = 0

    def request(method, params=None):
        nonlocal sequence
        sequence += 1
        frame = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            frame.update(id=sequence, params=params)
        proxy.stdin.write(json.dumps(frame) + "\n")
        proxy.stdin.flush()
        if params is None:
            return
        try:
            line = responses.get(timeout=10)
        except queue.Empty:
            raise RuntimeError(f"{method} timed out") from None
        check(line, f"EOF while waiting for {method}")
        reply = json.loads(line)
        check(reply.get("id") == sequence and "result" in reply, f"Invalid response to {method}")
        return reply["result"]

    def tool(name, **arguments):
        result = request("tools/call", {"name": name, "arguments": arguments})
        payload = result["structuredContent"]
        check(not result.get("isError"), f"{name} failed with {payload.get('code')}")
        return payload

    init = request("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                  "clientInfo": {"name": "package-smoke", "version": "1"}})
    check(init["serverInfo"]["name"] == "dotools", "Unexpected MCP server")
    request("notifications/initialized")
    ids = tool("get_diagnostics")["report"]["connected_mcp_clients"]
    check(len(ids) == 1 and ids[0].startswith("mcp-"), "Expected only this proxy's identity")
    check(ids == tool("get_diagnostics")["report"]["connected_mcp_clients"],
          "Proxy identity changed across IPC sessions")
    if previous is not None:
        check(previous != ids, "New proxy inherited a same-label identity")
        detail = tool("get_plugin", plugin_id="smoke")
        check(detail.get("manifest") is None and detail.get("raw_manifest_json") is None,
              "Unpaired proxy received another proxy's source")
        return ids
    manifest = {
        "schema_version": 1, "api_version": 1, "id": "smoke", "name": "Smoke",
        "runtime": "declarative", "version": "1", "kind": "shortcut",
        "triggers": [{"type": "keyword", "keywords": ["dtsmoke"]}],
        "action": {"type": "delay", "duration_ms": 1},
    }
    created = tool("create_plugin", manifest_json=json.dumps(manifest))
    check(created["kind"] == "plugin_mutated", "Unexpected plugin creation result")
    detail = tool("get_plugin", plugin_id="smoke")
    check(detail["manifest"]["id"] == "smoke" and
          json.loads(detail["raw_manifest_json"]) == detail["manifest"],
          "Creator did not receive a consistent manifest")
    items = tool("search_items", query="dtsmoke")["items"]
    check(any(item["title"] == "Smoke" for item in items), "Missing local shortcut")
    run = tool("run_plugin", plugin_id="smoke")
    check(run["outcome"] == "succeeded", "Delay action failed")

    check(created["rollback"]["tool"] == "delete_plugin", "Creation has no earlier snapshot")
    first = created["revision"]
    changed = tool("update_plugin", plugin_id="smoke", expected_revision=first,
                   manifest_json=json.dumps(dict(manifest, name="Changed")))
    check(changed["revision"] > first and
          changed["rollback"]["expected_revision"] == changed["revision"],
          "Update did not return a revision-bound undo action")
    check(changed["rollback"]["target_revision"] == first, "Incorrect undo revision")
    restored = tool("restore_plugin", plugin_id="smoke", target_revision=first,
                    expected_revision=changed["revision"])
    check(restored["revision"] > changed["revision"] and
          tool("get_plugin", plugin_id="smoke")["manifest"]["name"] == "Smoke",
          "Restore did not immediately reinstate the saved snapshot")
    disabled = tool("toggle_plugin", plugin_id="smoke", enabled=False,
                    expected_revision=restored["revision"])
    check(disabled["rollback"]["tool"] == "toggle_plugin" and disabled["rollback"]["enabled"],
          "Disabling must not restore older content")
    again = tool("toggle_plugin", plugin_id="smoke", enabled=False,
                 expected_revision=disabled["revision"], idempotency_key="repeat-off")
    check(not again["rollback"]["enabled"], "A repeated disable must not suggest enabling")
    check(again == tool("toggle_plugin", plugin_id="smoke", enabled=False,
                        expected_revision=disabled["revision"], idempotency_key="repeat-off"),
          "An idempotent retry must keep the original undo metadata")
    edit = tool("update_plugin", plugin_id="smoke", expected_revision=again["revision"],
                manifest_json=json.dumps(dict(manifest, name="Disabled edit")))
    undo = edit["rollback"]
    check(undo["restores_as"] == "disabled", "Undo must preserve disabled status")
    reverted = tool(undo["tool"], plugin_id=undo["plugin_id"], target_revision=undo["target_revision"],
                    expected_revision=undo["expected_revision"])
    check(reverted["record"]["status"] == "disabled", "Undo re-enabled a disabled plugin")
    tool("toggle_plugin", plugin_id="smoke", enabled=True, expected_revision=reverted["revision"])
    activity = tool("get_activity", plugin_id="smoke")["activity"]
    check(activity["runs"] and activity["audit"] and
          {row["revision"] for row in activity["revisions"]} >=
          {first, changed["revision"], restored["revision"]},
          "Run, audit or revision history missing")

    # Keep notifications strictly on the simulator. Never request OS delivery.
    manifest.update(id="preview", permissions=[{"kind": "notify"}],
                    triggers=[{"type": "keyword", "keywords": ["dtpreview"]}],
                    action={"type": "notify", "title": "Preview", "body": "Dry run"})
    preview = tool("test_plugin", target={"target": "candidate_json",
                                          "manifest_json": json.dumps(manifest)})["result"]
    check(preview["dry_run"] and preview["valid"]
          and [s["action_type"] for s in preview["step_traces"]] == ["notify"],
          "Missing simulated notification")
    return ids


def smoke(exe):
    exe = exe.resolve(strict=True)
    worker = exe.with_name("dotools-plugin-worker" + exe.suffix)
    check(worker.is_file(), "Missing bundled plugin worker")
    with tempfile.TemporaryDirectory(prefix="dt-smoke-") as tmp:
        env = dict(os.environ, HOME=tmp, USERPROFILE=tmp, APPDATA=tmp, LOCALAPPDATA=tmp,
                   DOTOOLS_DATA_DIR=tmp)
        command = [str(exe), "--data-dir", tmp]
        # The host must not enumerate the real Desktop via Windows Known Folders.
        with supervised(command + ["--headless", "--no-index", "--exit-on-stdin-close"], env) as host:
            deadline = time.monotonic() + 20
            while True:
                check(host.poll() is None, "Host exited during startup")
                diag = subprocess.run(command + ["diag"], env=env, timeout=5,
                                      capture_output=True, encoding="utf-8")
                if diag.returncode == 0:
                    break
                check(time.monotonic() < deadline, "Host did not become ready")
                time.sleep(0.1)
            report = json.loads(diag.stdout)["report"]
            check(report["notification_permission"] in
                  ("not_determined", "unavailable", "denied", "granted"), "Invalid permission")
            proxy_command = command + ["mcp", "--client-name", "package-smoke"]
            with supervised(proxy_command, env, stdout=subprocess.PIPE) as proxy:
                previous = exercise_proxy(proxy)
            with supervised(proxy_command, env, stdout=subprocess.PIPE) as proxy:
                exercise_proxy(proxy, previous)
            check(host.poll() is None, "Closing MCP stopped the host")

        frame = {"jsonrpc": "2.0", "id": "smoke", "method": "render",
                 "params": {"source": 'function main(input) { return {view:"detail", title:"OK", body:input}; }',
                            "input": "offline"}}
        result = subprocess.check_output([str(worker)], input=json.dumps(frame) + "\n",
                                         env=env, encoding="utf-8", timeout=4)
        check(json.loads(result)["result"]["body"] == "offline", "Worker did not render")
    print("Package smoke passed (headless startup, IPC, search, delay execution, "
          "notification dry run, worker, clean exit)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("executable", type=Path, help="Path to the packaged dotools executable")
    smoke(parser.parse_args().executable)
