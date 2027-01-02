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

> **Version guide**　The demo, instructions and feature matrix describe the current source. The [v0.1.0 Developer Preview](https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0) still uses top tabs for Shortcuts (快捷指令), MCP, Approvals (审批) and Diagnostics (诊断). Some AI actions require approval in that build. Build from source below to try the grid menu. See the [changelog](./CHANGELOG.md).

---

## Open a website with a keyword

Choose **Grid menu → Shortcuts** (快捷指令) in the top right. Enter a name such as “DoTools 发布记录” (DoTools releases), the keyword `rel` and the URL `https://github.com/liangmang-ai/dotools/releases`. Press Enter to create the shortcut. Search for `rel`, select the result and press Enter to open the releases page.

![Create an HTTPS shortcut from the grid menu and search for rel](./docs/assets/dotools-demo.gif)

This 14-second demo uses the GPUI launcher on macOS with a temporary profile and sample apps. It shows how to create a shortcut and find it in search. It stops before opening the browser.

<details>
<summary>View the home menu and shortcut form</summary>

![The grid menu above recent launches](./docs/assets/dotools-search.png)

![The name, keyword and URL fields and the shortcut manager button](./docs/assets/dotools-shortcut.png)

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

**If the first launch is blocked**　Proceed only if you trust the release, downloaded it from this repository and verified the archive. Verification does not establish safety. Stop if verification fails, the system reports malware or damage, or device policy blocks the app. Keep system protections enabled and contact the maintainer or your administrator.

- **macOS**　Move `DoTools.app` to Applications and double-click it once. For an unidentified developer or missing notarization warning, go to System Settings → Privacy & Security. Find DoTools in the Security section, choose **Open Anyway**, then confirm **Open**. See [Apple’s instructions](https://support.apple.com/en-us/102445) and [example screenshot for macOS Sequoia](https://cdsassets.apple.com/live/7WUAS350/images/macos/sequoia/macos-sequoia-system-settings-privacy-and-security-open-app-anyway.png).
- **Windows**　For a Microsoft Defender SmartScreen warning about an unrecognized app, select **More info** and check that the file is `dotools.exe`. This unsigned preview shows an unknown publisher. If you trust the download, choose **Run anyway**. Stop if that option is unavailable. See [Microsoft’s SmartScreen guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation).

These vendor instructions are examples. Wording and available buttons vary by OS version and device policy.

Each package includes a CycloneDX inventory of normal Cargo dependencies in `sbom.cdx.json`. Look in the extracted folder on Windows or `DoTools.app/Contents/Resources/` on macOS.

<details>
<summary>Build the current source to try the new interface</summary>

```bash
git clone https://github.com/liangmang-ai/dotools.git
cd dotools
cargo build --release --locked
./target/release/dotools
```

</details>

### 2. First Action Without AI

The launcher opens ready to type at a standard width of 800 points. It adjusts its height to fit the contents and stays in place. Use `Ctrl+Tab` to switch pages.

Choose **Grid menu → Settings → Language** (四格菜单 → 设置 → 语言) to switch between System, 简体中文 and English. The change takes effect immediately.

1. Press **`Alt + Space`**. If another app uses the shortcut, open Settings from the tray menu, enter a new combination such as `Ctrl+Shift+K` in the launcher hotkey field and press Enter.
2. Type `=12*34` to see `408`, then press `Enter` to copy.
3. Search apps and Desktop files with keywords or Chinese/pinyin initials. Use the arrow keys and Enter or left-click a result to open it. Clear the query to see up to 16 recent launch requests in two rows of eight, newest first. Right-clicking opens no menu.
4. Choose **Grid menu → Shortcuts** (快捷指令). Fill in the name, keyword and HTTPS URL, then press Enter. Choose **Manage** (管理指令) to inspect, disable or restore existing items.

Select a file to copy its full path with `Alt+C`, reveal it with `Alt+R`, or choose an app on Windows with `Alt+O`. Windows may accept the request before you cancel the app chooser. Hold Ctrl (Cmd on macOS) to show result numbers. Use Tab or Ctrl+K on a file to reach its actions and Esc to return.

In **Settings → Files and folders**, review indexed locations, set aliases for local paths and clear references to missing items. Clearing a reference leaves the file alone. **Settings → App and shortcut hotkeys** lets you bind individual items. Review a changed target before rebinding it.

#### Pasting content and using extensions

Paste text into Search to calculate, copy uppercase text or trim whitespace, even with clipboard history off. Paste one local file to copy its path or reveal it. Image tools are currently unavailable. Pasting an image does not upload it or install anything.

Press `Ctrl+Shift+E` or choose **Extensions** after an empty search result. Preview a bundled template offline before installing it. Once enabled, try `ghfind rust` or `rsfind serde`, check the destination and the text to be sent, then press Enter. Use **Manage** to roll back, disable or remove a shortcut. Refresh **Processes and connections** in Settings to check host memory and active MCP proxies. Disconnect a proxy from the client that started it.

### 3. One-Click AI Assistant Setup via Local MCP (Optional)

**Option A — Connect through Settings or the CLI**

- Open **Grid menu → Settings** and find Codex, Claude Desktop, Cursor or Claude Code in the AI client section. Choose **Connect** (一键接入), **Update** (更新配置) to repair a configuration or **Copy snippet** (复制片段) to configure it manually.
- When the configuration changes, DoTools keeps the original `.dotools.bak` and the three most recent UUID-suffixed copies. A `.dotools-state.json` file alongside the config records backup IDs and content fingerprints. Backups can include keys for other services. Choose to delete verified backups on removal, or use `--uninstall --delete-backups`. Review older, modified or untracked copies manually. If another program edits the configuration during installation, review the changes and retry.
- The following commands also work from a terminal.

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
   DoTools stores reminders locally and uses `jiff` for time zones and daylight saving time. Keep DoTools running for timely delivery.

   On macOS, pending authorization leaves reminders queued. If you deny notifications, due reminders are marked **Not delivered**. Daily reminders keep their next occurrence. After you grant access, pending reminders scheduled without permission and overdue by at least a day are grouped into a summary by default.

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
- **Identity and permissions**. Install or update the integration once. Each installation or newly generated snippet gets its own `--identity-slot`. On the first tool call or resource read, DoTools stores the random credential in macOS Keychain or Windows Credential Manager. Updating the path preserves the slot. Restarts retain grants, drafts and reminders. Manual configurations without a slot and one-shot CLI commands still use temporary identities. Matching a client name alone grants no access.
- **Remove and reconnect**. Quit the AI client first. Removal keeps its system credential by default. Only the slot reference and scope are retained alongside the configuration, so the same client and data profile can reconnect. Choose to delete the credential or use `--uninstall --forget-identity` to start with a new identity. This loses direct access to existing reminders and grants. Backup deletion is independent.
- **Credential check**. Keychain may prompt again after upgrading an ad-hoc signed macOS build. Choose **Check credential** in Settings to check access. See the [upgrade notes](docs/releases/unreleased.md).
- **Reconnect to a previous identity**. Call `get_diagnostics` in the new client and check the ID in `report.connected_mcp_clients`. Within ten minutes, refresh Settings in DoTools, choose **Link existing identity** on the new ID and verify both IDs before confirming. Recorded labels must match. For legacy identities without a label or connection time, check the ID in the warning. Grant permissions separately if either ID is uncertain. The next request uses the previous identity’s grants and can show reminders from both identities under those permissions. Ownership stays unchanged. **Unlink** restores the session’s original access.
- **External AI Provider Note**: DoTools itself runs zero cloud servers. However, an external cloud AI client connected over MCP may transmit authorized tool results to its own remote model provider.
- **Access controls**. History and reminder bodies require the relevant client grants. The host checks permissions, locks, arguments and revisions before local execution. Agents cannot enable shell execution or arbitrary external programs. Host-side L2 JS activation and execution remain disabled.

---

## Upgrade snapshots

Temporary database copies under `backups/` can contain plaintext clipboard and reminder data. Current builds mark incomplete `.partial` copies and clean up their SQLite sidecars after interruptions. A damaged `.db.bak` from an older build may be indistinguishable from a manual backup. Quit DoTools and review those files and their `-journal` files before removing any copies you no longer need.

## Platform & Feature Matrix (current source)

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

## Measuring performance

The [benchmark guide](./benchmarks/README.md) explains how to reproduce each measurement.

- **MCP file search** uses 10,000 temporary files and checks all returned hits. The release benchmark reports P50 and P95 for 200 queries each in Chinese, full pinyin and initials.
- **Idle memory** covers a hidden GUI that has never been opened after launch (32 seconds idle, clipboard history off) and a headless host (2 seconds idle). Memory after interactive use still needs separate measurement.
- **MCP calculator** measures the fixed request `=12*34`. **Hotkey forwarding** measures in-process events only. System delivery and first-frame rendering fall outside that timer.

---

## Data Location, Uninstall & Community

- **Data directory** defaults to `%USERPROFILE%\.dotools` on Windows and `~/.dotools` on macOS. The `--data-dir` flag takes precedence over a nonblank `DOTOOLS_DATA_DIR`. Quit DoTools and check which directory you used before backing up or uninstalling.
- Run `./dotools --safe-mode` to disable third-party plugins, or `./dotools diag` for diagnostics.
- **Uninstall**: Quit DoTools and delete the app bundle / portable folder and local data directory.
- **Docs & Governance**: [ARCHITECTURE.md](./docs/ARCHITECTURE.md) · [CONTRIBUTING.md](./CONTRIBUTING.md) · [SECURITY.md](./SECURITY.md) · [CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md) · [CHANGELOG.md](./CHANGELOG.md) · [ROADMAP.md](./ROADMAP.md)
- **License**: [Apache-2.0](./LICENSE) (third-party notices in [NOTICE](./NOTICE) and [docs/THIRD_PARTY_LICENSES.md](./docs/THIRD_PARTY_LICENSES.md)).
