# DoTools

<p align="center">
  <strong>纯 Rust 原生 · 零云端服务 · 内置本地 MCP 的跨平台桌面效率启动器与自动化平台</strong>
</p>

<p align="center">
  <a href="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml"><img src="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-Edition%202024-orange.svg" alt="Rust">
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows-lightgrey.svg" alt="Platforms">
</p>

<p align="center">
  中文文档 | <a href="./README_EN.md">English</a>
</p>

---

**DoTools** 是一款完全开源（Apache-2.0）、纯本地运行、零云端依赖的跨平台（macOS & Windows）桌面效率启动器与 AI 原生本地自动化宿主。

它采用 **Rust + GPUI 0.3 GPU 渲染** 构建原生桌面 UI，彻底告别 Electron / Chromium 的高内存与多进程开销；同时内置 **单宿主权威本地 MCP 服务（`dotools mcp`）**，让 Codex、Claude Desktop、Cursor 等 AI Agent 可以通过自然语言为你创建本地提醒、永久快捷指令、多步骤本地工作流和社区插件——而且所有高危权限与删除变更必须经过原生 UI 审批确认。

## 核心亮点

- **极低内存与原生响应**：纯 Rust 单进程 GUI，无 Electron/Node.js；macOS `x86_64` 实测完整 GUI 托盘常驻静置（`--hidden`）仅 **25.24 MiB Physical Footprint（40.69 MiB RSS）**，压缩安装包仅 **7.9 MiB**；事件驱动热键转发 P95 **0.118 ms**；10,000 中文/拼音文件名搜索 P95 **1.02–2.10 ms**。
- **AI 原生本地 MCP（4 Resources + 23 Tools）**：
  - 对话创建系统级提醒并由本地宿主触发通知（支持 `jiff` 全量 IANA 时区与夏令时）；
  - 对话创建持久化本地快捷指令（如“小鸡” → 打开网页游戏，关闭 AI 客户端后永久生效）；
  - 编排 A/B 级声明式多步骤本地工作流（启动应用、等待窗口、用户接管提示，严禁模拟键鼠与自动过登录）；
  - 支持 L1 声明式插件完整 CRUD、零副作用试运行（`test_plugin`）、草稿编辑、原生 UI 审批预览与版本快照回滚。
- **严格安全与保守隐私边界**：
  - `dotools-mcp` 在编译期严格禁止依赖 `dotools-core` 或 `dotools-storage`，所有状态写入均经 OS 验证的本地 IPC（macOS UDS UID/PID 校验、Windows Named Pipe 用户 DACL + SID/PID 校验）转发至唯一权威宿主；
  - 剪贴板历史默认关闭，启用后原子级识别并跳过密码管理器敏感标记（macOS `ConcealedType`/`TransientType`、Windows 排除格式与真实进程名过滤）；
  - L2 JS 插件运行于独立 `dotools-plugin-worker`（QuickJS）子进程，硬限 **32 MiB QuickJS 运行时堆内存**与 **3 秒执行超时**。
- **社区友好插件生态**：内置 `dotools plugin init | validate | dev | pack` 开发者 CLI、1:1 协议对齐的 [TypeScript SDK](./sdk/dotools.d.ts) 与官方 L1/L2 [示例插件](./examples/plugins/)（M1 完整支持 L1 声明式端到端安装激活，L2 JS Bundle 端到端安装与代码审批见 [ROADMAP.md](./ROADMAP.md) M2）。

## 性能与内存实测对比（vs ZTools / uTools）

以下数据均在同一台 macOS (`Darwin 25.6.0 x86_64`) 机器上通过 [`benchmarks/benchmark.py`](./benchmarks/benchmark.py) 采集完整进程树得到（详见口径说明 [benchmarks/README.md](./benchmarks/README.md)）：

| 实测维度（同机 macOS `x86_64`） | **DoTools GUI** (Rust + GPUI 0.3) | **DoTools Headless** | **ZTools v3.3.0** (Electron 冷启动) | **uTools** (Electron 本机常驻) |
|---|---:|---:|---:|---:|
| 发行压缩包体积 | **7.9 MiB** (`.tar.gz`) | 同左 | 97.35 MiB (`.zip`) | 官方安装包 |
| 本地应用体积 (`.app`) | **21 MiB** | 19.41 MiB 双二进制 | 228 MiB | 279.09 MiB |
| 活跃进程数（完整进程树） | **1** | **1** | 4 | 7 |
| 进程树总 RSS | **40.69 MiB** | **8.19 MiB** | 336.35 MiB | 274.37 MiB |
| 进程树总 `phys_footprint` | **25.24 MiB** | **3.78 MiB** | 180.00 MiB | 448.20 MiB |
| 10,000 中文/拼音文件名搜索 P95 | **1.02–2.10 ms** | **1.02–2.10 ms** | — | — |
| 原生本地权威 MCP | ✅ 23 Tools / 4 Resources | ✅ 23 Tools / 4 Resources | 未对比测试 | 未对比测试 |

## 架构总览

```mermaid
flowchart LR
    AI["AI Agents (Codex / Claude / Cursor)"] -->|stdio MCP| MCP["dotools mcp (dotools-mcp)"]
    MCP -->|Verified Local IPC (UDS / Named Pipe)| HOST["Single Authoritative Host (dotools-core)"]
    UI["GPUI 0.3 Native UI (dotools-ui)"] --> HOST
    CLI["Developer CLI (dotools-cli)"] -->|dev dry-run| MCP
    HOST --> SEARCH["dotools-search (Pinyin / Tier-1)"]
    HOST --> PLUGIN["dotools-plugin (L1 Workflows)"]
    HOST --> WORKER["dotools-plugin-worker (Isolated QuickJS)"]
    HOST --> STORAGE["dotools-storage (SQLite WAL + Snapshots)"]
    HOST --> PLATFORM["dotools-platform (macOS / Windows)"]
```

- 详细文档：[产品需求大纲 PRD](./docs/PRD.md) · [系统架构契约](./docs/ARCHITECTURE.md) · [演进路线图](./ROADMAP.md)

## 平台能力矩阵（v0.1.0）

| 能力模块 | macOS | Windows | 说明 |
|---|:---:|:---:|---|
| GPUI 0.3 原生窗口、托盘与事件驱动热键 | ✅ 已验证 | ✅ CI 编译通过 | Windows 桌面交互欢迎实机反馈 |
| 中文全拼/声母搜索、历史/置顶、即时工具 | ✅ | ✅ | 10k 文件名搜索 P95 < 2.2 ms |
| 本地权威 MCP (`4 Resources + 23 Tools`) | ✅ | ✅ | 11 项跨平台 MCP 测试覆盖双端 |
| 本地安全 IPC（对端身份验证） | ✅ UDS UID/PID | ✅ Pipe DACL + SID/PID | 双端自动隔离同机其他用户 |
| 剪贴板敏感过滤与磁盘空间保护 | ✅ 原子快照 + `statvfs` | ✅ Win32 排除格式 + `GetDiskFreeSpaceExW` | 默认关闭，显式启用 |
| L1 快捷指令/工作流 & L2 QuickJS Worker | ✅ | ✅ | L1 全链路可用；L2 独立 Worker（32 MiB JS 堆 / 3s 超时）已交付，Bundle 端到端安装规划在 M2 |
| 提醒三维度状态机 & `jiff` IANA 时区/DST | ✅ | ✅ | 原生 OS 定时调度回调规划在 M2 |

## 快速开始

### 从源码编译与运行

```bash
git clone https://github.com/liangmang-ai/dotools.git
cd dotools

# 全工作区验证（格式化、101 项单测、Clippy 零警告、架构/示例/SDK 自检）
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
./scripts/ci-check.sh

# 构建 Release 二进制
cargo build --release --locked

# 启动原生 GPUI 悬浮启动器（默认快捷键 Alt+Space，托盘驻留）
./target/release/dotools

# 或启动无界面后台宿主 / 安全模式 / 查看诊断
./target/release/dotools --headless
./target/release/dotools --safe-mode
./target/release/dotools diag
```

### 打包发行包

```bash
# macOS (.app + .tar.gz + sha256)
./scripts/package-macos.sh dist

# Windows (便携 .zip + sha256)
pwsh ./scripts/package-windows.ps1 -OutDir dist -Arch x64
```

### 接入 AI Agent（Codex / Claude Desktop / Cursor）

**Codex（`~/.codex/config.toml`）**：

```toml
[mcp_servers.dotools]
command = "/path/to/dotools"
args = ["mcp", "--client-name", "codex", "--auto-wake"]
```

**Claude Desktop / Cursor（JSON MCP 配置，建议为不同客户端设置独立 `--client-name`）**：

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

> 开启 `--auto-wake` 后，若宿主尚未启动，MCP 代理会自动以 `--hidden` 托盘模式唤醒原生 GUI 宿主，确保任何高危插件变更都可立即在原生审批中心确认。

### 社区插件开发 CLI

```bash
dotools plugin init ./my-shortcut --kind shortcut   # shortcut | workflow | js
dotools plugin validate ./my-shortcut
dotools plugin dev ./my-shortcut                    # 监听改动并在宿主中零副作用试运行
dotools plugin pack ./my-shortcut --out ./my-shortcut.bundle.json
```

## 参与贡献与安全反馈

- 贡献指南：[CONTRIBUTING.md](./CONTRIBUTING.md)
- 行为准则：[CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md)
- 安全漏洞私密报告：[SECURITY.md](./SECURITY.md)
- 变更日志：[CHANGELOG.md](./CHANGELOG.md)
- 开源协议：[Apache-2.0](./LICENSE)（第三方依赖声明见 [NOTICE](./NOTICE) 与 [docs/THIRD_PARTY_LICENSES.md](./docs/THIRD_PARTY_LICENSES.md)）
