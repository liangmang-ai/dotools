# DoTools

<p align="center">
  <strong>Pure-Rust, Zero-Server, Local-First Desktop Launcher & Authoritative Local MCP Host (macOS & Windows)</strong>
</p>

<p align="center">
  <a href="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml"><img src="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-Edition%202024-orange.svg" alt="Rust">
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows-lightgrey.svg" alt="Platforms">
</p>

<p align="center">
  <a href="./README.md">中文文档</a> | English
</p>

---

**DoTools** is an open-source (Apache-2.0), local-first, zero-server desktop launcher and AI-native automation platform written in pure Rust with **GPUI 0.3**.

Unlike Electron-based launchers, DoTools ships as a single native GPU-rendered process with **~25 MiB macOS Physical Footprint** when tray-resident (`--hidden`, and a **7.9 MiB** compressed macOS release tarball), while exposing a **single-host local MCP server (`dotools mcp`)** so AI coding agents (Codex, Claude Desktop, Cursor) can safely create persistent local shortcuts, OS reminders, and declarative multi-step workflows — with mandatory human-in-the-loop approval inside the native UI for high-risk actions.

## Key Capabilities

- **Native Low-Footprint Performance**: Pure Rust + GPUI 0.3 (`font-kit`), 1 process, sub-millisecond event-driven hotkey forwarding (**0.118 ms P95**), and **1.02–2.10 ms P95** Chinese/Pinyin search across 10,000 filenames.
- **Authoritative Local MCP (`4 Resources + 23 Tools`)**: Strict compile-time isolation (`dotools-mcp` has zero dependency on `dotools-core` or `dotools-storage`); communicates strictly over OS-verified local IPC (macOS UDS UID/PID, Windows Named Pipe current-user DACL + SID/PID).
- **L1 Declarative & L2 QuickJS Worker Foundations**: Strict JSON Schema 2020-12 validation, full end-to-end L1 shortcut/workflow lifecycle with zero-side-effect `test_plugin` dry runs, isolated `dotools-plugin-worker` QuickJS subprocess (32 MiB JS runtime heap cap / 3s timeout), 1:1 [TypeScript SDK](./sdk/dotools.d.ts), and `dotools plugin init | validate | dev | pack` (end-to-end L2 bundle installation and code-level approval are planned for M2; see [ROADMAP.md](./ROADMAP.md)).
- **Conservative Privacy Defaults**: Clipboard history disabled by default with fail-closed sensitive marker filtering; history-isolated search for unauthorized MCP clients.

## Same-Machine Benchmark (macOS `x86_64`)

Measured on the same macOS `x86_64` host using [`benchmarks/benchmark.py`](./benchmarks/benchmark.py) across full process trees (see methodology in [benchmarks/README.md](./benchmarks/README.md)):

| Metric | **DoTools GUI** (Rust + GPUI 0.3) | **DoTools Headless** | **ZTools v3.3.0** (Electron, cold start) | **uTools** (Electron, resident) |
|---|---:|---:|---:|---:|
| Compressed Archive | **7.9 MiB** (`.tar.gz`) | same | 97.35 MiB (`.zip`) | Official installer |
| Installed `.app` Size | **21 MiB** | 19.41 MiB raw bins | 228 MiB | 279.09 MiB |
| Active Processes | **1** | **1** | 4 | 7 |
| Total Process Tree RSS | **40.69 MiB** | **8.19 MiB** | 336.35 MiB | 274.37 MiB |
| Total `phys_footprint` | **25.24 MiB** | **3.78 MiB** | 180.00 MiB | 448.20 MiB |

## Quick Start

```bash
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
./scripts/ci-check.sh
cargo build --release --locked
./target/release/dotools
```

MCP client configuration — **Codex (`~/.codex/config.toml`)**:

```toml
[mcp_servers.dotools]
command = "/path/to/dotools"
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

## Community & License

- [CONTRIBUTING.md](./CONTRIBUTING.md) · [SECURITY.md](./SECURITY.md) · [CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md) · [CHANGELOG.md](./CHANGELOG.md) · [ROADMAP.md](./ROADMAP.md)
- Licensed under [Apache-2.0](./LICENSE) (third-party notices in [NOTICE](./NOTICE) and [docs/THIRD_PARTY_LICENSES.md](./docs/THIRD_PARTY_LICENSES.md)).
