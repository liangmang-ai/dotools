# DoTools 工程架构契约与双 Agent 协作分工规范

> **对应总纲**：`docs/PRD.md`（v1.1 正式定稿）  
> **目标仓库**：本地 `/Users/xieyankun-local/.gemini/antigravity/scratch/dotools`（完成后迁入 `liangmang-ai` 工作区）  
> **工具链实测基线**：`rustc 1.101.0`（Edition 2024），`gpui 0.3.0` + `gpui_platform 0.3.0`（本地开发开启 `runtime_shaders` 特性，免完整 Xcode.app 编译；Release CI 具备 Xcode 时可切换 AOT Metal Shader）

---

## 1. Cargo Workspace 模块划分与严格单向依赖

```text
dotools/
├── Cargo.toml                         # Workspace 根配置 + 统一依赖版本
├── LICENSE                            # Apache-2.0
├── README.md                          # 中英双语说明、MCP 配置指南、基准对比
├── docs/
│   ├── PRD.md                         # 正式定稿产品总纲 v1.1
│   ├── ARCHITECTURE.md                # 本文档：架构契约与协作分工
│   └── THIRD_PARTY_LICENSES.md        # 第三方依赖许可证审计（含 nucleo-matcher MPL-2.0 等）
├── examples/plugins/                  # 官方示例插件（xiaoji-game, cs-prepare, exchange-rate 等）
├── sdk/dotools.d.ts                   # L2 QuickJS/TypeScript 插件 SDK 类型定义
├── benchmarks/                        # DoTools vs uTools vs ZTools 公开可复现基准对比脚本
├── crates/
│   ├── dotools-protocol/              # 1. 领域模型、JSON Schema 2020-12 严校验、UI/IPC/MCP 协议
│   ├── dotools-storage/               # 2. SQLite WAL、迁移、单事务激活、剪贴板/提醒/历史/审计/.trash
│   ├── dotools-platform/              # 3. macOS & Windows 平台抽象（应用/通知/剪贴板/热键/托盘/安全IPC/焦点）
│   ├── dotools-search/                # 4. 两级搜索、中文全拼/首字母(nucleo+pinyin)、Frecency、防乱跳、索引预算
│   ├── dotools-plugin/                # 5. L1 声明式引擎、草稿授权、防关键词劫持、无副作用试跑、A/B 工作流、审批中心、L2 QuickJS 独立执行器
│   ├── dotools-core/                  # 6. 唯一宿主权威 AppService、提醒三维调度器、P0/P1 内置能力、诊断中心、安全模式
│   ├── dotools-mcp/                   # 7. rmcp stdio 代理、本地 IPC 桥接、单实例唤醒、全部 Resources & Tools、全出口隐私过滤
│   ├── dotools-ui/                    # 8. GPUI 0.3.0 原生浮窗 UI、7 项中文 IME、三级生命周期、键盘流、P0/审批/诊断视图
│   └── dotools-cli/                   # 9. 社区插件 CLI（init / validate / dev 热重载 / pack）
└── apps/
    └── dotools/                       # 10. 统一二进制入口（GUI 宿主 / --safe-mode / --headless / mcp / cli / diag）
```

### 严格依赖图（禁止反向依赖）
- `dotools-protocol` → 无内部 crate 依赖（仅 `serde`, `serde_json`, `jsonschema`, `chrono`, `uuid`, `thiserror`, `regex`, `url`）
- `dotools-storage` → `dotools-protocol`
- `dotools-platform` → `dotools-protocol`
- `dotools-search` → `dotools-protocol`, `dotools-platform`
- `dotools-plugin` → `dotools-protocol`, `dotools-storage`, `dotools-platform`
- `dotools-core` → `dotools-protocol`, `dotools-storage`, `dotools-platform`, `dotools-search`, `dotools-plugin`
- `dotools-mcp` → `dotools-protocol`, `dotools-platform`（**严禁依赖 `dotools-core` 或 `dotools-storage`**；`stdio` 代理严格通过本机安全 IPC 与唯一宿主 `core::ipc` 通信，从编译期杜绝绕过宿主直写业务存储）
- `dotools-ui` → `dotools-protocol`, `dotools-core`（仅通过 `AppService` 与 `tokio::sync::mpsc` 交互，UI 主线程严禁做文件扫描或长耗时 DB IO）
- `dotools-cli` → `dotools-protocol`, `dotools-platform`
- `apps/dotools` → 组装全部模块 + 单独二进制目标 `dotools-plugin-worker`（L2 QuickJS 独立子进程）

---

## 2. 关键跨模块接口契约

### 2.1 `dotools-protocol` 统一核心契约
1. **严格 JSON 解析器 `parse_strict_plugin_bytes(raw: &[u8])`（及 `&str` 封装）**：
   - UTF-8 校验 + 体积上限（默认 256 KiB）+ 嵌套深度上限（默认 32）；
   - 通过自定义 `serde::de::Visitor` 递归检测并**拒绝任何重复对象键**（MCP 传候选清单采用原始 JSON 字符串，防止反序列化为 `JsonObject` 丢掉重复键）；
   - JSON Schema Draft 2020-12 校验（内置静态编译 Schema，禁止远程 `$ref`）；
   - 独立业务校验：URL 协议白名单区分（`https`/`http`/`file`/自定义 URI）、路径穿越防护、正则复杂度/编译校验、步骤数量与超时上限、返回带 JSON Path + 原因 + 修复建议的 `Vec<ValidationIssue>`。
2. **四类版本分离**：`schema_version`、`api_version`、`version`、`revision`。
3. **宿主托管元数据（不信任清单自声明）**：`PluginRecord` 维护 `origin` (`Builtin` / `UserManual` / `AiCreated` / `Community`)、`locked: bool`、`active_revision`、`approved_permissions`、`content_hash`。
4. **并发与异步操作标识**：`request_id`、`idempotency_key`、`expected_revision`、`operation_id`、`draft_id`（非秘密句柄）。
5. **提醒三维模型**：`ReminderDefinitionStatus` × `OccurrenceStatus`（含 `Submitted` 与 `Delivered` 区分、`OutcomeUnknown`）× `NotificationPermissionStatus`。
6. **IPC 帧协议（newline-delimited JSON-RPC over UDS / Named Pipe）**：统一承载 `dotools mcp` 代理 → 唯一宿主 `AppService` 的全部命令调用，含协议版本握手 `hello`。

### 2.2 `dotools-storage` 一致性契约
- SQLite WAL 模式，表结构包含：`schema_migrations`、`plugins`、`plugin_revisions`（不可变快照元数据 + 路径 + hash）、`plugin_drafts`（含 `base_revision`、`client_id`、`expires_at`、`revoked_at`、`user_taken_over`）、`approvals`（含绑定客户端、目标版本、内容哈希、权限范围与过期时间）、`operations`（持久化异步审批、执行状态、结果、错误、取消及时间戳）、`idempotency_records`（唯一键 `(client_id, idempotency_key)`，请求哈希排除 `request_id` 保留业务参数和 `expected_revision`）、`audit_logs`、`history_entries`、`pinned_items`、`clipboard_items`、`reminders`、`reminder_occurrences`、`mcp_clients`（按客户端独立隐私授权表）、`target_bindings`（M2 预留）。
- **单事务激活与并发控制**：不可变快照禁止覆盖，先落盘至 `~/.dotools/store/revisions/<plugin_id>/rev_<n>/plugin.json` 并 fsync，再在 SQLite 单事务内再次执行版本 CAS（`expected_revision`）与权限复核，原子更新 `plugins.active_revision`、权限绑定、审计记录、`operations` 与 `idempotency_records`。回滚生成新的单调递增修订号，避免旧版本号复用造成并发误判；宿主启动时自动清理未被数据库引用的孤儿快照并保留上一有效版本。
- **幂等异参冲突**：同 `(client_id, idempotency_key)` 若 `request_hash` 不一致，直接返回 `ErrorCode::IdempotencyConflict`。

### 2.3 `dotools-plugin` & L2 Worker 契约
- **L1 声明式执行器**：支持 `open_url`、`open_path`、`launch_app`、`search_template`、`delay`、`wait_window`、`notify`、`clipboard_set`、`branch`、`prompt_handover`（B 级人工接管），支持超时、取消信号、`outcome_unknown` 结果态与**不可逆步骤禁止自动重试**。
- **无副作用 `test_plugin`**：使用独立 `MockActionSink`，支持测试已有插件、草稿或未保存候选配置，返回模拟步骤轨迹 / 声明式 UI JSON / 权限需求 / 潜在风险与校验错误，零外部副作用。
- **L2 QuickJS 独立执行进程（`dotools-plugin-worker`）**：由宿主按需拉起、闲置自动回收；设置内存上限（如 32 MiB）与执行超时中断（如 3s），通过 stdio JSON-RPC 向宿主代理受限 API，严防插件崩溃拖垮主进程。

---

## 3. 双 Agent 协作分工与交叉 Review 协议

为确保高效推进且零文件冲突，明确所有权边界与相互印证流程：

| 阶段 | Antigravity（我）负责 | 本地 Codex 负责 | 互相印证与 Review 门禁 |
| :--- | :--- | :--- | :--- |
| **Phase 0：契约对齐** | 编写 `docs/ARCHITECTURE.md`、初始化 Workspace 与 `dotools-protocol` | 评审 `ARCHITECTURE.md` 与 `dotools-protocol` 契约，提出修订直至达成一致 | 双方签署契约，`cargo test -p dotools-protocol` 全绿 |
| **Phase 1：存储与平台 vs 搜索与插件** | 实现 `dotools-storage`、`dotools-platform` | 实现 `dotools-search`、`dotools-plugin`（含 L1/工作流/审批/L2 worker） | 互相 Review 对方 crate 的全部代码与单元测试，修复全部问题 |
| **Phase 2：核心整合与 MCP** | 实现 `dotools-core` 主体、提醒三维调度器与内置 P0/P1 服务、安全模式与诊断中心 | 实现 `dotools-core::ipc` 宿主服务端、`dotools-mcp`（单宿主 IPC 代理 + 全部 Resources/Tools + 隐私过滤）与 `dotools-cli` | 互相 Review，跑通端到端 MCP 协议测试（含 A01–A08、W01–W02） |
| **Phase 3：GPUI 浮窗与总集成** | 实现 `dotools-ui`（GPUI 0.3.0 浮窗/IME/键盘流/P0 视图/审批/诊断）、`apps/dotools` 与 `benchmarks/` | 对 `dotools-ui`、`apps/dotools`、`benchmarks/` 与全仓做严格代码 Review + 端到端测试审计 | `cargo test --workspace`、`cargo clippy` 全通过，双方确认无剩余分歧 |

---

## 4. 关键协作纪律
1. **单文件归属清晰**：同一阶段不并发改同一 crate 文件；每次大阶段交接前必须运行 `cargo test` 并做一次干净的 Git Commit，便于双方做 `git diff` 精准 Review。
2. **绝不绕过总纲约束**：所有实现严格对齐 `docs/PRD.md` v1.1 的 25 条验收用例（S01–S07, C01–C03, R01–R02, A01–A08, W01–W02, P01–P03），发现规格空白先同步更新文档再编码。
3. **跨平台编译保障**：所有 Windows 专有代码通过 `#[cfg(target_os = "windows")]` 严格隔离，macOS 通过 `#[cfg(target_os = "macos")]` 隔离，公共接口零平台泄漏，并在 CI workflow 中配置 macOS + Windows 双端构建检查。
