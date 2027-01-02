# DoTools vs ZTools vs uTools 性能与内存对比基准

DoTools 的核心差异化之一是 **纯 Rust 原生（GPUI 0.3 + 无 Electron / Chromium / Node.js 运行时）带来的极低内存占用、轻量安装包与毫秒级响应**。

本目录提供跨平台（macOS & Windows）可复现测量脚本 [`benchmark.py`](./benchmark.py) 及单元测试 [`test_benchmark.py`](./test_benchmark.py)。

## 1. 同机三方实测结果（macOS `Darwin 25.6.0 x86_64`）

> **统计口径说明**（全部在同一台 macOS `x86_64` 宿主机采集，完整统计整个进程树）：
> - **DoTools GUI (`v0.1.0`, `font-kit` + `runtime_shaders`)**：通过 `python3 benchmarks/benchmark.py --mode gui` 实测（以 `--hidden` 托盘常驻模式启动真实 GPUI 0.3 窗口、托盘、事件驱动热键、本地应用与桌面索引、活跃 MCP IPC 服务端，等待 30 秒长隐藏缓存修剪触发后于第 32 秒采样）。
> - **DoTools Headless (`v0.1.0`)**：通过 `python3 benchmarks/benchmark.py --mode headless` 实测（无界面单宿主后台进程，静置 2 秒后采样）。
> - **ZTools (`v3.3.0`, macOS x64 官方发布包)**：隔离临时 `HOME` 干净冷启动后等待 8 秒，合并全部 4 个 Electron 进程（主进程 + GPU + Utility + Renderer）。
> - **uTools（本机常驻版本）**：通过 `python3 benchmarks/benchmark.py --compare-app uTools` 采集本机运行中的 7 个 Electron 进程（主进程 + GPU + Network + 4 个 Renderer）。
> - **诚实边界**：uTools 为本机已使用常驻状态（含多个常驻插件渲染进程），ZTools 与 DoTools 为干净冷启动状态；Windows 真机三方同机数据与 24 小时 GUI 长稳态压测欢迎按下方脚本在同一台 Windows 机器上实测提交。

| 实测维度（同机 macOS `x86_64`） | **DoTools GUI** (Rust + GPUI 0.3) | **DoTools Headless** | **ZTools v3.3.0** (Electron 冷启动) | **uTools** (Electron 本机常驻) |
|---|---:|---:|---:|---:|
| 发行压缩包体积（macOS x64） | **7.9 MiB** (`.tar.gz`) | 同左 | **97.35 MiB** (`.zip`) | 官方安装包 |
| 发行压缩包体积（Windows x64，CI 产物） | **8.59 MiB** (`.zip`) | 同左 | **104.78 MiB** (`.zip`) | 官方安装包 |
| 本地应用体积 (`.app` / 二进制) | **21 MiB** (`DoTools.app`) | 19.41 MiB 双二进制 | **228 MiB** (`ZTools.app`) | **279.09 MiB** (`uTools.app`) |
| 活跃进程数（完整进程树） | **1** | **1** | **4** | **7** |
| 进程树总 RSS | **40.69 MiB** | **8.19 MiB** | **336.35 MiB** | **274.37 MiB** |
| 进程树总 `phys_footprint` | **25.24 MiB** | **3.78 MiB** | **180.00 MiB** | **448.20 MiB** |
| 冷启动 → IPC 就绪 | **75.92 ms** | **78.71 ms** | — | — |
| MCP Proxy 进程 RSS / Footprint | **6.44 / 2.52 MiB** | **6.45 / 2.53 MiB** | N/A | N/A |
| MCP `search_items` 端到端 P50 / P95 | **3.01 / 3.78 ms** | **0.85 / 1.55 ms** | N/A | N/A |
| 10,000 中文/拼音文件名搜索 P95 | **1.02 ms** (中文) / **1.37 ms** (全拼) / **2.10 ms** (首字母) | 同左 | — | — |
| 热键事件转发 P95（进程内） | **0.118 ms**（事件驱动，非轮询） | N/A | — | — |

## 2. 一键复现步骤（macOS & Windows）

```bash
# 1. 构建 Release 二进制（LTO=thin, opt-level="s", strip="symbols"）
cargo build --release --locked

# 2. 测量 DoTools GUI 进程与 MCP 端到端延迟
python3 benchmarks/benchmark.py --mode gui

# 3. 测量 DoTools Headless 并同步采集本机运行中的 uTools / ZTools 完整进程树
python3 benchmarks/benchmark.py --mode headless --compare-app uTools --compare-app ZTools

# 4. 测量 10,000 中文/拼音文件名搜索 P95 延迟
cargo test --release --locked -p dotools-search ten_thousand_filenames_recall_and_latency_sample -- --nocapture

# 5. 测量事件驱动热键转发进程内 P50/P95 延迟
cargo test --release --locked -p dotools-ui hotkey_forwarding_latency_sample -- --nocapture

# 6. 运行基准脚本自带单元测试
python3 -m unittest benchmarks/test_benchmark.py
```

在 Windows 上，`benchmark.py` 自动通过 Python 标准库 `ctypes` 调用 Win32 `GetProcessMemoryInfo` 采集 `Working Set` 与 `Private Usage`（无需额外安装 `psutil`）。
