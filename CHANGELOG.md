# Changelog

All notable changes to DoTools are documented in this file.

## [0.1.0] - 2027-01-02 (Developer Preview)

[Download v0.1.0](https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0) · [Installation and verification](./docs/releases/v0.1.0.md)

This preview includes Windows x64 and macOS arm64 and x64 archives with SHA-256 checksums, GitHub build provenance and CycloneDX dependency inventories. The macOS app uses an ad-hoc signature without Developer ID or notarization. Windows executables are unsigned.

### Fixed
- Restored launcher keyboard navigation, text editing, and approval controls for long requests.
- Rechecked client pairing and privacy grants for in-flight requests, and kept clipboard history disabled by default.
- Improved reminder recovery, workflow notification reporting and Windows IPC restarts.


### Added
- **Pure-Rust GPUI 0.3 Launcher UI (`dotools-ui`)**: Centered floating launcher with `font-kit` native text rendering, explicit Win32 `ShowWindow` hide/restore on Windows, `EntityInputHandler` CJK IME composition protection, 5-layer `Esc` dismiss, Actions Panel (`Tab` / `Cmd+K`), Quick Shortcut creation form, Clipboard History view, Reminders view, Native Approval Center with candidate action/permission diff preview, and Diagnostics view.
- **Event-Driven Global Hotkey & System Tray**: Dedicated OS event forwarding thread (`Alt+Space` default, sub-millisecond forwarding latency) and native tray menu with 30s long-hide cache trimming.
- **Local Single-Host Authoritative MCP (`dotools mcp`)**: `rmcp 3.17.1` stdio proxy exposing 4 Resources and 24 Tools with strict compile-time isolation from `dotools-core`/`dotools-storage`, supporting `--auto-wake` into hidden tray GUI host, one-click AI client installer (`dotools mcp install | status | snippet` for Codex, Claude Desktop, Cursor, and Claude Code with `.dotools.bak` backups), a native GPUI `MCP` integration & per-client privacy grants panel, and a persisted global MCP read-only switch (`DOTOOLS_MCP_READ_ONLY=1` / `DOTOOLS_MCP_ALLOW_WRITES=0` env override).
- **Search & Instant Built-ins (`dotools-search`, `dotools-core`)**: Chinese full-pinyin and initials matching (10k Chinese filenames P95 < 2.2 ms in Release), Recent History & Pinned items, anti-jump selection lock, history-isolated MCP search, plus instant calculator, UUID, and timestamp tools.
- **Three-Dimensional Reminder Scheduler**: Definition / Occurrence / OS Permission state tracking with `jiff` full IANA TZDB & DST support, single-item atomic claiming, single-transaction recurrence rescheduling, and idempotent creation.
- **Plugin System L1 & L2 Worker Foundations (`dotools-plugin`, `dotools-cli`)**: Strict JSON Schema 2020-12 validation, full end-to-end L1 declarative shortcuts & A/B-tier multi-step workflows, isolated QuickJS `dotools-plugin-worker` subprocess (32 MiB JS runtime heap cap / 3s timeout), TypeScript SDK (`sdk/dotools.d.ts`), official examples, and `dotools plugin init | validate | dev | pack` (end-to-end L2 bundle installation & code-level approval are slated for M2).
- **Cross-Platform Hardening (macOS & Windows)**: Windows Named Pipe explicit current-user DACL + peer SID/PID verification, Windows `GetDiskFreeSpaceExW` disk guard, Windows `QueryFullProcessImageNameW` foreground executable detection, macOS atomic `changeCount`-bracketed fail-closed clipboard protection.
- **Packaging, License Compliance, CI & Benchmarks**: Dual-platform GitHub Actions CI (`macos-latest` + `windows-latest` + `cargo-deny`), automated `release.yml`, packaging scripts generating complete `THIRD_PARTY_NOTICES.txt` (`package-macos.sh`, `package-windows.ps1`), and cross-platform `benchmarks/benchmark.py` with verified DoTools vs ZTools vs uTools macOS comparison.
