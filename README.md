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
  <a href="https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0"><img src="https://img.shields.io/badge/release-v0.1.0%20preview-blueviolet.svg" alt="v0.1.0 Developer Preview"></a>
</p>

<p align="center">
  中文文档 | <a href="./README_EN.md">English</a>
</p>

---

按下 **`Alt + Space`**（macOS 亦为 `Option + Space`），搜索本地应用与文件、做即时计算、设置提醒，或者运行你自己的快捷指令。

通过内置的本地 **MCP（Model Context Protocol）**，你还可以用自然语言让 Codex、Claude Desktop、Cursor 等 AI 助手把一句话变成**永久生效的本地工具**——**关闭 AI 客户端后，快捷指令与提醒依然持续可用。**

- **Rust + GPUI 0.3 原生界面**使用 SQLite 和隔离的 QuickJS Worker，无需 Electron、Chromium 或 Node.js 运行时。[性能基准](./benchmarks/README.md)分别测量搜索、事件转发和空闲内存。
- **零云端服务端**：数据、搜索索引、快捷指令和审计记录全部保存在本机。
- **本地执行与隐私**。剪贴板历史默认关闭。接入的 AI 可直接创建、修改和运行允许的动作。需要暂停时，在「设置」打开 MCP 只读开关。

> **版本说明**　本文的演示、操作步骤和功能矩阵对应当前源码。下载的 [v0.1.0 开发者预览版](https://github.com/liangmang-ai/dotools/releases/tag/v0.1.0) 仍使用顶部「快捷指令」「MCP」「审批」「诊断」页签，部分 AI 操作需要审批。想体验新版四格菜单，请按下方步骤从源码构建。详见[更新日志](./CHANGELOG.md)。

---

## 用关键词打开常用网址

在启动器右上角选择 **四格菜单 → 快捷指令**。名称填「DoTools 发布记录」，关键词填 `rel`，目标网址填 `https://github.com/liangmang-ai/dotools/releases`。按回车创建，再在搜索框输入 `rel`，选中结果并按回车即可打开发布页。

![从四格菜单创建 HTTPS 快捷指令，再搜索 rel](./docs/assets/dotools-demo.gif)

这段 14 秒演示使用 macOS 上的 GPUI 界面和临时数据，展示如何创建快捷指令并搜索它。演示停在搜索结果页，未打开浏览器。

<details>
<summary>查看首页菜单和快捷指令表单截图</summary>

![展开四格菜单后，首页按最近使用时间显示应用](./docs/assets/dotools-search.png)

![快捷指令页的名称、关键词、网址输入框与管理指令入口](./docs/assets/dotools-shortcut.png)

</details>

---

## 快速开始

### 1. 下载并启动 DoTools

**安装限制**　macOS 仅有 ad-hoc 临时签名，没有 Developer ID 签名，未经 Apple 公证。Windows 程序没有 Authenticode 签名。系统可能警告或阻止启动。建议先在测试环境中试用，保留系统安全设置。

| 平台 | v0.1.0 下载 | 启动方式 |
| --- | --- | --- |
| Windows x64 | [dotools-0.1.0-windows-x64.zip](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/dotools-0.1.0-windows-x64.zip) | 完整解压到固定目录，保留两个 EXE 在同一目录，运行 `dotools.exe` |
| macOS Apple Silicon | [dotools-0.1.0-macos-arm64.tar.gz](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/dotools-0.1.0-macos-arm64.tar.gz) | 解压后先移至「应用程序」，再打开 `DoTools.app` |
| macOS Intel | [dotools-0.1.0-macos-x64.tar.gz](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/dotools-0.1.0-macos-x64.tar.gz) | 解压后先移至「应用程序」，再打开 `DoTools.app` |

用 Windows PowerShell 的 `Get-FileHash` 或 macOS 的 `shasum -a 256` 计算压缩包摘要，与 [SHA256SUMS.txt](https://github.com/liangmang-ai/dotools/releases/download/v0.1.0/SHA256SUMS.txt) 比对。可用 GitHub CLI 验证构建来源，替换为实际下载的文件名。

```sh
gh attestation verify dotools-0.1.0-windows-x64.zip --repo liangmang-ai/dotools --source-ref refs/tags/v0.1.0
```

**首次打开被拦截时**　只在确认来自本仓库的发布页、压缩包校验通过且你信任该版本时继续。校验不代表软件无风险。若系统报告恶意软件或文件损坏、校验不符，或设备策略禁止运行，请停止并联系维护者或管理员，保留系统防护。

- **macOS**　把解压的 `DoTools.app` 移到「应用程序」，双击一次。若仅提示无法验证开发者或未公证，请前往「系统设置 → 隐私与安全性」，在安全性区域核对 DoTools，选择「仍要打开」，再次确认「打开」。参见 [Apple 操作说明](https://support.apple.com/zh-cn/102445)和[官方截图（macOS Sequoia 示例）](https://cdsassets.apple.com/live/7WUAS350/images/macos/sequoia/locale/zh-cn/macos-sequoia-system-settings-privacy-and-security-open-app-anyway.png)。
- **Windows**　若 Microsoft Defender SmartScreen 仅提示应用无法识别，选择「更多信息」，核对文件为 `dotools.exe`。此预览版显示未知发布者。确认信任后可选择「仍然运行」。如没有该按钮，请停止操作。参见 [Microsoft SmartScreen 说明](https://learn.microsoft.com/zh-cn/windows/apps/package-and-deploy/smartscreen-reputation)。

以上是厂商提供的处理路径。提示和可用按钮随系统版本及管理策略而异。

包内的 `sbom.cdx.json` 按 CycloneDX 格式列出该平台的 Cargo 常规依赖。Windows 存放在解压目录，macOS 存放在 `DoTools.app/Contents/Resources/`。

<details>
<summary>从当前源码构建，体验新版界面</summary>

```bash
git clone https://github.com/liangmang-ai/dotools.git
cd dotools
cargo build --release --locked
./target/release/dotools
```

</details>

### 2. 不用 AI，先体验原生启动器

启动器标准宽度为 800 点。唤出后可直接输入，窗口随内容调整高度，不支持拖动。按 `Ctrl+Tab` 可切换页面。

在 **四格菜单 → 设置 → 语言** 选择「跟随系统」「简体中文」或 English，切换后立即生效。

1. 默认按下 **`Alt + Space`**。若热键冲突，通过系统托盘打开「设置」，在「启动热键」栏输入组合键（如 `Ctrl+Shift+K`）并按回车。注册成功后立即生效，重启后保留。
2. 输入 `=12*34`，即时得出 `408`，按 `Enter` 复制结果。
3. 输入应用或桌面文件的中文、全拼或拼音首字母（如 `xm` → 项目），用方向键选中后按回车，或用鼠标左键打开。清空查询后，首页只显示最近发给系统的打开请求，按时间从新到旧排列，最多两行、每行 8 个。右击不会打开菜单。
4. 在 **四格菜单 → 快捷指令** 中填写名称、关键词和 HTTPS 地址。按回车创建，点「管理指令」可查看、停用或恢复已有指令。

文件选中后可用 `Alt+C` 复制完整路径，`Alt+R` 在所在目录中定位。Windows 文件还可用 `Alt+O` 选择打开方式。系统接收请求后，用户仍可能取消选择应用。按住 Ctrl（macOS 用 Cmd）可查看数字快捷键。选中文件后用 Tab 或 Ctrl+K 切到操作栏，Esc 返回。

在 **设置 → 文件与目录** 查看索引范围、为本地路径设置别名或移除失效的最近使用记录。清理记录不会删除文件。在 **设置 → 应用和指令热键** 中可单独绑定应用和快捷指令，目标变更后需要重新核对。

管理页输入方式如下。表单内按 Tab 或 Shift+Tab 前后切换字段。输入法组词时先完成选词，Esc 可取消编辑或返回上一层。切到其他应用复制内容后再次唤出，启动器会回到未完成的表单及刚才的字段。草稿仅保存在本次运行的内存中。

| 页面 | 输入位置 | 回车效果 |
| --- | --- | --- |
| 搜索、剪贴板、管理指令列表 | 顶部搜索框，仅用于搜索或筛选 | 执行搜索结果或复制选中记录，管理指令列表通过按钮操作 |
| 快捷指令新建、编辑 | 名称、触发条件、网址或动作各有独立输入框 | 新建时提交，编辑时先核对变更，确认后才写入 |
| 提醒 | 提醒列表内填写快速提醒标题，指定时间或周期时分别填写标题、时间、时区 | 快速创建 10 分钟后提醒，或保存当前表单 |
| 设置 | 启动热键栏 | 保存组合键 |
| 历史与确认页 | 不显示输入框 | 查看记录或确认当前选择 |

启动器默认索引桌面。需要同时搜索其他目录时，在启动宿主时传入一个或多个
`--index-dir`，例如 `dotools --index-dir "D:\资料" --index-dir "D:\文档"`。
这些目录只对本次运行生效。文件变化经短暂防抖后更新，每五分钟补扫一次。DoTools 监听 Windows 开始菜单和 macOS 应用目录的变化，每十分钟补扫应用，并在 Windows 上刷新商店应用。

#### 粘贴内容与扩展

即使关闭剪贴板历史，也能在搜索框主动粘贴文字做计算、复制大写或去首尾空格后的文本。粘贴单个本地文件可复制路径或定位。当前没有可用的图片工具，粘贴图片不会自动上传或安装扩展。

按 `Ctrl+Shift+E` 或点击未命中结果下的「扩展目录」查看内置模板。试用只在本地预览示例。安装并启用后，输入 `ghfind rust` 或 `rsfind serde`，核对目标网站和发送范围，再按回车。可在管理指令中回滚、停用或卸载。进入设置的「进程与连接」并刷新，查看宿主内存和活动的 MCP 代理。要断开某条代理，请在对应的外部客户端中停止连接。

### 3. 一键接入 AI 助手，用一句话创建永久本地工具（可选）

**方式 A　通过界面或命令行接入**

- 打开 **四格菜单 → 设置**，在 AI 接入区域找到 Codex、Claude Desktop、Cursor 或 Claude Code，点击「一键接入」。已有配置需要修复时选「更新配置」，手动接入时选「复制片段」。
- 接入配置有实际变化时，保留首份 `.dotools.bak` 和最近 3 份带 UUID 的备份。配置旁的 `.dotools-state.json` 记录备份编号和内容指纹。备份可能含其他服务的密钥。移除时可选择删除已核实的备份，命令行可加 `--uninstall --delete-backups`。未登记、改动过的或旧版备份请自行核对。若其他程序同时改写配置，请检查内容后重试。
- 也可在终端使用下列命令。

```bash
dotools mcp status                       # 检测本机已安装的 AI 客户端及接入状态
dotools mcp install --target codex       # 支持 codex | claude-desktop | cursor | claude-code
dotools mcp install --target cursor --dry-run   # 预览将要写入的配置，不修改文件
dotools mcp snippet --target claude-desktop     # 输出可直接粘贴的配置片段
```

> **「设置」**还内置了 **全局 MCP 只读总开关**（一键暂停所有 AI 写入/执行工具，亦可通过 `DOTOOLS_MCP_READ_ONLY=1` 或 `DOTOOLS_MCP_ALLOW_WRITES=0` 环境变量强制锁定）与 **分客户端隐私权限开关**（历史、剪贴板读写、提醒正文/写入、文件搜索）。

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

> 开启 `--auto-wake` 后，如果 DoTools 尚未启动，MCP 代理会自动以 `--hidden` 托盘模式唤醒原生宿主。

### 检查与恢复

在「设置 → 高级 / 状态」查看宿主信息。AI 可调用 `get_diagnostics` 查看热键、通知和索引状态，用 `get_activity` 查询当前身份的最近运行与审计事件。传入 `plugin_id` 可查看保留的修订。用 `test_plugin` 模拟动作，按错误码和建议修正参数，再用当前 `expected_revision` 提交或调用 `restore_plugin` 恢复旧版本。恢复配置无法撤回已发送的通知或已经打开的应用。

宿主运行时，使用 `dotools diag` 查看状态。要查看已接入客户端的活动，在本机从其配置中取出名称与槽位，替换下列示例的占位符。

```sh
dotools diag --activity --client-name codex --identity-slot "<UUID>" --plugin-id "<plugin-id>"
```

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

DoTools 会将提醒及触发记录保存在本地。**到点发送通知需要 DoTools 正在运行**，退出程序或关机期间无法按时通知。「提醒」页首次显示活跃提醒时会询问是否开启登录启动。默认关闭，可随时在「设置」中更改。

macOS 会在首次创建提醒后询问通知权限。尚未选择时，提醒会留在本地等待，检查间隔逐渐延长，不消耗发送重试次数。明确拒绝后，到期提醒会标为「未送达」，每日提醒仍保留下一次。授权后，创建时未获授权且积压超过一天的待发提醒默认合并为摘要。可在「系统设置 → 通知 → DoTools」允许通知，回到「提醒」页刷新权限状态。

Windows 将当前程序和数据目录登记到当前用户的启动项，登录后在托盘运行。移动或升级便携版后，在「设置」核对原登录项，选择「改为当前程序」可更新启动路径和数据目录，选择「移除」可关闭登录启动。macOS 13 及以上版本请从已签名的 `DoTools.app` 使用默认数据目录启动，如系统提示，请在「系统设置 → 通用 → 登录项」中批准。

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
- **身份与授权**。用一键接入或新生成的配置片段为每个客户端创建独立的 `--identity-slot`。首次调用工具或读取资源时，会将随机凭据写入 macOS 钥匙串或 Windows 凭据管理器。更新路径会保留原槽位，重启后可继续操作自己的提醒和草稿。旧配置请执行一次更新。没有槽位的手写配置及单次 CLI 仍使用临时身份。
- **移除与重新接入**。先退出 AI 客户端。移除时默认保留系统凭据，配置旁只记住槽位编号和适用范围。同一客户端在同一数据目录重新接入后可沿用身份。选择删除凭据或执行 `--uninstall --forget-identity` 会清除该槽位的系统凭据，重新接入将使用新身份，不能直接查看原身份的提醒或使用原授权。备份清理是单独选项。
- **凭据检查**。升级临时签名的 macOS 应用后，钥匙串可能再次请求授权。在设置中点击「检查凭据」可查看状态。参见[升级与授权说明](docs/releases/unreleased.md)。
- **恢复旧身份**。在目标 AI 客户端调用 `get_diagnostics`，核对 `report.connected_mcp_clients` 中的 ID。在十分钟内打开 DoTools 的设置页，点击「刷新」，从新 ID 发起「关联已有身份」，核对两个 ID 后确认。已记录名称的身份须同名。对没有名称和连接时间的旧版身份，请按提示核对 ID，无法确认时请分别授权。新会话从下次请求起使用旧身份的权限，按该权限可同时查看两个身份创建的提醒，不转移所有权。「解除关联」恢复新会话原有权限和数据。只读开关依然有效。
- **凭证边界**。配置只保存槽位标识，宿主只保存派生 ID 和关联。请勿在客户端间复制整套配置。仅靠名称无法继承身份。不能防范可访问同一账户凭据库和配置或能改写本地数据库的程序。超过 90 天未连接、无授权变更、关联和业务数据的会话会自动清理。
- **外部 AI 服务商提示**：DoTools 本身无任何云端服务；但当你将外部云端 AI 客户端接入 `dotools mcp` 时，该客户端读取到的授权结果可能会被发送到其自身的远端模型服务商。
- **默认最小披露**：
  - 剪贴板历史默认**关闭**；手动开启后自动过滤密码管理器敏感标记，重复轮询相同内容不会延长过期时间；
  - 默认 MCP 客户端无法读取剪贴板历史、最近启动历史或**其他客户端创建的提醒标题与正文**；
  - AI 可以直接执行已允许的本地操作。宿主检查权限、锁定状态、参数和修订号，拒绝 `shell_exec` 与任意外部程序权限；
  - 为防止未绑定源码哈希的脚本执行，v0.1.0 已在宿主侧主动关闭 L2 JS 插件激活与运行（离线 `validate` / `pack` 与独立 Worker 测试仍可用）。

---

## 功能可用性矩阵（当前源码）

**已实现** 表示有对应代码和下表列出的自动化检查。**CI 通过** 以[同一提交的 macOS 和 Windows 构建记录](https://github.com/liangmang-ai/dotools/actions/workflows/ci.yml)为准。**真机验证** 需要注明系统版本和操作结果的验收记录。以下各项尚无完整的双端真机验收记录。

| 功能 | 实现状态 | 自动化检查 | macOS 与 Windows 的使用限制和待验项目 |
|---|---|---|---|
| GPUI 窗口、托盘、热键与中文输入 | 已实现 | [窗口按键和热键冲突](./crates/dotools-ui/src/launcher/window_tests.rs) · [光标与粘贴](./crates/dotools-ui/src/launcher/editor_tests.rs) | 无头窗口测试使用模拟输入。仍需实测系统热键、窗口焦点和输入法候选框。 |
| 应用与文件搜索、历史和计算器 | 已实现 | [本地化名称、拼音和历史](./crates/dotools-search/src/tests.rs) · [即时计算](./crates/dotools-core/src/lib.rs) | 需实测 Finder 和 Windows Shell 对不同语言应用名的返回值。搜索范围取决于索引目录。 |
| 本地 MCP（4 Resources + 25 Tools）与 `--auto-wake` | 已实现 | [工具路由、`get_plugin_schema` 与自动唤醒](./crates/dotools-mcp/src/tests.rs) | 客户端是否展示资源和工具取决于其 MCP 支持。 |
| MCP 客户端权限 | 已实现 | [按客户端授权与撤销](./crates/dotools-ui/src/launcher/mcp_tests.rs) | 剪贴板读取和写入需分别授权。显示名称由客户端提供。 |
| L1 多步工作流 | 已实现 | [通知权限和提交结果](./crates/dotools-plugin/src/tests/execution.rs) · [运行中应用的处理策略](./crates/dotools-core/src/tests/app_launch.rs) | 测试使用模拟平台。实际通知送达和前台切换受系统权限及窗口策略限制。 |
| 快捷指令、工作流与设置 | 已实现 | [统一设置](./crates/dotools-ui/src/launcher/settings_tests.rs) · [锁定、删除与恢复](./crates/dotools-ui/src/launcher/management_tests.rs) | 需实测托盘入口与系统授权。 |
| 本地提醒 | 已实现 | [时区、重启恢复和重试](./crates/dotools-core/src/reminders/tests.rs) | 提醒依赖宿主运行，关机或退出期间无法按时通知。 |
| 剪贴板历史 | 已实现 | [采集、保留期限与重启](./crates/dotools-core/src/tests/clipboard.rs) | 默认关闭。来源识别和敏感标记依赖系统及复制内容的应用。 |
| L2 QuickJS 开发工具 | Experimental | [校验与打包](./crates/dotools-cli/src/tests.rs) · [独立 Worker 示例](./scripts/ci-check.sh) | 宿主尚未开放 JS 包安装和执行。 |

---

## 架构总览与性能参考

```mermaid
flowchart LR
    AI["AI Agents (Codex / Claude / Cursor)"] -->|"stdio MCP"| MCP["dotools mcp (dotools-mcp)"]
    MCP -->|"Verified Local IPC: UDS / Named Pipe"| HOST["Single Authoritative Host (dotools-core)"]
    UI["GPUI 0.3 Native UI (dotools-ui)"] --> HOST
    CLI["Developer CLI (dotools-cli)"] -->|"dev dry-run"| MCP
    HOST --> SEARCH["dotools-search (Pinyin / Tier-1)"]
    HOST --> PLUGIN["dotools-plugin (L1 Engine & Revisions)"]
    HOST --> STORAGE["dotools-storage (SQLite WAL + Snapshots)"]
    HOST --> PLATFORM["dotools-platform (macOS / Windows)"]
```

[性能基准及复现命令](./benchmarks/README.md)区分以下场景。

- **MCP 文件搜索**通过真实代理和本地 IPC 查询 10,000 个临时文件。Release 测试对中文、全拼和首字母各采 200 次，校验命中的文件后报告 P50 和 P95。
- **空闲内存**分别测量从未唤出、剪贴板历史关闭的隐藏 GUI（静置 32 秒）和无界面宿主（静置 2 秒）。实际使用后的内存尚未测量。
- **MCP 计算器**只测 `=12*34` 请求。**热键事件转发**只测进程内耗时，不含系统投递和窗口首帧绘制。

---

## 数据存储、排障与卸载

- **本地数据目录**在 Windows 上默认为 `%USERPROFILE%\.dotools`，在 macOS 上默认为 `~/.dotools`。命令行参数 `--data-dir` 优先于非空的环境变量 `DOTOOLS_DATA_DIR`。备份或卸载前，请先退出 DoTools 并确认实际使用的目录。
- **升级临时备份**保存在数据目录的 `backups/` 下，包含升级时的剪贴板、提醒等数据库原文。升级提交或回滚后立即清理，异常退出后在下次启动和清空剪贴板时再次清理。只移除可识别为当前数据目录自动生成的 `data_v<版本>_<UUID 或时间戳>.db.bak`。写入期间先使用带归属标记的 `.partial` 临时文件，异常中断后清理该文件和对应的 SQLite 日志。旧版异常中断产生的损坏副本可能无法确认归属。请退出 DoTools 后人工核对 `backups/` 中遗留的 `.db.bak`、`-journal` 和手动备份，确认不再需要后再删除。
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
