# Security Policy

## Supported versions

During development we apply security fixes to the current `main` branch. Older
commits and temporary Actions builds have no separate maintenance branch.
Include the exact commit or workflow run in a report, even if the problem only
appears on an older build. For setup help use [Discussions](https://github.com/liangmang-ai/dotools/discussions).

## Security Model

DoTools is a **local-first, zero-server** desktop launcher and authoritative MCP host. Key security boundaries include:

1. **OS-Verified Local IPC**: Unix domain sockets (`0700` user directory + peer UID/PID check) on macOS/Unix and Named Pipes with explicit current-user DACL + peer SID/PID verification on Windows.
2. **Native UI Approval Gate**: High-risk plugin permissions (`launch_app`, `fs_read`, `fs_write`, `http`, `clipboard_read`, `clipboard_write`) and plugin deletion always require explicit user confirmation inside the native GPUI UI.
3. **Process-Isolated L2 JS Worker**: JavaScript plugins run strictly inside `dotools-plugin-worker` (QuickJS) with 32 MiB memory and 3s wall-time caps, never in-process inside the host.
4. **Fail-Closed Sensitive Clipboard Protection**: Password manager concealed/transient markers are skipped atomically before capture.

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub Issues.**

Instead, please use GitHub's **Private Vulnerability Reporting** ("Security" tab -> "Report a vulnerability") on `https://github.com/liangmang-ai/dotools/security/advisories/new`.

Please include:
- Affected OS, architecture, and DoTools version/commit
- Minimal reproduction steps or proof-of-concept manifest/MCP payload
- Potential impact on local privilege boundary, privacy grants, or plugin sandbox

We aim to acknowledge reports within 72 hours and publish coordinated fixes with credit to reporters.
