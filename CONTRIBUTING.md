# Contributing to DoTools

Thank you for your interest in contributing to **DoTools**!

## Development Prerequisites

- Rust stable toolchain (Edition 2024, `rustfmt`, `clippy`)
- Python 3.10+ (for `scripts/ci-check.sh` and `benchmarks/benchmark.py`)
- macOS 13+ (Command Line Tools sufficient; `runtime_shaders` enabled) or Windows 10/11 (MSVC toolchain)

## Local Verification Checklist

Before opening a pull request, please ensure all checks pass cleanly:

```bash
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
./scripts/ci-check.sh
python3 -m unittest benchmarks/test_benchmark.py
```

## Architectural Invariants

1. **Single Authoritative Host**: `dotools-mcp` MUST ONLY depend on `dotools-protocol` and `dotools-platform` (never `dotools-core` or `dotools-storage`). Verified automatically by `scripts/ci-check.sh`.
2. **Conservative Privacy Defaults**: Clipboard history is disabled by default and must never capture sensitive/concealed OS markers. Unauthorized MCP clients must never see history weights or reminder bodies.
3. **Human-in-the-Loop Approvals**: High-risk plugin permissions and deletions must always be approved inside the native GPUI UI, never bypassed via MCP.
4. **Zero-Server Local-First**: Core capabilities must remain 100% functional offline.

## Submitting Community Plugins

Use the built-in CLI to scaffold, validate, and test your plugin:

```bash
dotools plugin init ./my-plugin --kind shortcut   # or workflow / js
dotools plugin validate ./my-plugin
dotools plugin pack ./my-plugin --out ./my-plugin.bundle.json
```

See [examples/plugins/](./examples/plugins/) and [sdk/dotools.d.ts](./sdk/dotools.d.ts) for reference implementations.

## License

By contributing to DoTools, you agree that your contributions will be licensed under the Apache License, Version 2.0.
