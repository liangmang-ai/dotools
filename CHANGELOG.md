# Changelog

All notable changes to DoTools are documented in this file.

## [Unreleased]

### Changed
- The 800-point launcher opens directly into search with larger icons and text. The home grid shows up to 16 recent launches. The grid menu leads to Shortcuts, Clipboard, Reminders and Settings. Shortcut and reminder fields support inline editing.
- Settings brings together the language, launch hotkey, login behavior, AI client setup, read-only mode, permissions and advanced diagnostics. Switch between the system language, Simplified Chinese and English without restarting.
- Permitted local actions take effect after validation. The host still checks locks, access, revision conflicts and read-only mode. Use the shortcut manager to disable an item or restore a saved version.

### Removed
- Removed the launcher item menu, individual removal from Recents and window dragging. Search results and the plugin SDK now use the same simplified item format.

### Added
- MCP exposes 4 Resources + 25 Tools. Use `get_activity` to inspect recent runs and audit events for the caller and to check retained revisions for a plugin.
- Each configured MCP identity can persist through the operating system's credential store.

## [0.1.0] - 2027-01-02 (Developer Preview)

[Download v0.1.0](https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0) · [Installation and verification](./docs/releases/v0.1.0.md)

This preview includes Windows x64 and macOS arm64 and x64 archives with SHA-256 checksums, GitHub build provenance and CycloneDX dependency inventories. The macOS app uses an ad-hoc signature without Developer ID or notarization. Windows executables are unsigned.

### Fixed
- Restored launcher keyboard navigation, text editing, and approval controls for long requests.
- Rechecked client pairing and privacy grants for in-flight requests, and kept clipboard history disabled by default.
- Improved reminder recovery, workflow notification reporting and Windows IPC restarts.


### Added
- **Pure-Rust GPUI 0.3 Launcher UI (`dotools-ui`)**: Centered floating launcher with `font-kit` native text rendering, explicit Win32 `ShowWindow` hide/restore on Windows, `EntityInputHandler` CJK IME composition protection, `Esc` dismissal, Quick Shortcut creation form, Clipboard History view, Reminders view, Native Approval Center with candidate action/permission diff preview, and Diagnostics view.
- A dedicated thread forwards global hotkey events (`Alt+Space` by default). The launcher trims cached data after 30 seconds in the background.
- **Local Single-Host Authoritative MCP (`dotools mcp`)**: `rmcp 3.17.1` stdio proxy exposing 4 Resources and 24 Tools with strict compile-time isolation from `dotools-core`/`dotools-storage`, supporting `--auto-wake` into hidden tray GUI host, one-click AI client installer (`dotools mcp install | status | snippet` for Codex, Claude Desktop, Cursor, and Claude Code with `.dotools.bak` backups), a native GPUI `MCP` integration & per-client privacy grants panel, and a persisted global MCP read-only switch (`DOTOOLS_MCP_READ_ONLY=1` / `DOTOOLS_MCP_ALLOW_WRITES=0` env override).
- Search supports Chinese characters, pinyin and initials, recent launches, selection locking, history-isolated MCP queries, calculations, UUIDs and timestamps.
- **Three-Dimensional Reminder Scheduler**: Definition / Occurrence / OS Permission state tracking with `jiff` full IANA TZDB & DST support, single-item atomic claiming, single-transaction recurrence rescheduling, and idempotent creation.
- **Plugin System L1 & L2 Worker Foundations (`dotools-plugin`, `dotools-cli`)**: Strict JSON Schema 2020-12 validation, full end-to-end L1 declarative shortcuts & A/B-tier multi-step workflows, isolated QuickJS `dotools-plugin-worker` subprocess (32 MiB JS runtime heap cap / 3s timeout), TypeScript SDK (`sdk/dotools.d.ts`), official examples, and `dotools plugin init | validate | dev | pack` (end-to-end L2 bundle installation & code-level approval are slated for M2).
- **Cross-Platform Hardening (macOS & Windows)**: Windows Named Pipe explicit current-user DACL + peer SID/PID verification, Windows `GetDiskFreeSpaceExW` disk guard, Windows `QueryFullProcessImageNameW` foreground executable detection, macOS atomic `changeCount`-bracketed fail-closed clipboard protection.
- GitHub Actions checks macOS and Windows builds and dependency policies. The release workflow packages third-party notices. See the [benchmark guide](./benchmarks/README.md) for measured workloads and their limits.
