#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TERM_COLOR=never PYTHONUTF8=1

# Capture the tree first so a Cargo failure cannot pass a negated grep check.
tree="$(cargo tree --locked -p dotools-mcp --target all --edges all --prefix none)"
if grep -E '^dotools-(core|storage)([[:space:]]|$)' <<<"$tree" >&2; then
    echo "dotools-mcp must not depend on core or storage" >&2
    exit 1
fi
echo "MCP dependency boundary OK"

# Use the source scan. The metadata mode overlooks Windows build.rs imports
# (embed-resource and image) when inspecting target-specific build dependencies.
if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
    cargo install --locked --version '=0.10.1' cargo-machete
    cargo machete
elif command -v cargo-machete >/dev/null; then
    cargo machete
else
    echo "Skipping local unused dependency check. Install cargo-machete 0.10.1 to enable it." >&2
fi

python=python3
if ! command -v "$python" >/dev/null; then python=python; fi
"$python" -m unittest scripts/test_readme_matrix.py scripts/test_workspace.py scripts/test_sbom.py scripts/test_community.py
"$python" - <<'PY'
import json
import re
import subprocess
import sys
from pathlib import Path


def check(condition, message):
    if not condition:
        raise SystemExit(message)


# Cargo reports the actual executable paths, including custom target dirs and .exe.
build = subprocess.run(
    ["cargo", "build", "--locked", "-p", "dotools", "--bins",
     "--message-format=json-render-diagnostics"],
    stdout=subprocess.PIPE, check=True, encoding="utf-8",
)
bins = {
    msg["target"]["name"]: msg["executable"]
    for msg in map(json.loads, build.stdout.splitlines())
    if msg["reason"] == "compiler-artifact" and msg.get("executable")
}
cli, worker = bins["dotools"], bins["dotools-plugin-worker"]
subprocess.run([sys.executable, "scripts/smoke-package.py", cli], check=True, timeout=90)

examples = Path("examples/plugins")
projects = sorted(path for path in examples.iterdir() if path.is_dir())
check({"dotools-repo", "review-issues", "temperature-converter"} <= {p.name for p in projects},
      "Missing required example plugin")
for project in projects:
    result = json.loads(subprocess.check_output(
        [cli, "plugin", "validate", str(project)], timeout=15, encoding="utf-8",
    ))
    check(result.get("valid") is True and result.get("id") == project.name,
          f"Invalid example {project}: {result}")
    print(f"Validated {project.name}")


def render(request_id, source, value):
    request = {"jsonrpc": "2.0", "id": request_id, "method": "render",
               "params": {"source": source, "input": value}}
    output = subprocess.check_output(
        # Kill and reap the child if its 3 s watchdog fails. Allow for startup.
        [worker], input=json.dumps(request) + "\n", encoding="utf-8", timeout=4,
    )
    check(output.endswith("\n") and len(output.splitlines()) == 1,
          f"{request_id}: expected exactly one worker frame")
    frame = json.loads(output)
    check(frame.get("id") == request_id and frame.get("jsonrpc") == "2.0"
          and "error" not in frame and "result" in frame,
          f"{request_id}: unexpected worker response {frame}")
    return frame["result"]


source = (examples / "temperature-converter/main.js").read_text(encoding="utf-8")
detail = render("temp-25", source, "25")
check(detail.get("view") == "detail" and "77.00 °F" in detail["body"]
      and detail["metadata"] == [["Celsius (°C)", "25.00 °C"], ["Fahrenheit (°F)", "77.00 °F"],
                                 ["Kelvin (K)", "298.15 K"]],
      f"Unexpected temperature-converter result: {detail}")
invalid_detail = render("temp-bad", source, "abc")
check(invalid_detail.get("view") == "detail" and "无效" in invalid_detail["title"],
      f"Expected explicit invalid-input view: {invalid_detail}")
print("Temperature-converter worker OK")

targets = {
    "application": {"app_id": "sample", "path": "/Applications/Sample.app"},
    "file": {"path": "/tmp/示例.txt"},
    "directory": {"path": "/tmp"},
    "plugin": {"plugin_id": "dotools-repo"},
    "url": {"url": "https://github.com/liangmang-ai/dotools"},
    "builtin": {"command_id": "uuid"},
}
sdk = Path("sdk/dotools.d.ts").read_text(encoding="utf-8")
declared = re.findall(r'target_kind\s*:\s*"([^"]+)"', sdk)
check(sorted(declared) == sorted(targets), f"SDK ItemTarget coverage mismatch: {declared}")
items = [
    {"id": kind, "title": kind, "pinned": False, "stale": False,
     "kind": {"builtin": "builtin_command", "url": "shortcut"}.get(kind, kind),
     "target": {"target_kind": kind, **fields},
     "primary_action": {"type": "clipboard_set", "text": kind}}
    for kind, fields in targets.items()
]
items[0]["primary_action"] = {"type": "launch_app", "app_id": "sample", "if_running": "launch_new"}
items[0]["secondary_actions"] = [
    {"id": "copy", "title": "Copy", "destructive": False,
     "action": {"type": "clipboard_set", "text": "sample"}}
]
view = {"view": "list", "state": {"state": "ready"}, "items": items,
        "pagination": {"query_id": 1, "offset": 0, "limit": 10, "total": 6, "has_more": False}}
reply = render("sdk", "function main(input) { return JSON.parse(input); }", json.dumps(view))
check(reply == view, f"Lossy SDK round trip: {reply}")
print("Worker round-tripped all 6 SDK ItemTarget variants")
PY

# Discover the tests built for this OS. Stale mappings fail CI, while manual
# checks and known product gaps stay visible even when the Rust suite is green.
cargo test --workspace --locked --lib --bins --tests -- --list | "$python" scripts/check-acceptance.py

notices_tmp="$(mktemp)"
trap 'rm -f "$notices_tmp"' EXIT
"$python" scripts/generate-third-party-notices.py \
    --manifest-path Cargo.toml \
    --strict-host \
    --out "$notices_tmp"
for crate in "tokio" "rquickjs" "rquickjs-sys" "nucleo-matcher" "gpui" "taffy" "uuid-simd" "vsimd"; do
    grep -q "^- ${crate} " "$notices_tmp" || {
        echo "Missing ${crate} in generated THIRD_PARTY_NOTICES.txt" >&2
        exit 1
    }
done
for marker in "Fabrice Bellard" "Tokio Contributors" "Mozilla Public License" "quickjs/LICENSE" "2018 Visly Inc." "2026 Taffy Authors" "2021 Nugine" "Copyright 2026 Mads Marquart"; do
    grep -q "$marker" "$notices_tmp" || {
        echo "Missing required notice text marker '${marker}' in generated THIRD_PARTY_NOTICES.txt" >&2
        exit 1
    }
done
"$python" - <<'PY'
import importlib.util
from pathlib import Path

spec = importlib.util.spec_from_file_location("gen", "scripts/generate-third-party-notices.py")
gen = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gen)

overview = Path("scripts/third_party_licenses/objc2-b4167b582b-LICENSE.md.txt").read_text(encoding="utf-8")
full_mit = Path("scripts/third_party_licenses/objc2-ee9a7ada21-LICENSE-MIT.txt").read_text(encoding="utf-8")
assert not gen.has_substantive_license_terms(overview), "overview-only LICENSE.md must be rejected"
assert gen.has_substantive_license_terms(full_mit), "full MIT license text must be accepted"
print("Overview-only license rejection regression check OK")
PY
echo "Third-party notice generation OK (strict host 100% substantive coverage)"
"$python" scripts/check-release.py
