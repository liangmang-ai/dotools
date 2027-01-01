# Third-Party License Compliance Audit

DoTools itself is licensed under the **Apache License 2.0** (`LICENSE`).
Below is the license compatibility review of key direct crates used across the workspace:

| Crate | Version | License | Compatibility with Apache-2.0 | Notes |
|---|---:|---|---|---|
| `gpui` / `gpui_platform` | 0.3.0 | Apache-2.0 | Compatible | Native GPU UI framework |
| `rmcp` | 3.17.1 | Apache-2.0 | Compatible | Official Rust MCP SDK |
| `rusqlite` | 0.44.0 | MIT (bundled SQLite: Public Domain) | Compatible | Local zero-server storage |
| `rquickjs` | 0.15.0 | MIT (QuickJS: MIT) | Compatible | Isolated L2 JS plugin worker |
| `nucleo-matcher` | 0.3.1 | MPL-2.0 | Compatible (file-level weak copyleft) | Unmodified crate dependency; MPL-2.0 notice preserved |
| `pinyin` | 0.11.0 | MIT | Compatible | Chinese full-pinyin & initials matching |
| `tokio` | 1.x | MIT | Compatible | Async runtime |
| `interprocess` | 2.4.11 | 0BSD OR Apache-2.0 | Compatible | Cross-platform UDS & Windows Named Pipes |
| `jsonschema` | 0.68.0 | MIT | Compatible | `default-features = false` (no remote `$ref`) |
| `global-hotkey` / `tray-icon` | 0.11.0 / 0.29.0 | MIT OR Apache-2.0 | Compatible | Cross-platform hotkey & system tray |
| `arboard` | 3.7.0 | MIT OR Apache-2.0 | Compatible | Cross-platform clipboard access |
| `notify` / `notify-rust` | 9.0.1 / 4.19.1 | CC0 / MIT OR Apache-2.0 | Compatible | File watcher & OS notifications |
| `clap` | 4.6.10 | MIT OR Apache-2.0 | Compatible | Unified CLI parser |
| `chrono` / `serde` / `serde_json` / `thiserror` / `uuid` / `sha2` / `hex` | latest | MIT OR Apache-2.0 | Compatible | Standard Rust ecosystem crates |

> Reminder for binary distributions: include Apache-2.0 `LICENSE` and MPL-2.0 attribution for `nucleo-matcher`.
