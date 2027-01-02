<p align="center">
  <img src="./docs/assets/dotools-banner.png" alt="DoTools — Rust Desktop Launcher & Local MCP Host" width="840">
</p>

<h1 align="center">DoTools</h1>

<p align="center">
  <strong>A local desktop launcher that lets your AI assistant create lasting shortcuts.</strong>
</p>

<p align="center">
  <a href="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml"><img src="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-Edition%202024-orange.svg" alt="Rust">
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows-lightgrey.svg" alt="Platforms">
  <a href="https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0"><img src="https://img.shields.io/badge/release-v0.1.0%20preview-blueviolet.svg" alt="v0.1.0 Developer Preview"></a>
</p>

<p align="center">
  <a href="./README.md">中文文档</a> | English
</p>

---

Press **`Alt + Space`** (`Option + Space` on macOS) to search apps and files, run instant calculations, create reminders, and launch personal shortcuts.

Connect any MCP-compatible assistant (Codex, Claude Desktop, Cursor) to create local shortcuts and workflows in plain language. **Close your AI client — your shortcuts keep working locally.**

- **Built with Rust and GPUI 0.3**: No Electron, Chromium, or Node.js runtime. ~**25 MiB** idle physical footprint in a macOS Intel tray-resident benchmark (core app in Rust with bundled SQLite and an isolated QuickJS worker).
- **Zero-Server Local First**: All shortcuts, indexes, reminders, and audit logs live strictly on your machine.
- **Local execution and privacy**. Clipboard history is off by default. Connected agents can immediately create, edit and run permitted actions. Enable MCP read-only mode in Settings to pause writes and execution.

> **[v0.1.0 Developer Preview](https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0)** is intended for testing. The interface is primarily in Chinese. See Quick start for signing limitations and the feature matrix for test coverage.

---

## Search and shortcuts

Type `studio`, select Studio Calendar with the arrow keys, and press Enter to launch it. Then ask your AI assistant for a shortcut.

> Create a shortcut that opens Studio Notes when I type `nt`.

The shortcut takes effect once validated. Return to search, type `nt`, select the shortcut and press Enter. Use Shortcuts to inspect, lock or restore a version.

<details>
<summary>Historical demo showing the retired approval screen</summary>

![Searching for a Studio app, approving a shortcut and running it with nt](./docs/assets/dotools-demo.gif)

This 16-second demo shows the native **DoTools v0.1.0 development build** on Windows (`2bf0def`). A test harness used a temporary profile and simulated the `demo-ai` request and app launches.

![Search results and keyboard shortcuts](./docs/assets/dotools-search.png)

![Reviewing the client, permissions and local application path](./docs/assets/dotools-approval.png)

</details>

---

## Quick start

### 1. Download and launch DoTools

**Signing limitations**　The macOS app has an ad-hoc signature, without Developer ID signing or Apple notarization. The Windows executables lack Authenticode signatures. Your system may warn or block launch. Try this preview in a test environment with system protections enabled.

| Platform | v0.1.0 download | Launch |
| --- | --- | --- |
| Windows x64 | [dotools-0.1.0-windows-x64.zip](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/dotools-0.1.0-windows-x64.zip) | Extract both executables to the same permanent directory and run `dotools.exe` |
| macOS Apple Silicon | [dotools-0.1.0-macos-arm64.tar.gz](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/dotools-0.1.0-macos-arm64.tar.gz) | Extract, move to Applications, then open `DoTools.app` |
| macOS Intel | [dotools-0.1.0-macos-x64.tar.gz](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/dotools-0.1.0-macos-x64.tar.gz) | Extract, move to Applications, then open `DoTools.app` |

Compare the archive's SHA-256 digest with [SHA256SUMS.txt](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/SHA256SUMS.txt) using `Get-FileHash` in PowerShell or `shasum -a 256` on macOS. To verify build provenance with GitHub CLI, substitute the archive you downloaded in this command.

```sh
gh attestation verify dotools-0.1.0-windows-x64.zip --repo liangmang-ai/dotools --source-ref refs/tags/v0.1.0
```

Each package includes a CycloneDX inventory of normal Cargo dependencies in `sbom.cdx.json`. Look in the extracted folder on Windows or `DoTools.app/Contents/Resources/` on macOS.

<details>
<summary>Build v0.1.0 from source</summary>

```bash
git clone --branch v0.1.0 https://github.com/liangmang-ai/dotools.git
cd dotools
cargo build --release --locked
./target/release/dotools
```

</details>

### 2. First Action Without AI

1. Press **`Alt + Space`** (or click the DoTools tray icon if the hotkey conflicts).
2. Type `=12*34` to see `408`, then press `Enter` to copy.
3. Search apps and Desktop files with keywords or Chinese/pinyin initials.
4. Open the DT menu, choose **快捷指令** (Shortcuts), fill in the name, keyword and HTTPS URL, and press Enter.

### 3. One-Click AI Assistant Setup via Local MCP (Optional)

**Option A — Native UI or CLI One-Click Installer (Recommended)**:

- Open DoTools, choose **设置** (Settings) in the DT menu, and click **一键接入** next to Codex, Claude Desktop, Cursor, or Claude Code (resolves the current binary path, writes atomically, and backs up existing configs to `.dotools.bak`).
- Or run from the terminal:

```bash
dotools mcp status                               # Inspect detected AI clients & install state
dotools mcp install --target codex               # codex | claude-desktop | cursor | claude-code
dotools mcp install --target cursor --dry-run    # Preview changes without modifying files
dotools mcp snippet --target claude-desktop      # Print a copy-pasteable config snippet
```

> **Settings** also includes a **Global MCP Read-Only Switch** (pauses all mutating MCP tools while keeping read-only queries & dry-runs working; can also be locked via `DOTOOLS_MCP_READ_ONLY=1` or `DOTOOLS_MCP_ALLOW_WRITES=0`) and **per-client privacy grant toggles** (history, clipboard read/write, reminder body/write, file search).

**Option B — Manual Configuration**:

**Codex (`~/.codex/config.toml`)**:

```toml
[mcp_servers.dotools]
command = "/path/to/dotools"   # Inside macOS .app: /Applications/DoTools.app/Contents/MacOS/dotools
args = ["mcp", "--client-name", "codex", "--auto-wake"]
```

**Claude Desktop / Cursor (JSON config, using a distinct `--client-name`)**:

```json
{
  "mcpServers": {
    "dotools": {
      "command": "/path/to/dotools",
      "args": ["mcp", "--client-name", "claude-desktop", "--auto-wake"]
    }
  }
}
```

> With `--auto-wake`, `dotools mcp` automatically starts the native GUI host in `--hidden` tray mode if it is not already running.

### Diagnostics and recovery

Open Settings → Advanced / Status or call `get_diagnostics` for hotkey, notification and index health. Call `get_activity` for recent runs and audit events scoped to the caller. Supply `plugin_id` to include retained revisions. Simulate with `test_plugin`, use the error code and suggestion to correct the input, then submit with the current `expected_revision` or call `restore_plugin`. Restoring a configuration cannot undo external effects such as a notification or an app launch.

With the host running, use `dotools diag` for health. For a client's activity, substitute its configured name and slot on the same machine.

```sh
dotools diag --activity --client-name codex --identity-slot "<UUID>" --plugin-id "<plugin-id>"
```

---

## Three Everyday Examples

1. **Create a Persistent Shortcut (`dt` → GitHub Repo)**  
   Ask your assistant:
   > *"Create a persistent DoTools shortcut with keyword `dt` named `DoTools GitHub` that opens `https://github.com/liangmang-ai/dotools`."*  
   Your assistant can call `get_plugin_schema` or read `dotools://schema/plugin` for the manifest format, then use `test_plugin` before `create_plugin`. Close your AI client, press `Alt + Space`, type **`dt`** (or search **`dotools`** by title) and press `Enter` to open the repository in your browser. (`dotools` itself is reserved as a system keyword to prevent third-party hijacking.) See [`examples/plugins/dotools-repo/plugin.json`](./examples/plugins/dotools-repo/plugin.json).

2. **Create a Scheduled Local Reminder**  
   Ask your assistant:
   > *"Remind me in 10 minutes to take a short break, and add a daily 18:00 standup reminder in `America/Los_Angeles`."*  
   Powered by `jiff` full IANA TZDB/DST tracking and persisted locally.

3. **Declarative Workflows & Plugin CLI**  
   - [`examples/plugins/review-issues`](./examples/plugins/review-issues/plugin.json): Opens project issues and requests manual handover (DoTools never simulates mouse/keyboard input or bypasses login gates).
   - [`examples/plugins/temperature-converter`](./examples/plugins/temperature-converter/): Deterministic offline QuickJS worker example (°C / °F / K).

```bash
dotools plugin init ./my-shortcut --kind shortcut   # shortcut | workflow | js
dotools plugin validate ./my-shortcut
dotools plugin dev ./my-shortcut
dotools plugin pack ./my-shortcut --out ./my-shortcut.bundle.json
```

---

## Security & Privacy Boundaries

- **Compile-Time Isolation & Verified Local IPC**: `dotools-mcp` has zero dependency on `dotools-core` or `dotools-storage` (enforced in CI). All commands flow over OS-authenticated local IPC (macOS `0700`/`0600` UDS UID/PID checks; Windows Named Pipe current-user DACL + bidirectional SID/PID verification).
- **Identity and permissions**. Install or update the integration once. Each installation or newly generated snippet gets its own `--identity-slot`. On first use, DoTools stores the random credential in macOS Keychain or Windows Credential Manager. Updating the path preserves the slot. Restarts retain grants, drafts and reminders. Manual configurations without a slot and one-shot CLI commands still use temporary identities. Matching a client name alone grants no access.
- **Reconnect to a previous identity**. Call `get_diagnostics` in the new client and check the ID in `report.connected_mcp_clients`. Within ten minutes, refresh Settings in DoTools, choose **关联已有身份** on the new ID and verify the older ID before confirming. The next request uses the older identity's data and grants. **解除关联** revokes this association. Only identities with matching recorded labels can be linked. Grant permissions separately if either ID is uncertain or the old record has no label.
- **External AI Provider Note**: DoTools itself runs zero cloud servers. However, an external cloud AI client connected over MCP may transmit authorized tool results to its own remote model provider.
- **Access controls**. History and reminder bodies require the relevant client grants. The host checks permissions, locks, arguments and revisions before local execution. Agents cannot enable shell execution or arbitrary external programs. Host-side L2 JS activation and execution remain disabled.

---

## Platform & Feature Matrix (`v0.1.0`)

**Implemented** means the code and linked automated checks exist. Check [CI runs for the exact commit](https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml) for **CI pass** results on macOS and Windows. **Desktop verification** requires a record of the OS version, steps and results. Full desktop acceptance records for both platforms are still pending.

| Capability | Implementation | Automated checks | Limits and desktop checks for macOS and Windows |
|---|---|---|---|
| GPUI launcher, tray, hotkey and CJK input | Implemented | [Keyboard navigation and hotkey conflicts](./crates/dotools-ui/src/launcher/window_tests.rs) · [Caret and paste](./crates/dotools-ui/src/launcher/editor_tests.rs) | Headless tests simulate input. Global hotkeys, window focus and IME candidate placement need desktop checks. |
| App and file search, history and calculator | Implemented | [Localized names, pinyin and history](./crates/dotools-search/src/tests.rs) · [Instant calculations](./crates/dotools-core/src/lib.rs) | Check localized app names from Finder and Windows Shell on each OS. File coverage depends on indexed folders. |
| Local MCP (4 Resources + 25 Tools) and `--auto-wake` | Implemented | [Tool routing, `get_plugin_schema` and auto-wake](./crates/dotools-mcp/src/tests.rs) | MCP clients vary in how they expose tools and resources. |
| MCP client permissions | Implemented | [Per-client grants and revocation](./crates/dotools-ui/src/launcher/mcp_tests.rs) | Clipboard reads and writes require separate grants. Clients supply their own display names. |
| L1 multi-step workflows | Implemented | [Notification permissions and submission](./crates/dotools-plugin/src/tests/execution.rs) · [Running app policies](./crates/dotools-core/src/tests/app_launch.rs) | Tests use platform substitutes. Notification delivery and foreground focus depend on OS permissions and window policies. |
| Shortcuts, workflows and settings | Implemented | [Unified settings](./crates/dotools-ui/src/launcher/settings_tests.rs) · [Lock, delete and restore](./crates/dotools-ui/src/launcher/management_tests.rs) | Check the tray and OS prompts on each desktop. |
| Local reminders | Implemented | [Time zones, restart recovery and retries](./crates/dotools-core/src/reminders/tests.rs) | Timely delivery requires a running host. Reminders cannot fire while DoTools or the computer is off. |
| Clipboard history | Implemented | [Capture, retention and restarts](./crates/dotools-core/src/tests/clipboard.rs) | Opt-in. Source identification and sensitive markers depend on the OS and originating app. |
| L2 QuickJS developer tools | Experimental | [Validation and packaging](./crates/dotools-cli/src/tests.rs) · [Standalone worker example](./scripts/ci-check.sh) | Host-side JS package installation and execution remain disabled. |

---

## Performance & Footprint Highlights

Measured on a single macOS `x86_64` host with [`benchmarks/benchmark.py`](./benchmarks/benchmark.py) (full methodology, competitor state differences, and reproduction steps in **[benchmarks/README.md](./benchmarks/README.md)**):

- **DoTools GUI (`--hidden` tray-resident, 32s after launch)**: 1 process, **25.24 MiB `phys_footprint`** (40.69 MiB RSS), **75.92 ms** cold start to IPC ready, **3.01 / 3.78 ms** MCP `search_items` P50/P95.
- **DoTools Headless (2s idle)**: 1 process, **3.78 MiB `phys_footprint`** (8.19 MiB RSS).
- **Synthetic Microbenchmarks**: 10,000 Chinese/pinyin filenames search P95 **1.02–2.10 ms**; in-process hotkey event forwarding P95 **0.118 ms**.

---

## Data Location, Uninstall & Community

- **Data directory** defaults to `%USERPROFILE%\.dotools` on Windows and `~/.dotools` on macOS. The `--data-dir` flag takes precedence over a nonblank `DOTOOLS_DATA_DIR`. Quit DoTools and check which directory you used before backing up or uninstalling.
- Run `./dotools --safe-mode` to disable third-party plugins, or `./dotools diag` for diagnostics.
- **Uninstall**: Quit DoTools and delete the app bundle / portable folder and local data directory.
- **Docs & Governance**: [ARCHITECTURE.md](./docs/ARCHITECTURE.md) · [CONTRIBUTING.md](./CONTRIBUTING.md) · [SECURITY.md](./SECURITY.md) · [CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md) · [CHANGELOG.md](./CHANGELOG.md) · [ROADMAP.md](./ROADMAP.md)
- **License**: [Apache-2.0](./LICENSE) (third-party notices in [NOTICE](./NOTICE) and [docs/THIRD_PARTY_LICENSES.md](./docs/THIRD_PARTY_LICENSES.md)).
