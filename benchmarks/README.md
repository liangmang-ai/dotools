# DoTools 性能基准

文件搜索、计算器、进程内热键转发和宿主空闲内存分别测量。每次记录提交号、编译配置、系统版本和 CPU 架构。跨机器或负载差异较大的数据不适合直接比较。

## MCP 文件搜索

```bash
cargo test --release --locked -p dotools --test mcp_file_search -- --nocapture
```

[集成测试](../apps/dotools/tests/mcp_file_search.rs) 创建临时配置和 10,000 个空文件，文件名分为项目预算、团队会议、客户合同和产品设计四组。测试进程启动安全模式的宿主服务，只索引这批文件。独立的 `dotools mcp` 子进程通过标准输入输出接收请求，再通过本地 IPC 访问宿主。

测试先确认默认权限下查不到文件，再用宿主权限接口为临时客户端开启文件搜索。中文 `预算`、全拼 `xiangmuyusuan` 和首字母 `xmysmx` 各预热一次，再各采 200 次。每次要求返回五个符合预期的文件，校验失败即停止。计时从写入请求前开始，到读完整行响应为止。报告中位数 P50 和从小到大第 190 个样本 P95。生成文件、建立索引、初始化 MCP、解析和验证响应、GUI 渲染均不计入。

调试构建默认只用 32 个文件做功能回归。设置 `DOTOOLS_BENCH_FULL=1` 可在调试构建中检查全量样本流程。发布性能数据请使用上面的 Release 命令。

## 宿主内存和 MCP 计算器

```bash
cargo build --release --locked
python3 benchmarks/benchmark.py --mode gui
python3 benchmarks/benchmark.py --mode headless
python3 -m unittest benchmarks/test_benchmark.py
```

[脚本](./benchmark.py) 每轮使用新配置。`cold_start_to_ipc_ready_ms` 从启动宿主前到首次 `diag` 命令成功返回，包含探测进程和重试间隔。IPC 就绪时索引可能仍在构建。

| 指标 | 采样条件 |
|---|---|
| `idle_host`，GUI | `--hidden` 启动，剪贴板历史关闭，从未主动唤出。IPC 就绪后静置 32 秒，覆盖 30 秒隐藏缓存修剪周期。 |
| `idle_host`，Headless | `--headless` 启动，无窗口。IPC 就绪后静置 2 秒。 |
| `mcp_proxy` | 在计算器采样后单独统计代理进程树。 |
| `mcp_calculator_*` | 调用 `search_items` 发送 `=12*34` 共 200 次，每次校验结果类型为计算器且标题为 `408`。P50/P95 仅描述这个固定请求。 |

macOS 记录进程树 RSS 和 `phys_footprint`，Windows 记录 Working Set 和 Private Usage，单位均为 MiB。某项数据无法完整读取时返回 `null`。`--compare-app NAME` 仅提供已运行进程的独立快照，使用时长、插件、窗口和缓存状态不受脚本控制。

## 进程内测试与测量范围

```bash
cargo test --release --locked -p dotools-search ten_thousand_filenames_recall_and_latency_sample -- --nocapture
cargo test --release --locked -p dotools-ui hotkey_forwarding_latency_sample -- --nocapture
```

第一项只测已构建的内存索引。第二项只测进程内事件转发，未覆盖操作系统投递、窗口激活、布局和首帧呈现。当前基准也没有测量连续唤出并搜索 100 次后再隐藏的内存。报告这两类数据需要额外记录真实桌面上的输入与呈现时间、操作次数、工作负载和隐藏后采样时刻。

早期文档中的 macOS Intel GUI `25.24 MiB` 来自未唤出的隐藏宿主，MCP `3.01 / 3.78 ms` 来自 20 个计算器请求，热键 `0.118 ms` 仅覆盖进程内事件转发。这些历史值不用于推断当前版本的常用内存、文件搜索或唤出速度。

## Windows 后台索引读取对照

```powershell
cargo build --locked -p dotools --bin dotools
python benchmarks/index_idle.py > index-idle.csv
```

[采样脚本](./index_idle.py) 在独立的临时数据目录中并行运行两个 `--headless` 宿主。一个使用默认应用和桌面索引，另一个加 `--no-index`。两个宿主退出后会删除临时配置。脚本不打开界面、不读取其他启动器的进程信息。仅对这两个宿主的主进程调用 `GetProcessIoCounters`，每 2 秒记录一次累计读取字节数，共 360 秒、181 个样本。比较第 360 秒与第 60 秒的差值，并查看相邻样本增量和峰值出现时间。进程读取量包含多类 I/O，不能直接推断物理磁盘读数、能耗或界面卡顿。

调试构建启用 `RUST_LOG=dotools_index=debug` 后输出每轮汇总。脚本自动设置这个环境变量，在 CSV 末尾追加以 `#` 开头的汇总行，分析时可按注释忽略。`elapsed_us` 是本轮耗时，`discovery_us` 是其中的应用发现耗时。应用 `scanned` 计发现条数，`changed` 按应用 ID 统计新增、移除或名称、图标、启动路径等发生变化的记录。文件 `scanned` 计遍历路径次数，`changed` 计内存索引里的路径增删和文件类型变化。文件内容变化不改变搜索条目。没有变更时仍每分钟发现应用，跳过重建和桌面刷新。文件索引保留五分钟扫描和目录监听。

### Windows 开发构建复测

2027-01-02，基于 `2caf3ae` 的 Windows x64 开发构建，使用上述无界面模式。采样期间本机还有编译任务，耗时只用于观察各阶段的量级。

| 对照轮次 | 统计区间 | 默认索引进程读取增量 | `--no-index` 增量 |
| --- | --- | ---: | ---: |
| 加入汇总日志，保留原刷新行为 | 60–360 秒 | 1,344.07 KiB | 0 KiB |
| 跳过无变化的应用索引重建后短测 | 60–130 秒 | 537.63 KiB | 0 KiB |

首轮第 62、122、182、244 和 304 秒各增加 268.81 KiB。五轮应用刷新每轮发现 122 条、变化 0 条。第 5 分钟的文件刷新也没有索引变化。短测两轮仍各增加 268.81 KiB，应用发现分别占 316.40/316.62 毫秒和 436.89/437.31 毫秒。跳过重建可以避免重复发布索引和刷新界面，周期性读取仍存在。后续优化应单独测量应用发现阶段，保留安装、卸载和改名的检测能力。

### 版本对比与实际唤出

保留 [v0.1.0 原始基线](https://github.com/liangmang-ai/dotools/issues/204)。发布前使用 Release 图形宿主单列两组数据，记录提交号、硬件、启动参数、配置、样本数和测量时刻。

1. 使用新配置以 `--hidden` 启动，不唤出，按原基线每 2 秒记录进程树计数器。预热 60 秒后连续采样 300 秒。
2. 另用新配置启动，记录唤出前内存，实际唤出并连续输入 100 次固定的本地搜索词，记录搜索结束、隐藏后 30、60 和 300 秒的内存。每轮使用相同输入序列，不执行结果。

分别记录私有驻留、私有提交和整机 CPU 占比。两类内存有重叠，不能相加。无界面调试对照仅用于定位索引活动，不能代替这两组 GUI 数据。
