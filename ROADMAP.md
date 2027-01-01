# DoTools Roadmap

## M1 (Current — v0.1.0)
- Pure-Rust GPUI 0.3 floating launcher (macOS & Windows) with Chinese IME, tray, and event-driven global hotkey
- Local single-host authoritative MCP (`4 Resources + 23 Tools`)
- Fast app/file search (Chinese/full pinyin/initials) + Recent History & Pinned items + Instant calculator/UUID/timestamp
- 3D Reminders with `jiff` IANA TZDB/DST, Clipboard History (explicit opt-in + fail-closed sensitive exclusion)
- L1 declarative shortcuts & A/B workflows, L2 QuickJS isolated worker (`dotools-plugin-worker`), CLI (`init|validate|dev|pack`), TypeScript SDK
- Dual-platform CI, automated release packaging, and reproducible benchmark suite

## M2 (v0.2.0 — Next)
- Native OS scheduled notification registration & interactive click-action callbacks (macOS `UNUserNotificationCenter` / Windows Toast)
- Tier-2 OS search bridges (macOS Spotlight `MDQuery` / Windows Search Indexer)
- Verified target-bound safe paste execution & clipboard image history with tiered thumbnail cache
- Managed per-client MCP pairing tokens (replacing self-reported client labels for stronger same-user multi-client isolation)
- Interactive L2 QuickJS `ViewSpec` rendering inside GPUI sub-views (List/Detail/Form) & worker pooling
- Homebrew Cask & WinGet package manager manifests, Apple notarization & Windows Authenticode signing

## M3 (v0.3.0+)
- Community plugin registry index (static Git-backed metadata + SHA-256 verification, still zero-server)
- Optional local OCR / screenshot annotation plugin & richer developer hot-reload inspector
- 24-hour multi-DPI & memory stability soak benchmarks on macOS (Apple Silicon + Intel) and Windows 11
