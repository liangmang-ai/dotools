# DoTools 插件开发指南

本指南适用于 v1 清单和 API。宿主支持 `declarative` 快捷指令与工作流。先从[可运行的快捷指令](../examples/plugins/dotools-repo/plugin.json)或[工作流](../examples/plugins/review-issues/plugin.json)开始。

## 创建和验证

在仓库根目录执行以下命令。`validate` 和 `pack` 可离线使用，`dev` 需要已运行的宿主和相应客户端权限。

```sh
dotools plugin init ./my-plugin --kind shortcut
dotools plugin validate ./my-plugin
dotools plugin pack ./my-plugin --out ./my-plugin.bundle.json
dotools plugin dev ./my-plugin
```

将下面的内容保存为 `my-plugin/plugin.json`。支持 JSON Schema Draft 2020-12 的编辑器可以通过相对路径加载[本地 schema](../schema/plugin.v1.json)。如果移动项目，请修改路径或省略 `$schema`。DoTools 只按内置版本校验，不访问这个地址，打包、快照和内容摘要都忽略这个编辑器提示。MCP 可通过 `dotools://schema/plugin` 或 `get_plugin_schema` 读取相同的 schema。

```json
{
  "$schema": "../schema/plugin.v1.json",
  "schema_version": 1,
  "api_version": 1,
  "id": "example.docs",
  "name": "搜索 Rust 文档",
  "version": "1.0.0",
  "kind": "shortcut",
  "runtime": "declarative",
  "triggers": [{"type":"prefix","keywords":["rustdoc"],"placeholder":"输入搜索词"}],
  "permissions": [{"kind":"open_url","schemes":["https"]}],
  "action": {"type":"search_template","url_template":"https://doc.rust-lang.org/std/?search={query}"}
}
```

检查 `validate` 返回的 `valid` 和 `warnings`。`dev` 监听清单修改并向宿主发起试运行。也可通过 MCP `test_plugin` 传入 `candidate_json` 检查冲突、所需权限和模拟步骤，确认后用 `create_plugin` 提交。试运行不派发系统动作，不保证目标存在、通知可送达或失败分支可达。打包只生成文件，不会安装或授权。

### 判断插件能否使用

即使 `valid=true`，保存前也要检查 `preflight`。离线 `plugin validate` 在顶层返回该对象，MCP `test_plugin` 在 `result.preflight` 返回。重复执行 `plugin init` 会报告冲突文件，保留现有项目。请换用空目录，或用 `dotools plugin validate DIR` 校验原项目。

| 字段 | 含义 |
| --- | --- |
| `activatable` | 当前检查是否允许激活。离线只检查本机能力，宿主保存时还会重新检查当前清单、权限、只读模式和冲突。 |
| `host_checked` | 宿主收到并检查了候选项。离线校验为 `false`。 |
| `simulated` | 模拟执行器是否完成试跑。JS 只检查清单，该值为 `false`。 |
| `triggers[]` | `index` 对应从零开始的清单顺序，`kind` 为触发类型。`supported` 表示宿主实现此类型，`available` 还要求当前激活检查通过。不可用时附 `reason_code` 与 `next_step`。 |
| `reason_codes`、`next_steps` | 机器可读原因和修复建议。混合触发器可能只有部分可用。遇到 `hotkey_unsupported`、`regex_unsupported`、`clipboard_unsupported` 可改用关键词或前缀。`js_disabled` 表示需改用声明式动作，或通过独立 worker 的 `render` 方法离线调试。 |

## 字段与兼容性

| 字段 | 写法和限制 |
| --- | --- |
| `schema_version`、`api_version` | 必填整数。当前都只接受 `1`。前者约束清单结构，后者约束宿主协议。 |
| `id`、`name`、`version` | 必填。ID 长 2–64，首字符为小写字母或数字，可含 `_`、`-` 和不连续的内部点。更新保留 ID。名称长 1–120，禁止控制字符。版本为 1–32 字符的作者版本号，建议使用语义化版本。 |
| `kind`、`runtime` | `kind` 为 `shortcut`、`workflow` 或默认的 `plugin`。`runtime` 必填。声明式清单在 `action` 和 `workflow` 中选一个。 |
| `platforms`、`entry` | 默认支持 `windows` 和 `macos`，可列出适用平台。CLI 可离线校验其他平台的清单，宿主仅接受适用当前平台的插件。仅代码运行时需要项目内的相对入口路径，禁止目录穿越。 |
| `triggers` | 必填 1–32 项。`keyword` 用关键词检索，例 `{"type":"keyword","keywords":["docs"]}`。`prefix` 把前缀后的文本作为输入，如 `rustdoc vec`。关键词、前缀与别名合计最多 16 个，每个最多 64 字符。 |
| `permissions` | 最多 64 项，需覆盖所有步骤，包括条件分支。按下表声明最小范围。 |
| `description`、`author`、`icon`、`metadata` | 可选说明、作者、图标与字符串键值。`metadata.alias`、`metadata.aliases` 可填写逗号分隔的别名。 |
| `preferences`、`targets` | 各最多 32 项。当前没有设置界面或运行时设置值，自动化目标仅保留结构。请勿把密钥写入清单。 |

插件 ID 禁止使用 Windows 设备名 `con`、`prn`、`aux`、`nul`、`com1` 至 `com9`、`lpt1` 至 `lpt9`，带扩展名的写法也会被拒绝。

`hotkey`、`regex`、`clipboard` 仅保留声明，当前不会注册快捷键、匹配正则或监听剪贴板。即使声明已通过校验，快捷键仍可能冲突，剪贴板触发器仍需 `clipboard_read`，请改用关键词或前缀。

清单使用严格 UTF-8 JSON，禁止重复键、注释、尾随逗号和未知字段。最大 256 KiB，嵌套上限 32 层，单个字符串上限 16 KiB。发布时将清单和类型定义固定到目标宿主版本，使用该版本 CLI 重跑校验。旧宿主可能拒绝新增字段，遇到不支持的版本应先升级宿主或按对应 schema 修改清单。宿主修订号用于并发控制，独立于作者的 `version`。

## 创建限制与运行状态

- 同一资料目录的所有 AI 客户端合计最多拥有 32 条未删除的指令、插件和工作流。重启、更名或更换客户端不会重置计数。停用仍占名额，草稿提交时才占名额。达到上限会返回 `quota_exceeded`。删除不再需要的项目后可重试，恢复同一条删除记录时允许回到删除前的项目数，旧资料已超过 32 条时也能撤销。新建项目占用空出的名额后仍需先释放名额。撤销按修订恢复原启停状态，旧版本未记录状态时保持停用。返回的 rollback.available 为 false 时请根据 reason 处理，不能直接重放。试运行候选或草稿会报告配额问题，更新现有项目无需新名额。
- AI 新增的名称、关键词、前缀和别名不能与已安装应用的名称或拼音全拼冲突。宿主会归一化全半角和拉丁字母重音。仅与拼音首字母重叠时（例如 `dt` 与“地图”），试运行和提交会返回警告，搜索仍优先显示应用。编辑或恢复时可沿用当前版本的同类绑定。遇到 `keyword_conflict` 时按提示修改对应字段，名称冲突应改 `name`。
- 创建后新安装的同名应用在搜索中优先显示。原有 AI 指令仍可执行、停用或重新启用，管理页会标注冲突并提供编辑入口。
- 停用、删除、安全模式和当前平台不兼容都会影响可用性。路径所在平台不同、文件移动或应用被卸载时，试运行也不能保证系统动作成功。用 `get_activity` 核对修订和最近的失败原因，再更新指令或恢复以前的版本。

## 动作、权限与风险

| 动作 | 最小权限 | 风险和执行条件 |
| --- | --- | --- |
| `open_url` | `open_url.schemes` | 仅允许 HTTPS、HTTP 和 `notes://search/`，其中仅 HTTPS 为低风险。禁止内嵌凭据。 |
| `search_template` | `open_url.schemes` | 与打开 URL 相同。模板包含 `{query}`，默认进行编码。 |
| `open_path` | `open_path.allowed_roots` | 高。使用授权根目录下普通文件的绝对路径，不展开 `~`。仅支持常见文档（如 PDF、DOCX、TXT）、图片和音视频。提交路径与解析后的目标均须符合允许名单。`plugin validate` 会警告不支持的文件类型。 |
| `launch_app` | `launch_app.allowed_apps`、`allowed_args` | 高。使用宿主目录中可启动的应用 ID。插件只能无参启动，请省略 `args` 和 `allowed_args`。`if_running` 可取 `focus`、`skip` 或 `launch_new`。 |
| `delay` | 无 | 低。时长为正整数毫秒，必须给步骤和工作流留出余量。 |
| `wait_window` | `window_inspect` | 高。按应用或窗口标题等待，系统权限和可见性可能限制结果。 |
| `notify` | `notify` | 低。实际送达需要系统允许。 |
| `clipboard_set` | `clipboard_write` | 高。替换剪贴板文本。 |
| `prompt_handover` | 无 | 低。暂停自动处理，交由用户继续。 |
| `invoke_target` | `gui_automation.target_ids` | 高。保留格式，当前宿主拒绝激活。 |

通过校验且在允许范围内的操作会立即生效。用 `test_plugin` 预演，检查锁定状态、客户端授权与只读开关，用 `get_activity` 查找历史修订。`http`、`fs_read`、`fs_write` 等额外权限不会自动提供对应 API。AI 不能授权 `shell_exec` 或 `local_program`。

下方每项都是独立的**清单片段**。替换上例中的 `permissions` 和 `action`，按需补充 `targets`。请将演示路径、应用 ID 换成本机值。最后一项只用于展示保留格式。

```json
[
  {"action":{"type":"open_url","url":"https://example.org/"},"permissions":[{"kind":"open_url","schemes":["https"]}]},
  {"action":{"type":"search_template","url_template":"https://example.org/?q={query}"},"permissions":[{"kind":"open_url","schemes":["https"]}]},
  {"action":{"type":"open_path","path":"/Users/me/Documents/plan.txt"},"permissions":[{"kind":"open_path","allowed_roots":["/Users/me/Documents"]}]},
  {"action":{"type":"launch_app","app_id":"editor","if_running":"focus"},"permissions":[{"kind":"launch_app","allowed_apps":["editor"]}]},
  {"action":{"type":"delay","duration_ms":250},"permissions":[]},
  {"action":{"type":"wait_window","app_or_title":"Editor","timeout_ms":5000},"permissions":[{"kind":"window_inspect"}]},
  {"action":{"type":"notify","title":"完成","body":"文档已准备好"},"permissions":[{"kind":"notify"}]},
  {"action":{"type":"clipboard_set","text":"已阅"},"permissions":[{"kind":"clipboard_write"}]},
  {"action":{"type":"prompt_handover","message":"请检查文档"},"permissions":[]},
  {"action":{"type":"invoke_target","target_id":"preview","action":"press"},"permissions":[{"kind":"gui_automation","target_ids":["preview"]}],"targets":[{"id":"preview","description":"预览","platforms":["macos"],"expected_kind":"semantic_control","allowed_actions":["press"]}]}
]
```

SDK 中的 `{"type":"run_plugin","plugin_id":"example.docs"}` 仅供宿主界面使用，禁止写入插件清单。

## 工作流

`workflow.steps` 按顺序执行 1–32 个有唯一 `id` 和 `action` 的步骤。全程 `max_duration_ms` 默认和最大为 300000，单步 `timeout_ms` 默认和最大为 120000。`delay.duration_ms` 和 `wait_window.timeout_ms` 均为 1 至 120000 毫秒。工作流内的延时必须短于步骤超时，必经延时总和也必须短于全程预算。所有重试共享同一步骤预算。`concurrency` 默认为 `reject`，也可选 `queue`。

`when.kind` 可取 `platform` 加 `platform` 字段，或 `step_succeeded`、`step_failed`、`step_skipped` 加前序 `step_id`。`on_error` 默认为 `stop`，也可选 `skip`、`handover`。只有允许重试的等待或延迟步骤可配置 `{"retry":{"max_attempts":2}}`，总尝试次数最多 3。设置 `irreversible` 后禁用重试。试运行不模拟 `step_failed`。

## 错误处理

优先检查 `issues[].path`、`code` 和 `suggestion`，CLI 还提供 `json_path`。完整映射见[协议错误码](../crates/dotools-protocol/src/error.rs)。

| 常见错误码 | 处理方式 |
| --- | --- |
| `validation_failed` −32602、`duplicate_key` −32001 | 检查字段名、重复键、权限范围与工作流引用。 |
| `payload_too_large` −32002、`depth_exceeded` −32003、`invalid_utf8` −32004 | 缩小文件、减少嵌套或转为 UTF-8。 |
| `revision_conflict` −32010、`idempotency_conflict` −32011 | 重新读取当前修订号，同一幂等键只用于原请求。 |
| `permission_denied` −32020、`keyword_conflict` −32025 | 收窄权限、核对客户端授权或修改冲突关键词。 |
| `host_not_running` −32040、`platform_unsupported` −32060、`quota_exceeded` −32061 | 启动宿主，确认平台、运行时和配额。 |
| `timeout` −32051、`outcome_unknown` −32052 | 先确认系统动作是否已发生，避免重复派发。 |
| `storage_error` −32070 | 在本地宿主日志中搜索 `error_id`。默认日志输出到标准错误。 |

存储错误的 `storage_kind` 区分 `busy`、`disk_full`、`corrupt`、`read_only`、`io` 和 `other`。仅 `busy` 返回 `retryable=true`，请退避后重试可安全重放的操作。磁盘满时先释放空间，数据损坏时保留原件和备份，再检查本地诊断。

## 离线 JavaScript 开发

列表视图中的 `SearchItem` 用 `primary_action` 声明默认动作，可用 `stale` 标识失效项目。最近使用顺序由宿主根据成功启动记录计算。

仓库提供 [API v1 类型声明](../sdk/dotools.d.ts)，没有单独发布的 npm 包或安装命令。把同版本的文件复制到项目 `types/dotools.d.ts`，用 `import type { ViewSpec } from "./types/dotools"` 引用。编译后提供同步 `function main(input)`，返回可序列化的 `ViewSpec`，不要依赖模块加载器或系统 API。参见[温度转换器](../examples/plugins/temperature-converter/)。

`dotools plugin init ./demo --kind js` 可生成离线项目。`dotools-plugin-worker` 每次处理一行 JSON-RPC `render` 请求，参数为 `source` 和 `input`。QuickJS 堆上限 32 MiB，脚本执行上限 3 秒，超时返回 `-32051`。进程看门狗从启动起计时 3.5 秒，覆盖输入、执行和输出。原生调用或管道阻塞触发看门狗时退出码为 124，可能没有响应帧。调用方也应设置进程超时并回收子进程。宿主当前不激活 JS 或 stdio 插件。

### 修正不兼容的旧版本

有权读取源码的客户端调用 `get_plugin` 时，如果旧版本未通过现行校验，响应保留 `record.active_revision` 并返回 `compatibility_error: "validation_failed"`。此时不返回源码。使用该修订号提交符合当前规则的新版本或删除旧指令。历史版本摘要不一致等存储错误仍会使请求失败。
