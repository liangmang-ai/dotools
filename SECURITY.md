# Security Policy

## Supported versions

During development we apply security fixes to the current `main` branch. Older
commits and temporary Actions builds have no separate maintenance branch.
Include the exact commit or workflow run in a report, even if the problem only
appears on an older build. For setup help use [Discussions](https://github.com/liangmang-ai/dotools/discussions).

## Security Model

The local DoTools host enforces the following rules on `main`. The
[v0.1.0 preview](https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0)
used an earlier authorization model.

### MCP writes and execution

An authenticated AI client can create shortcuts and update, enable, disable,
delete or restore unlocked AI-created shortcuts. Valid changes take effect
immediately, without a local approval prompt. The host checks the manifest,
permissions and revision where applicable. A stale `expected_revision` blocks
a conflicting change. A matching revision only confirms the edit is current.

- **User-created shortcuts.** Writing to a `user_manual` shortcut requires
  a separate per-client grant, off by default. Granting source access alone
  does not allow edits. Review any change to a familiar shortcut before
  launching it, since its action can change while its name stays the same.
- **Locks.** A locked shortcut rejects MCP changes even from a client with
  write access. Locking a shortcut leaves its execution policy unchanged.
  To prevent execution and remote reactivation, disable it and then lock it.
- **Execution.** MCP `run_plugin` rejects a manifest that declares any high-risk
  permission. A user must trigger such a shortcut in the local launcher.
  Examples include launching an application (`launch_app`), opening a file
  (`open_path`) and setting clipboard text (`clipboard_set`). Only HTTPS links
  and notifications (`notify`) qualify as low-risk permissions. Notifications
  also require the client's reminder write grant and OS support.
- **Separate tools.** The MCP `clipboard_write` tool can replace system
  clipboard text when explicitly enabled for that client. This grant is off
  by default and independent of clipboard history, read access and the
  `run_plugin` restriction.
- **Global read-only mode.** Enable it in Settings or set
  `DOTOOLS_MCP_READ_ONLY=1` or `DOTOOLS_MCP_ALLOW_WRITES=0` on the host to
  block new MCP writes and execution across all clients. Permitted reads,
  `test_plugin` simulations and local launcher actions remain available.
- **Recovery.** Use `get_activity` to identify a retained revision and
  `restore_plugin` to restore it as a new revision. The same write checks
  apply. Restoring a configuration cannot recall a notification, close an
  opened application or undo other external effects.

### Local boundaries

- The host verifies the local IPC peer using Unix socket credentials on macOS
  or a current-user pipe ACL and peer identity checks on Windows.
- Clipboard history is off by default. Capture skips recognized sensitive
  markers. Detection depends on the OS and the application that made the copy.
- The host does not activate JavaScript plugins. The separate offline
  `dotools-plugin-worker` limits the QuickJS heap to 32 MiB and script
  execution to three seconds.

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub Issues.**

Instead, please use GitHub's **Private Vulnerability Reporting** ("Security" tab -> "Report a vulnerability") on `https://github.com/liangmang-ai/dotools/security/advisories/new`.

Please include:
- Affected OS, architecture, and DoTools version/commit
- Minimal reproduction steps or proof-of-concept manifest/MCP payload
- Potential impact on local privilege boundary, privacy grants, or plugin sandbox

We aim to acknowledge reports within 72 hours and publish coordinated fixes with credit to reporters.
