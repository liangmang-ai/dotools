# DoTools Architecture & Security Boundaries

> **Repository**: [liangmang-ai/dotools](https://github.com/liangmang-ai/dotools)  
> **Rust Toolchain Baseline**: Edition 2024, `gpui 0.3.0` + `gpui_platform 0.3.0` (`runtime_shaders`, `font-kit`)

---

## 1. Cargo Workspace Layout & Unidirectional Dependency Graph

```text
dotools/
├── Cargo.toml                         # Workspace root + pinned internal crate versions
├── LICENSE / NOTICE                   # Apache-2.0 + third-party attributions
├── README.md / README_EN.md           # Bilingual quick start, MCP setup & benchmarks
├── docs/
│   ├── PRD.md                         # Product requirements specification
│   ├── ARCHITECTURE.md                # Architecture & security invariants (this document)
│   └── THIRD_PARTY_LICENSES.md        # Third-party license compatibility audit
├── examples/plugins/                  # Official examples (dotools-repo, review-issues, temperature-converter)
├── sdk/dotools.d.ts                   # L2 QuickJS/TypeScript plugin protocol types
├── benchmarks/                        # Cross-platform reproducible benchmark suite
├── scripts/                           # CI checks, packaging scripts, notice generator
├── crates/
│   ├── dotools-protocol/              # 1. Domain models, JSON Schema 2020-12 strict parser, UI/IPC/MCP contracts
│   ├── dotools-storage/               # 2. SQLite WAL, migrations, atomic revision activation, clipboard/reminders/audit
│   ├── dotools-platform/              # 3. macOS & Windows OS backends (apps, notifications, clipboard, verified IPC)
│   ├── dotools-search/                # 4. Tier-1 search, Chinese/pinyin fuzzy matching (nucleo + pinyin), frecency
│   ├── dotools-plugin/                # 5. L1 declarative engine, policy/revisions, dry-run simulation, L2 QuickJS worker
│   ├── dotools-core/                  # 6. Single authoritative host `AppService`, reminders, built-ins, IPC server
│   ├── dotools-mcp/                   # 7. `rmcp` stdio proxy forwarding strictly over verified local IPC
│   ├── dotools-ui/                    # 8. GPUI 0.3 native floating launcher, CJK IME, tray & event-driven hotkey
│   └── dotools-cli/                   # 9. Plugin developer CLI (`init`, `validate`, `dev`, `pack`)
└── apps/
    └── dotools/                       # 10. Unified binaries (`dotools` + `dotools-plugin-worker`)
```

### Strict Dependency Direction (Enforced in CI)

- `dotools-protocol` → zero internal crate dependencies
- `dotools-storage` → `dotools-protocol`
- `dotools-platform` → `dotools-protocol`
- `dotools-search` → `dotools-protocol`, `dotools-platform`
- `dotools-plugin` → `dotools-protocol`, `dotools-storage`, `dotools-platform`
- `dotools-core` → `dotools-protocol`, `dotools-storage`, `dotools-platform`, `dotools-search`, `dotools-plugin`
- `dotools-mcp` → `dotools-protocol`, `dotools-platform` (**compile-time forbidden from depending on `dotools-core` or `dotools-storage`**; verified by `scripts/ci-check.sh`)
- `dotools-ui` → `dotools-protocol`, `dotools-core`
- `dotools-cli` → `dotools-protocol`, `dotools-platform`
- `apps/dotools` → assembles `dotools` binary and standalone `dotools-plugin-worker` subprocess binary

---

## 2. Core Trust Boundaries & Invariants

### 2.1 Single Authoritative Host & Verified Local IPC
- `dotools mcp` is a thin `stdio` proxy. It never opens SQLite or mutates plugin state directly.
- Every MCP request is forwarded over OS-authenticated local IPC to the single running `dotools` host:
  - **macOS**: Unix Domain Socket inside a `0700` owner-verified directory (`0600` socket) with OS peer UID/PID checks.
  - **Windows**: Named Pipe with an explicit current-user DACL and bidirectional peer PID + process-token SID verification.
- The local OS user account remains the outer trust boundary. Installed configurations use a separate OS credential slot. The client ID binds the credential, user and label across restarts. The transport verifies each peer PID. Without a slot, each launch uses a fresh in-memory credential. Only the derived ID is persisted. A label alone cannot restore a credential. This also applies to one-shot CLI clients.
- Before granting access, compare the ID in the target client's `get_diagnostics` result with the native permissions panel. A recently connected proxy can be associated with an existing same-label identity only by explicit confirmation in that panel. The audited link grants the previous identity's authorization and data access on subsequent requests. Removing it invalidates existing sessions at their next request. The global read-only guard remains independent. This protects IPC isolation, while processes with direct access to host memory or the SQLite store remain outside the threat model.

#### IPC compatibility and upgrades

The proxy sends its maximum `protocol_version` and inclusive `supported_versions` range. The host returns its range and the highest common version. Both peers reject empty intersections, invalid ranges and inconsistent selections before accepting commands. A missing range denotes the single declared version. The authenticated protocol starts at v2. Version 1 cannot be selected because it has no proxy credential. Restart DoTools and then the AI client after an incompatible upgrade. Never replay a failed write as part of negotiation.

Increment `IPC_PROTOCOL_VERSION` for a new required field, incompatible wire shape, changed command semantics, or a stricter authentication requirement. Set the minimum supported version to the oldest safe implementation that is still exercised by interoperability tests. Optional fields with backwards-compatible defaults need no version bump. The application and MCP specification versions are independent.

### 2.2 Strict Manifest Validation (`dotools-protocol`)
- `parse_strict_plugin_bytes` enforces UTF-8, maximum payload size (256 KiB), maximum nesting depth (32), duplicate object-key rejection via custom `serde::de::Visitor`, offline JSON Schema Draft 2020-12 validation (no remote `$ref`), URL scheme checks, path traversal prevention, and step/timeout bounds.
- Host-managed metadata (`origin`, `locked`, `active_revision`, `approved_permissions`, `content_hash`) is stored solely in SQLite and never trusted from manifest payloads.

### 2.3 Atomic Storage & Immutable Revisions (`dotools-storage`)
- At startup and every 24 hours, the host expires terminal operations and retry keys after 30 days, and audit entries, decided legacy approvals and finished reminder attempts after 180 days. It keeps the latest three attempts per reminder to preserve delivery status and retry limits. Inactive MCP identities expire after 90 days only when unpaired, unused and still on default grants. The daily pass retries cleanup of verified migration backups left behind after an upgrade.
- Expired drafts protected by a lock, takeover or pending review are retained. Each plugin keeps the latest 20 revision rows and 20 distinct snapshot files, plus active, review and draft references. Rollback can cross gaps left by retention. Clipboard size and age limits apply at startup, on policy changes and every five minutes. Pinned entries remain even if they exceed the limit.
- SQLite runs in WAL mode with `IMMEDIATE` write transactions, mandatory optimistic concurrency (`expected_revision`) on updates, and paired `(client_id, idempotency_key)` deduplication with `IdempotencyConflict` detection.
- Immutable revision snapshots are written exclusively (`create_new(true)`) and `fsync`'d under `store/revisions/<plugin_id>/rev_<n>/plugin.json` before SQLite activation; rollback guards clean up partial files if persistence fails.
- Startup retires legacy pending requests without executing them and sweeps orphaned candidates.
- The reminder worker sleeps until the next active occurrence or a committed schedule change. It checks the wall clock at least once a minute with upcoming reminders and every five minutes when idle. Errors and overdue notifications awaiting permission retry after five seconds.

### 2.4 Plugin Security & Runtime Scope (`dotools-plugin`, `dotools-core`)
- **L1 declarative shortcuts and workflows**. Permitted local actions apply immediately after schema, binding, lock, permission and revision checks. The global read-only switch blocks MCP mutations and execution. Use `get_activity` for scoped runs, audit events and retained revision metadata. `restore_plugin` restores a configuration, without reversing external effects. AI cannot enable `shell_exec` or `local_program`.
- **Zero-Side-Effect Dry Run (`test_plugin`)**: Simulates actions against a fresh `MockActionSink` without persisting operations or side effects.
- **L2 Isolated QuickJS Worker (`dotools-plugin-worker`)**: Runs in a separate child process with a 32 MiB QuickJS runtime heap cap, 512 KiB stack cap, 3-second interrupt deadline, and bounded JSON-RPC stdio frames. In v0.1.0, L2 JS host activation and execution are intentionally disabled; offline `dotools plugin validate|pack` and direct worker testing remain available.

### 2.5 Conservative Privacy Defaults
- **Clipboard History** is disabled by default. Capture polling stops when disabled or paused. Resuming sets a new baseline so earlier copies stay private. Active capture excludes sensitive password-manager markers, skips unreadable markers and deduplicates unchanged generations without extending retention. Expiration sweeps run independently.
- **MCP Data Isolation**: Unauthorized MCP clients cannot read clipboard history, recent launch history, or other clients' reminder titles/bodies. Empty-query history search and history-weighted search ranking are isolated when `allow_history_read` is false.

### 2.6 Which capabilities reach users

The table records the current host behavior. M2 review items are design decisions still to make, with no promised release date.

| Area | Current path | Remaining work |
| --- | --- | --- |
| Shortcut locks | The launcher confirms `ShortcutChange::Lock` against the reviewed revision through `manage_shortcut_ui`. Mutations recheck the lock. | Broader plugin management would need its own reviewed UI. The old ID-only lock setters have been removed. |
| Clipboard | Selecting an entry copies its text and asks the user to paste. Native `verify_and_paste` also only copies, even for a matching target. | Automatic input injection is disabled. M2 review should cover target identity and explicit authorization before any change. |
| Search | The launcher and MCP use the in-memory index. The file scanner shares its memory budget among monitored directories and reports truncation per root. | OS search providers and disk spill remain future work. Review provider permissions, retention and cancellation before integration. |
| History | Users can remove individual entries. Failed launches of confirmed missing files and directories mark existing history stale. A successful retry clears that flag. Private launches leave history unchanged. | `clear_history` is tested in storage and search only. A future bulk action needs explicit confirmation and must preserve pins. |
| Reminders | New reminders use `DeliverOnWake`. Persisted `Paused` definitions stay inactive. For occurrences over five minutes late, `MarkMissedOnly` records a miss and `SummarizeOnWake` batches one notification. | These alternate settings have restart coverage but no UI or MCP controls. M2 review should define pause/resume scheduling and per-reminder policy selection. |
| Automation | The immutable v1 migration reserves `target_bindings`. The host does not read or write bindings and blocks `invoke_target`. | Keep existing databases intact until a versioned migration and a local binding consent flow are designed. |
| Data directories | Startup creates only the directories used by storage. Existing `plugins/`, `.trash/`, `logs/` and `cache/` directories are left untouched. | Future consumers should create their own directories on demand. Local diagnostics currently use standard error. |
