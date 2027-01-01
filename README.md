# DoTools

**Pure-Rust, Zero-Server, Local-First Desktop Launcher & AI-Native Automation Platform (macOS & Windows).**

DoTools 是一款纯 Rust 编写、完全开源（Apache-2.0）、零云端服务的跨平台桌面效率启动器与本地自动化平台，面向追求**极低内存占用、毫秒级启动搜索、原生 AI MCP 协同与可控社区插件生态**的开发者和效率用户。

## 核心亮点

1. **纯 Rust 原生低内存与极致性能**：采用 GPUI 0.3 GPU 渲染，无 Electron / Chromium / Node.js 运行时，支持三层窗口资源生命周期回收与中文全拼/声母毫秒级搜索。
2. **原生单宿主本地 MCP (`dotools mcp`)**：内置 `rmcp` stdio 服务，AI Agent（Codex / Claude Desktop / Cursor 等）可通过对话直接：
   - 创建系统级提醒并触发原生系统通知（三维度状态机：定义 / 实例 / 系统权限）；
   - 创建持久化本地快捷指令（如“小鸡” -> 打开网页游戏，关闭 AI 对话后永久生效）；
   - 编排 A/B 级声明式多步骤本地工作流（启动应用、等待窗口、用户接管提示）；
   - 执行插件完整 CRUD、零副作用试运行（`test_plugin`）、草稿安全编辑、原生 UI 审批确认与快照版本回滚。
3. **默认保守隐私与安全边界**：
   - 剪贴板历史默认关闭（显式启用），自动识别并跳过密码管理器敏感标记；
   - 高危权限插件与删除操作严禁绕过原生 UI 审批，单宿主权威控制所有状态；
   - L2 JS 插件运行在独立 `dotools-plugin-worker`（QuickJS）子进程中，硬性限制 32 MiB 内存与 3 秒超时。
4. **友好社区插件开发体验**：内置 `dotools plugin init | validate | dev | pack` 工具链、TypeScript SDK 声明 ([`sdk/dotools.d.ts`](./sdk/dotools.d.ts)) 与 L1/L2 示例插件 ([`examples/plugins/`](./examples/plugins/))。

## 架构总览

- [`docs/PRD.md`](./docs/PRD.md) — 完整产品需求与验收矩阵（v1.1，Antigravity 与 Codex 共同签收）
- [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md) — 10-crate 工作区架构与分层契约

```text
apps/dotools            # 主程序 (dotools) + 隔离 QuickJS Worker (dotools-plugin-worker)
crates/dotools-protocol # 严格协议类型、JSON Schema 2020-12 校验、JSON-RPC 2.0 帧
crates/dotools-storage  # SQLite WAL、版本快照、剪贴板/提醒/历史/审计/幂等存储
crates/dotools-platform # macOS & Windows 平台抽象、UDS/Named Pipe、单实例锁、通知、剪贴板
crates/dotools-search   # 中文全拼/声母检索、Tier-1 内存索引、防跳动异步融合
crates/dotools-plugin   # L1 声明式工作流引擎、D1 草稿、审批回滚、L2 QuickJS Worker
crates/dotools-core     # 单宿主 AppService、三维度提醒调度器、即时计算器/UUID/时间戳、加固 IPC
crates/dotools-mcp      # 零 core/storage 依赖的轻量 stdio MCP 代理 (4 Resources + 23 Tools)
crates/dotools-ui       # 纯 Rust GPUI 0.3 悬浮启动器、原生中文 IME、托盘与全局快捷键
crates/dotools-cli      # 开发者 CLI (init / validate / dev / pack)
```

## 快速开始

### 编译与测试

```bash
# 运行全工作区测试与 Clippy 静态检查
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# 构建 Release 版本
cargo build --release
```

### 运行 DoTools

```bash
# 启动原生 GPUI 悬浮启动器（默认快捷键 Alt+Space，托盘驻留）
./target/release/dotools

# 无界面后台宿主模式（适合仅通过 MCP 或自动化测试运行）
./target/release/dotools --headless

# 安全模式（禁用所有第三方插件，保留基础搜索与诊断）
./target/release/dotools --safe-mode

# 查看本地宿主诊断信息
./target/release/dotools diag
```

### 接入 AI Agent（Codex / Claude Desktop / Cursor MCP 配置）

```json
{
  "mcpServers": {
    "dotools": {
      "command": "/path/to/dotools",
      "args": ["mcp", "--client-name", "codex", "--auto-wake"]
    }
  }
}
```

### 社区插件开发 CLI

```bash
# 初始化声明式快捷指令 / 工作流 / L2 JS 插件
dotools plugin init ./my-shortcut --kind shortcut
dotools plugin init ./my-workflow --kind workflow
dotools plugin init ./my-js-plugin --kind js

# 严格校验 plugin.json（输出 JSON Path 与修复建议）
dotools plugin validate ./my-shortcut

# 开发模式：监听改动并在本地宿主中零副作用试运行
dotools plugin dev ./my-shortcut

# 打包为可校验 SHA-256 的便携包
dotools plugin pack ./my-shortcut --out ./my-shortcut.bundle.json
```

## 性能基准与对比（vs uTools / ZTools）

本机 macOS (`x86_64`) Release (`lto = "thin"`, `opt-level = "s"`, `strip = "symbols"`) 实测基线：

| 指标 | DoTools Release 实测 (Headless 基线) |
|---|---:|
| 二进制总体积 (`dotools` + `dotools-plugin-worker`) | **20.05 MiB** (18.62 MiB + 1.43 MiB) |
| 后台宿主常驻内存 (Headless) | **8.21 MiB RSS / 3.78 MiB Physical Footprint** |
| MCP Proxy 常驻内存 | **6.47 MiB RSS** |
| MCP `search_items` 端到端延迟 (20 次实测, UDS IPC) | **P50 0.81 ms / P95 0.95 ms** |
| 10,000 中文/拼音文件名搜索 P95 | **1.02 ms** (中文) / **1.37 ms** (全拼) / **2.10 ms** (声母首字母) |

完整复现脚本与对比口径见 [`benchmarks/README.md`](./benchmarks/README.md) 与 [`benchmarks/benchmark.py`](./benchmarks/benchmark.py)。

## 许可证

本项目基于 [Apache-2.0](./LICENSE) 开源；第三方依赖合规清单见 [`docs/THIRD_PARTY_LICENSES.md`](./docs/THIRD_PARTY_LICENSES.md)。
