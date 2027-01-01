# DoTools vs uTools vs ZTools 性能与内存对比基准说明

DoTools 的核心产品差异化之一是 **纯 Rust 原生（GPUI GPU 渲染 + 无 Electron/Chromium/Node.js）带来的极低内存占用与毫秒级搜索响应**。

本目录提供完全可复现的自动化测量脚本 [`benchmark.py`](./benchmark.py)，避免拍脑袋估算或只测 Debug 构建。

## 1. 复现步骤

```bash
# 1. 构建优化后的 Release 二进制（LTO=thin, opt-level="s", strip="symbols"）
cargo build --release

# 2. 运行 DoTools 实测脚本（体积、冷启动、驻留 RSS / Physical Footprint、MCP 端到端时延）
python3 benchmarks/benchmark.py

# 3. 运行 10,000 中文/拼音文件名搜索 P95 延迟基准
cargo test --release -p dotools-search ten_thousand_filenames_recall_and_latency_sample -- --nocapture
```

## 2. 对比维度模板（同机同负载）

> 注：下表中的 uTools / ZTools 数值依赖本机实际安装版本与插件集合，请在同一台机器上使用 `Activity Monitor`（macOS 观察 `Memory` / `Real Mem` / `footprint -p <pid>`，含所有 Chromium Renderer/GPU/Helper 子进程总和）或 Windows 任务管理器（`Private Working Set` 进程树总和）实测后填入。

| 指标维度 | DoTools (Rust + GPUI 0.3, macOS x86_64 Release 实测) | uTools (Electron) | ZTools (Electron / Web) | 统计口径 |
|---|---:|---:|---:|---|
| 发行包 / 二进制总体积 | **20.05 MiB** (`dotools` 18.62 MiB + `worker` 1.43 MiB) | 本机实测 | 本机实测 | 含主程序 + L2 QuickJS Worker |
| 后台常驻内存 (Headless 宿主基线) | **8.21 MiB RSS / 3.78 MiB Physical Footprint** | 本机实测 | 本机实测 | Headless 宿主空载基线（GUI 24h 长稳态另行按 P01 门禁实测） |
| 10,000 中文/拼音文件名搜索 P95 | **1.02 ms** (中文) / **1.37 ms** (全拼) / **2.10 ms** (首字母) | 本机实测 | 本机实测 | Release 实测，含中文全拼 + 声母首字母召回 |
| MCP Proxy 进程常驻内存 | **6.47 MiB RSS**（`search_items` P50 **0.81 ms** / P95 **0.95 ms**） | N/A | N/A | 独立轻量 stdio 代理，不加载 UI/SQLite |
| 零云端依赖 / 离线可用性 | 100% 本地 | 需账号/云同步能力 | 本地优先 | 断网状态下全部 P0 与 MCP 功能正常 |
