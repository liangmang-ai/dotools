# Changelog

All notable changes to DoTools are documented in this file.

## [0.1.0] - Unreleased (M1 Initial Open-Source Release)

### Added
- **Pure-Rust GPUI 0.3 Launcher UI (`dotools-ui`)**: Centered floating launcher with `font-kit` native text rendering, explicit Win32 `ShowWindow` hide/restore on Windows, `EntityInputHandler` CJK IME composition protection, 5-layer `Esc` dismiss, Actions Panel (`Tab` / `Cmd+K`), Quick Shortcut creation form, Clipboard History view, Reminders view, Native Approval Center with candidate action/permission diff preview, and Diagnostics view.
- **Event-Driven Global Hotkey & System Tray**: Dedicated OS event forwarding thread (`Alt+Space` default, sub-millisecond forwarding latency) and native tray menu with 30s long-hide cache trimming.
- **Local Single-Host Authoritative MCP (`dotools mcp`)**: `rmcp 3.17.1` stdio proxy exposing 4 Resources and 23 Tools with strict compile-time isolation from `dotools-core`/`dotools-storage`, supporting `--auto-wake` into hidden tray GUI host.
- **Search & Instant Built-ins (`dotools-search`, `dotools-core`)**: Chinese full-pinyin and initials matching (10k Chinese filenames P95 < 2.2 ms in Release), Recent History & Pinned items, anti-jump selection lock, history-isolated MCP search, plus instant calculator, UUID, and timestamp tools.
- **Three-Dimensional Reminder Scheduler**: Definition / Occurrence / OS Permission state tracking with `jiff` full IANA TZDB & DST support, single-item atomic claiming, single-transaction recurrence rescheduling, and idempotent creation.
- **Plugin System L1 & L2 Worker Foundations (`dotools-plugin`, `dotools-cli`)**: Strict JSON Schema 2020-12 validation, full end-to-end L1 declarative shortcuts & A/B-tier multi-step workflows, isolated QuickJS `dotools-plugin-worker` subprocess (32 MiB JS runtime heap cap / 3s timeout), TypeScript SDK (`sdk/dotools.d.ts`), official examples, and `dotools plugin init | validate | dev | pack` (end-to-end L2 bundle installation & code-level approval are slated for M2).
- **Cross-Platform Hardening (macOS & Windows)**: Windows Named Pipe explicit current-user DACL + peer SID/PID verification, Windows `GetDiskFreeSpaceExW` disk guard, Windows `QueryFullProcessImageNameW` foreground executable detection, macOS atomic `changeCount`-bracketed fail-closed clipboard protection.
- **Packaging, License Compliance, CI & Benchmarks**: Dual-platform GitHub Actions CI (`macos-latest` + `windows-latest` + `cargo-deny`), automated `release.yml`, packaging scripts generating complete `THIRD_PARTY_NOTICES.txt` (`package-macos.sh`, `package-windows.ps1`), and cross-platform `benchmarks/benchmark.py` with verified DoTools vs ZTools vs uTools macOS comparison.
