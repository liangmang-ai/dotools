<p align="center">
  <img src="./docs/assets/dotools-banner.png" alt="DoTools — Rust Desktop Launcher & Local MCP Host" width="840">
</p>

<h1 align="center">DoTools</h1>

<p align="center">
  <strong>一个可以让 AI 帮你创建永久快捷指令的本地桌面启动器</strong>
</p>

<p align="center">
  <a href="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml"><img src="https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue.svg" alt="License"></a>
  <img src="https://img.shields.io/badge/rust-Edition%202024-orange.svg" alt="Rust">
  <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows-lightgrey.svg" alt="Platforms">
  <img src="https://img.shields.io/badge/release-v0.1.0%20Developer%20Preview-blueviolet.svg" alt="Developer Preview">
</p>

<p align="center">
  中文文档 | <a href="./README_EN.md">English</a>
</p>

---

按下 **`Alt + Space`**（macOS 亦为 `Option + Space`），搜索本地应用与文件、做即时计算、设置提醒，或者运行你自己的快捷指令。

通过内置的本地 **MCP（Model Context Protocol）**，你还可以用自然语言让 Codex、Claude Desktop、Cursor 等 AI 助手把一句话变成**永久生效的本地工具**——**关闭 AI 客户端后，快捷指令与提醒依然持续可用。**

- **Rust + GPUI 0.3 原生界面**：无 Electron / Chromium / Node.js 运行时，同机 macOS Intel 托盘常驻静置约 **25 MiB** 物理内存，压缩发行包仅 **7.7–8.6 MiB**（核心应用为 Rust 编写，内嵌轻量 SQLite 与隔离 QuickJS Worker）。
- **零云端服务端**：数据、搜索索引、快捷指令和审计记录全部保存在本机。
- **保守隐私默认**：剪贴板历史默认关闭；高危权限与插件修改必须经过原生 UI 人工审批。

> **当前版本说明（v0.1.0 Developer Preview）**：目前提供未签名的开发预览版二进制与源码构建；原生界面当前以中文为主。macOS 与 Windows 均已通过自动化双端 CI 与三目标打包验证，欢迎在真实桌面环境中提交体验反馈。

---

## 30 秒上手体验

### 1. 获取并启动 DoTools

- **预编译开发预览包（未签名）**：前往 [GitHub Actions Release 流水线](https://github.com/liangmang-ai/dotools/actions/workflows/release.yml) 或 Releases 页面下载对应平台压缩包：
  - **macOS Apple Silicon**：`dotools-0.1.0-macos-arm64.tar.gz`（解压后运行 `DoTools.app`，首次打开未签名预览包需在系统设置 → 隐私与安全性中放行）
  - **macOS Intel**：`dotools-0.1.0-macos-x64.tar.gz`
  - **Windows x64（便携版）**：`dotools-0.1.0-windows-x64.zip`（解压到任意目录，保持 `dotools.exe` 与 `dotools-plugin-worker.exe` 位于同一文件夹，双击 `dotools.exe` 启动）
- **从源码构建**：

```bash
git clone https://github.com/liangmang-ai/dotools.git
cd dotools
cargo build --release --locked
./target/release/dotools
```

### 2. 不用 AI，先体验原生启动器

1. 默认按下 **`Alt + Space`**。若热键冲突，通过系统托盘打开「诊断与状态」，在顶部输入组合键（如 `Ctrl+Shift+K`）并点击「保存热键」。注册成功后立即生效，重启后保留。
2. 输入 `=12*34`，即时得出 `408`，按 `Enter` 复制结果；
3. 输入应用或桌面文件的中文、全拼或拼音首字母（如 `xm` → 项目）快速打开；
4. 点击界面右上角「+ 快捷指令」，创建你的第一个本地网页直达指令。

启动器默认索引桌面。需要同时搜索其他目录时，在启动宿主时传入一个或多个
`--index-dir`，例如 `dotools --index-dir "D:\资料" --index-dir "D:\文档"`。
这些目录只对本次运行生效。文件变化经短暂防抖后更新，每五分钟补扫一次，应用列表每分钟刷新。

### 3. 一键接入 AI 助手，用一句话创建永久本地工具（可选）

**方式 A — 原生界面 / CLI 一键接入（推荐）**：

- 打开 DoTools 界面，切换到顶部 **「MCP」** 标签页，直接点击 Codex / Claude Desktop / Cursor / Claude Code 右侧的 **「一键接入」**（自动识别当前可执行文件路径并原子写入，原配置文件自动生成 `.dotools.bak` 备份；也可点击「复制片段」手动粘贴）；
- 或在终端执行：

```bash
dotools mcp status                       # 检测本机已安装的 AI 客户端及接入状态
dotools mcp install --target codex       # 支持 codex | claude-desktop | cursor | claude-code
dotools mcp install --target cursor --dry-run   # 预览将要写入的配置，不修改文件
dotools mcp snippet --target claude-desktop     # 输出可直接粘贴的配置片段
```

> 同一个 **「MCP」** 标签页还内置了 **全局 MCP 只读总开关**（一键暂停所有 AI 写入/执行工具，亦可通过 `DOTOOLS_MCP_READ_ONLY=1` 或 `DOTOOLS_MCP_ALLOW_WRITES=0` 环境变量强制锁定）与 **分客户端隐私权限开关**（历史、剪贴板读写、提醒正文/写入、文件搜索）。

**方式 B — 手动写入配置**：

**Codex（`~/.codex/config.toml`）**：

```toml
[mcp_servers.dotools]
command = "/path/to/dotools"   # macOS .app 内为 /Applications/DoTools.app/Contents/MacOS/dotools
args = ["mcp", "--client-name", "codex", "--auto-wake"]
```

**Claude Desktop / Cursor（JSON 配置，建议为不同客户端设置独立 `--client-name`）**：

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

> 开启 `--auto-wake` 后，如果 DoTools 尚未启动，MCP 代理会自动以 `--hidden` 托盘模式唤醒原生宿主，确保所有高危变更都可立即在原生审批中心确认。

---

## 三个一看就懂的典型场景

### 场景 1：绑定 `dt` 打开开源仓库（关闭 AI 后永久生效）

直接对你的 AI 助手说：

> 「帮我在 DoTools 创建一个永久快捷指令：绑定关键词 `dt`，标题叫 DoTools GitHub 仓库，打开 `https://github.com/liangmang-ai/dotools`。」

AI 可以通过工具 `get_plugin_schema` 或资源 `dotools://schema/plugin` 读取插件字段规范，再通过本地 MCP 执行零副作用试运行（`test_plugin`），再调用 `create_plugin` 写入本地永久配置。

随后**直接关闭 AI 客户端**，随时按下 `Alt + Space`：
- 输入 **`dt`** 回车（精确关键词匹配），或输入 **`dotools`** 选择「DoTools · GitHub 开源仓库」回车，立刻在默认浏览器打开仓库页面！
  （说明：`dotools` 本身作为系统保留关键词，用于防止第三方插件劫持内置系统命令；使用 `dt` 作为短触发词，同时支持按标题搜索 `dotools` 直达。）

对应官方示例清单见 [`examples/plugins/dotools-repo/plugin.json`](./examples/plugins/dotools-repo/plugin.json)。

### 场景 2：对话创建本地定时提醒

对 AI 助手说：

> 「10 分钟后提醒我起身活动一下，顺便把每天 18:00 的日报提醒也加上（时区 `Asia/Shanghai`）。」

DoTools 本地宿主会持久化提醒定义与触发记录（支持 `jiff` 完整 IANA 时区与夏令时），到点由本地宿主触发通知；你也可以随时在原生 UI 的「提醒」面板查看与管理。

### 场景 3：声明式多步工作流 & 社区插件开发

- **L1 声明式工作流**（[`examples/plugins/review-issues`](./examples/plugins/review-issues/plugin.json)）：输入 `issues` 自动打开项目 Issues 页面并弹出人工接管提示（DoTools 严禁模拟键鼠与自动绕过登录）。
- **L2 隔离 QuickJS 离线插件示例**（[`examples/plugins/temperature-converter`](./examples/plugins/temperature-converter/)）：纯离线确定性温度换算（°C / °F / K），运行于独立 `dotools-plugin-worker` 子进程（32 MiB QuickJS 运行时堆上限 + 3 秒超时）。

```bash
dotools plugin init ./my-shortcut --kind shortcut   # shortcut | workflow | js
dotools plugin validate ./my-shortcut
dotools plugin dev ./my-shortcut                    # 监听改动并在宿主中零副作用试运行
dotools plugin pack ./my-shortcut --out ./my-shortcut.bundle.json
```

---

## 安全与隐私边界（如实披露）

- **单宿主架构与编译期隔离**：`dotools-mcp` 在编译期严禁依赖 `dotools-core` 或 `dotools-storage`（由 CI 检查 `cargo tree` 强制保证），所有请求经 OS 验证的本地 IPC（macOS `0700`/`0600` UDS UID/PID 校验、Windows Named Pipe 当前用户 DACL + 双向 SID/PID 校验）转发至唯一权威宿主。
- **当前信任边界**：v0.1.0 以**本机操作系统登录账户**为 IPC 信任边界；`--client-name` 由调用方自报，用于审计归属与默认隔离（独立的客户端配对令牌机制规划于 M2）。
- **外部 AI 服务商提示**：DoTools 本身无任何云端服务；但当你将外部云端 AI 客户端接入 `dotools mcp` 时，该客户端读取到的授权结果可能会被发送到其自身的远端模型服务商。
- **默认最小披露**：
  - 剪贴板历史默认**关闭**；手动开启后自动过滤密码管理器敏感标记，重复轮询相同内容不会延长过期时间；
  - 默认 MCP 客户端无法读取剪贴板历史、最近启动历史或**其他客户端创建的提醒标题与正文**；
  - 任何高危权限（启动应用、打开本地路径、读写剪贴板等）与删除/更新变更均须在原生审批中心手动批准；AI 严禁启用 `shell_exec` 或任意外部程序权限；
  - 为防止未绑定源码哈希的脚本执行，v0.1.0 已在宿主侧主动关闭 L2 JS 插件激活与运行（离线 `validate` / `pack` 与独立 Worker 测试仍可用），待 M2 完整代码级审批上线后开放。

---

## 功能可用性矩阵（v0.1.0）

| 能力模块 | 状态 | macOS | Windows | 说明 |
|---|:---:|:---:|:---:|---|
| 原生 GPUI 悬浮窗、托盘、事件驱动热键与中文 IME | Available | 已验证 | CI 编译通过，待实机桌面反馈 | Windows 使用 Win32 `ShowWindow` 隐藏/恢复 |
| 应用与桌面文件搜索（中文/全拼/首字母）、历史与即时计算 | Available | ✅ | ✅ | Tier-2 Spotlight / Windows Search 规划在 M2 |
| 本地权威 MCP（4 Resources + 24 Tools）与 `--auto-wake` | Available | ✅ | ✅ | 11 项跨平台 MCP 测试覆盖双端 |
| L1 声明式快捷指令、多步工作流与原生审批中心 | Available | ✅ | ✅ | 支持零副作用 `test_plugin` 与版本回滚 |
| 提醒调度（`jiff` IANA 时区/DST） | Available | ✅ | ✅ | 宿主运行期间每 5 秒轮询触发；OS 原生离线定时规划在 M2 |
| 剪贴板历史（显式开启 + 敏感标记过滤 + 定时清理） | Available | ✅ | ✅ | 来源应用识别为尽力而为（best-effort） |
| L2 隔离 QuickJS 插件开发工具链（`validate` / `pack` / Worker） | Experimental | ✅ | ✅ | 宿主端到端 Bundle 安装与代码审批规划在 M2 |

---

## 架构总览与性能参考

```mermaid
flowchart LR
    AI["AI Agents (Codex / Claude / Cursor)"] -->|"stdio MCP"| MCP["dotools mcp (dotools-mcp)"]
    MCP -->|"Verified Local IPC: UDS / Named Pipe"| HOST["Single Authoritative Host (dotools-core)"]
    UI["GPUI 0.3 Native UI (dotools-ui)"] --> HOST
    CLI["Developer CLI (dotools-cli)"] -->|"dev dry-run"| MCP
    HOST --> SEARCH["dotools-search (Pinyin / Tier-1)"]
    HOST --> PLUGIN["dotools-plugin (L1 Engine & Approvals)"]
    HOST --> STORAGE["dotools-storage (SQLite WAL + Snapshots)"]
    HOST --> PLATFORM["dotools-platform (macOS / Windows)"]
```

在单台 macOS `x86_64` 宿主机通过 [`benchmarks/benchmark.py`](./benchmarks/benchmark.py) 实测的独立指标如下（完整测试口径、与 ZTools/uTools 的条件差异说明及一键复现步骤详见 **[benchmarks/README.md](./benchmarks/README.md)**）：

- **DoTools GUI（`--hidden` 托盘常驻，32 秒缓存修剪后）**：单进程、**25.24 MiB `phys_footprint`**（40.69 MiB RSS）、冷启动到 IPC 就绪 **75.92 ms**、MCP `search_items` 端到端 P50/P95 **3.01 / 3.78 ms**；
- **DoTools Headless（无界面宿主，2 秒采样）**：单进程、**3.78 MiB `phys_footprint`**（8.19 MiB RSS）；
- **发行压缩包体积（GitHub Actions 实测产物）**：macOS ARM64 **7.70 MiB** / macOS x64 **7.87 MiB**（`.tar.gz`）/ Windows x64 **8.59 MiB**（`.zip`）；
- **合成基准参考**：10,000 中文/拼音文件名搜索 P95 **1.02–2.10 ms**；热键进程内事件转发 P95 **0.118 ms**。

> 注意：接入 MCP 代理或运行独立 QuickJS Worker 时会按需拉起额外子进程；完整竞品对比（注意 DoTools `--hidden` 静置、ZTools 干净冷启动、uTools 本机常驻三者条件存在差异）请查看 [benchmarks/README.md](./benchmarks/README.md)。

---

## 数据存储、排障与卸载

- **本地数据目录**：默认位于 `~/.dotools`（Windows 为 `%APPDATA%\DoTools` 或 `%USERPROFILE%\.dotools`，可通过 `--data-dir` 或 `DOTOOLS_DATA_DIR` 覆盖）。
- **常用诊断命令**：
  - `./dotools --safe-mode`：以安全模式启动（禁用所有第三方插件）；
  - `./dotools diag`：输出本地宿主诊断 JSON。
- **彻底卸载**：退出 DoTools 后删除应用程序（`DoTools.app` 或便携目录）及本地数据目录即可，不残留任何后台守护服务。

---

## 文档、贡献与开源协议

- 架构设计与安全边界：[docs/ARCHITECTURE.md](./docs/ARCHITECTURE.md) · 产品需求：[docs/PRD.md](./docs/PRD.md) · 路线图：[ROADMAP.md](./ROADMAP.md)
- 开发者构建、测试与贡献指南：[CONTRIBUTING.md](./CONTRIBUTING.md)
- 行为准则：[CODE_OF_CONDUCT.md](./CODE_OF_CONDUCT.md) · 安全漏洞私密报告：[SECURITY.md](./SECURITY.md) · 变更日志：[CHANGELOG.md](./CHANGELOG.md)
- 开源协议：[Apache-2.0](./LICENSE)（第三方依赖与完整版权声明见 [NOTICE](./NOTICE) 与 [docs/THIRD_PARTY_LICENSES.md](./docs/THIRD_PARTY_LICENSES.md)）
