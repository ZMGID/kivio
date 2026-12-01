# 定时任务的本地 CLI 适配与实测

2026 年 11 月 30 日在 Windows 的隔离 Kivio Test 实例验证。应用保持运行。十个一次性任务分别绑定一个 CLI 对话，由原生定时器触发。每项都核对任务历史、绑定对话和该轮回复。另从桌面编辑器手动新建并运行了一条 Codex 任务。

## 到点执行：已有对话

| CLI | 本机版本 | 定时触发后的实际结果 | 修复前的任务记录 | 修复后的任务记录 |
| --- | --- | --- | --- | --- |
| Codex CLI | 0.169.1 | 返回约定文本 | 成功 | 成功 |
| Antigravity CLI | 1.5.18 | 返回约定文本 | 成功 | 成功 |
| Claude Code | 2.1.332 | 调用了 CLI，认证失败 | 成功 | 失败 |
| Pi | 1.5.2 | 调用了 CLI，OAuth 刷新失败 | 成功 | 失败 |
| OpenCode | 2.3.2 | 调用了 CLI，连接被拒绝 | 成功 | 失败 |
| Hermes | 0.23.3 | ACP 会话握手超时 | 成功 | 失败 |
| Gemini CLI、Kimi CLI、DeepSeek Harness、Grok CLI | 未检测到 | 调度器尝试发送，未找到可执行文件 | 失败 | 失败 |

## 从聊天创建：10 个本地 CLI

第二轮从 Kivio 桌面聊天入口对全部 10 个 CLI 发出创建请求。第一轮未安装的 4 个 CLI 使用隔离目录中的官方 Windows 客户端。下表的第二列记录使用本机账号和提供商的结果。第三列使用真实客户端和本地协议测试服务，能独立检查工具传递、授权和回执。此列中的脚本模型按预设步骤调用工具。

| CLI | 真实 Kivio 对话 | 工具接入验证 |
| --- | --- | --- |
| Codex 0.169.1 | 创建成功，0 次确认 | 工作区写与宿主逐次确认同时启用时，仍成功创建。新对话省略权限时，原生记录为完全访问、审批策略 `never`。 |
| Antigravity 1.5.18 | 创建成功，0 次确认 | 普通权限档下发现、调用、保存均无弹窗。新对话使用 `--dangerously-skip-permissions`。 |
| Claude Code 2.1.332 | 客户端要求登录 | 真实 CLI 在 `default` 模式从注入的 HTTP MCP 发现工具并调用 `schedule.create`，审批请求 0 次。 |
| Pi 1.5.2 | OAuth 刷新失败 | 通过 Kivio 的 Pi RPC 扩展发现并创建日程，扩展确认请求 0 次。 |
| OpenCode 2.3.2 | 提供商连接被拒绝 | 原生 `build` 模式用 `execute` 嵌套调用日程工具。项目要求询问时，加入精确白名单将确认数从 1 降为 0。 |
| Gemini CLI 0.71.1 | 缺少 API key | Gemini 2.5 Pro 配置向本地模型暴露两项 Kivio 工具，经过 ACP 权限回调和 HTTP MCP 完成查找、创建。 |
| Kimi Code 2.8.1 | 客户端要求登录 | 原生 ACP 会话经 `mcp__Kivio-server__tool_search`、`tool_call` 完成日程调用。 |
| Grok CLI 1.0.92 | 客户端要求登录 | 原生 `search_tool` 发现 Kivio 工具，经 `use_tool` 调用。完全权限下创建用例的原生审批请求为 0。 |
| DeepSeek Harness 0.2.2-rc.5 | 缺少 API key | 启动真实 `dsh --profile kivio`，通过 Kivio 私有桥、官方 SDK 和 MCP 客户端创建日程，原生审批请求 0 次。 |
| Hermes 0.23.3 | ACP 会话握手超时 | 独立 HTTP 连接收到 MCP 初始化和工具列表请求。按客户端声明采用 stdio 的隔离复测，在创建会话时收到原生网关错误 `Gateway draining: update_paused`。 |

DeepSeek Harness 首次建立私有 profile 时，旧安装器会改动整个 Kivio 进程的 `PATH`，触发同一轮的运行环境变更检查。修复后，为 `dsh plugin add` 单独传入 Node 路径。其他会话和 DSH 的运行环境检查继续使用原来的进程环境。

以下离线回归遍历运行时注册表。测试客户端从各自启动参数或协议握手取得连接，查找并调用日程工具，最后从 Kivio 的任务库核对原对话、每日 09:00 和运行次数。最终在全新 DSH 配置目录中运行，10 项均各保存一条任务，创建时运行次数为 0。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib local_cli_processes_discover_and_create_conversation_schedules
```

以上覆盖 Windows 原生客户端。当前工程规范规定通过 WSL 启动的客户端不注入 Kivio-server。定时器由运行中的 Kivio 进程驱动。

## 从界面到执行

原来的定时器已经通过聊天队列向已有 CLI 对话发消息。任务编辑器新建对话时只能沿用全局默认，或选择 API 模型并固定为内置代理。另一个缺陷出在回执处理。CLI 可以成功保存一条错误消息，任务把消息保存成功当成了回复成功。

调度器在 Kivio 进程内运行。到点时目标对话正在回复，任务会排队。编辑、暂停或删除任务会撤销尚未发送的排队项，已发出的回复继续执行。通过聊天里的任务工具创建的任务绑定当前对话，定时轮次只能查看任务。

现在可以在「任务 → 定时任务 → 手动创建 → 新建对话」选择项目和代理。模型列表按已登记项目的工作目录探测。选择器会显示 CLI 支持的推理强度、服务档位、权限模式或代理预设。切换项目会重新加载模型，保留已选权限。CLI 运行失败时，用户可在运行历史查看失败摘要，在绑定对话查看诊断。

在桌面测试实例中，首次读取新项目的模型快照返回内置候选目录。调用 CLI 实时探测后，再次读取快照得到了该项目的探测结果。传入不存在的项目 ID，快照和实时探测都返回“项目不存在”。

桌面实测中，从编辑器选择隔离项目和 Codex，点击「保存并运行」。保存的对话带有所选项目 ID 和 Codex 运行时。随后在界面将同一任务设为每分钟执行，等待定时器触发，再暂停任务。两次回复都精确返回 `KIVIO_UI_CODEX_OK`，历史分别显示手动和定时触发。上表中的其余 CLI 使用预先绑定的测试对话。四项认证、连接或握手失败只证明调用到了对应客户端。

Windows 回归还用受控的 Grok ACP 子进程验证了三种终态。进程正常完成时，历史记录成功。进程报告错误时，历史保留错误摘要。回复被停止时，历史记录中断。另覆盖了从内置多模型切换到 CLI 后仅发起一次调用。这个测试可以用以下命令单独运行。

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib scheduled_task_editor_routes_new_cli_threads_and_records_the_actual_reply
```

## 与 T3 Code 的对照

### 从真实 CLI 对话创建日程

Codex 收到「帮我创建一个每天上午 9 点收集最新 AI 和科技新闻的定时任务」后，在当前对话创建了一条每日任务。Antigravity 收到「每天收集一下最新的 AI 新闻和科技新闻」后也创建了一条，采用本地 09:00。两条任务的来源均为 `chat`，下次运行时间均为 2026 年 11 月 30 日 09:00（UTC+08:00），创建时运行次数均为 0。在桌面重开两条历史会话后，分别点击「查看定时任务」，均能进入列表看到已保存的任务。

同一 Codex 对话随后收到「一分钟后」的一次性提醒请求。任务保存 60 秒后，定时器把提示词发回原对话，Codex 回复「蓝鲸演练已到时」。持久化运行历史显示来源为 `schedule`、状态为 `succeeded`、执行次数为 1。

### 第一方工具的权限

T3 Code 的新线程默认使用 `full-access`。Kivio 的内置 Agent 默认使用自动放行，未选择过权限档位的 Codex 和 DeepSeek Harness 使用 `danger-full-access`，Antigravity 使用 `always-proceed`，Claude 使用 `bypassPermissions`。OpenCode 默认以原生 `build` 模式运行，Kivio 自动放行普通工具。手动选过的权限档位会继续用于对应会话。定时器每次投递都沿用绑定会话的选择。[T3 运行模式定义](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/packages/contracts/src/providerPolicy.ts#L25-L32)

T3 的 Claude 适配器对可写会话使用自己的 MCP 服务器通配符，只读会话另有工具清单。服务端按发起调用的会话检查 `schedule_task` 的操作范围。Kivio 已有的 Codex 接入支持按服务器预批准；修改前，即使 Codex 允许执行工具，Kivio 宿主仍会在 `schedule` 写入前询问一次。Antigravity 同一场景还会在 ACP 查找与调用工具时分别询问，合计三次。[T3 Claude 工具权限](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts#L2916-L2944) · [T3 调度调用范围](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/apps/server/src/mcp/toolkits/orchestrator/handlers.ts#L89-L108)

T3 Code 的 ACP 适配器会识别协议标记为 `mcp_tool_call` 的工具确认表单，也支持用原生请求 ID 表示同一种确认。Kivio 的 ACP 与原生 Codex 适配器现在都按会话权限处理这种空表单。完全权限直接返回确认，手动审批只批准当前请求。带输入字段的表单和登录链接继续走交互流程。[T3 Code ACP 审批策略](https://github.com/pingdotgg/t3code/blob/e9a1e8699e0b8530a27372de4a22e57cf1ebbe70/packages/provider-acp/src/server/clientPolicy.ts#L196-L215)

复测 OpenCode 2.3.2 时，同时加载团队配置文件和带注释的 `OPENCODE_CONFIG_CONTENT`，两处都要求审批。真实客户端通过 ACP 和本地测试模型调用同一条 Kivio 日程工具，修复前出现一次权限请求，修复后 `build`、`plan` 均为零次。用相同方法调用第三方服务器的同名工具，原有确认仍然出现。测试核对了 MCP 的实际调用参数和团队配置文件的字节内容。

### 会话指令与界面

T3 在共享会话指令里要求代理接到安排未来工作的请求后调用 `schedule_task`，将提示词留到触发时执行。Kivio 将同一行为接入已有的 `schedule` 工具，本地 CLI 通过自己的 Kivio-server 连接发现并调用它。创建回执来自持久化的任务，包含名称和带本地 UTC 偏移的下次运行时间。[T3 会话指令](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/packages/provider-core/src/server/orchestrationInstructions.ts#L24) · [T3 调度工具](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/apps/server/src/mcp/toolkits/orchestrator/tools.ts#L168-L199)

T3 在聊天时间线中区分正在创建、已完成和失败。任务设置页显示两行提示词、计划、下次运行时间和绑定线程链接。Kivio 的聊天回执可以进入定时任务页，任务卡片可以打开绑定的对话。列表和编辑器通过对话索引取得标题与 CLI，浏览任务列表不会将聊天结果标记为已读。[T3 聊天动作](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/packages/client-runtime/src/work-log/t3ToolSentences.ts#L208) · [T3 任务卡片](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/apps/web/src/components/settings/ScheduledTasksSettings.tsx#L866-L915)

T3 Code 创建新线程时传入模型选择、运行模式和工作区，向已有线程发送时沿用该线程当前的提供方。它也单独跟踪消息被接受之后的提供方错误。Kivio 沿用同一配置归属，在保存任务时创建并绑定对话，定时触发、手动运行和 webhook 共用发送入口。每次运行的权限和项目都取自绑定对话。需要审批时可在该对话处理。[T3 Code 线程创建与投递](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/apps/server/src/scheduledTasks/ScheduledTaskService.ts#L1124-L1158) · [T3 Code 后续失败跟踪](https://github.com/pingdotgg/t3code/blob/0303e6031106b19b97a80460598d4b546db127fb/apps/server/src/scheduledTasks/ScheduledTaskService.ts#L911-L933)
