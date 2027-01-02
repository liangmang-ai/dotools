# DoTools Roadmap

## Current source (unreleased)
- The 800-point launcher opens ready to type and shows up to 16 recent launches, newest first. The grid menu opens shortcuts, reminders, clipboard history and settings.
- Local MCP exposes `4 Resources + 25 Tools`, including `get_activity` for recent runs, audit events and retained revisions. Validated actions run directly under per-client permissions, revision checks and the host read-only switch.
- Configured AI clients can keep their identity across restarts using macOS Keychain or Windows Credential Manager.

## M1 (v0.1.0 Developer Preview)
- Pure-Rust GPUI 0.3 floating launcher (macOS & Windows) with Chinese IME, tray, and event-driven global hotkey
- Local MCP with `4 Resources + 24 Tools` and a separate approval screen
- Fast app/file search (Chinese/full pinyin/initials) + Recent History + Instant calculator/UUID/timestamp
- Reminders with separate definition, occurrence, and OS permission tracking (`jiff` IANA TZDB/DST) + Clipboard History (explicit opt-in + fail-closed sensitive exclusion)
- L1 declarative shortcuts & A/B workflows (full end-to-end), L2 QuickJS isolated worker (`dotools-plugin-worker`), CLI (`init|validate|dev|pack`), TypeScript SDK
- Dual-platform CI (with `cargo-deny`), automated release packaging with complete `THIRD_PARTY_NOTICES.txt`, and reproducible benchmark suite

## M2 (v0.2.0 — Next)
- [ ] Migrate direct `chrono` dependencies to `jiff` (#113). Preserve RFC 3339 IPC and SQLite timestamps, fractional precision and DST behavior. Test existing profiles, check remaining transitive users with `cargo tree -i chrono` and remove the `RUSTSEC-2026-0543` exception once the dependency graph is clear.
- End-to-end L2 JS bundle installation (`dotools plugin install`) with code-level approval diff preview, immutable JS entry snapshots, interactive GPUI `ViewSpec` rendering (List/Detail/Form) & worker pooling
- Native OS scheduled notification registration & interactive click-action callbacks (macOS `UNUserNotificationCenter` / Windows Toast)
- Tier-2 OS search bridges (macOS Spotlight `MDQuery` / Windows Search Indexer)
- Verified target-bound safe paste execution & clipboard image history with tiered thumbnail cache
- Homebrew Cask & WinGet package manager manifests, Apple notarization & Windows Authenticode signing

## M3 (v0.3.0+)
- Community plugin registry index (static Git-backed metadata + SHA-256 verification, still zero-server)
- Optional local OCR / screenshot annotation plugin & richer developer hot-reload inspector
- 24-hour multi-DPI & memory stability soak benchmarks on macOS (Apple Silicon + Intel) and Windows 11
