<div align="center">

<img src="public/icon.png" width="120" height="120" alt="Kivio Desktop">

# Kivio Desktop

### macOS / Windows 屏幕级 AI 助手：Agent 客户端，加上翻译、截图 OCR 与视觉问答

[![Release](https://img.shields.io/github/v/release/ZMGID/kivio?style=flat-square&color=4f46e5&label=release)](https://github.com/ZMGID/kivio/releases/latest)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey?style=flat-square)](https://github.com/ZMGID/kivio/releases)
[![Tauri](https://img.shields.io/badge/built%20with-Tauri%202-orange?style=flat-square)](https://tauri.app/)
[![Downloads](https://img.shields.io/github/downloads/ZMGID/kivio/total?style=flat-square)](https://github.com/ZMGID/kivio/releases/latest)
[![License](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square)](LICENSE)

**中文** · [English](README.en.md) · [更新日志](https://github.com/ZMGID/kivio/releases)

[下载](https://github.com/ZMGID/kivio/releases/latest) · [功能](#功能) · [帮助](#帮助) · QQ 群 **1104450740**

<img src="docs/screenshots/qq-group.png" width="220" alt="Kivio QQ 群 1104450740">

</div>

常驻托盘。热键翻译输入、选中文字或屏幕内容，框选后直接问 AI。打开客户端则是完整 Agent：工具、子代理、Skills、MCP、知识库、多模型并排。

无需注册 Kivio 账号。对话保存在本机，模型请求从本机发往所选供应商。可使用 API Key、供应商账号授权或本地模型服务。

## ❤️ 赞助

> 想出现在这里？欢迎通过 [GitHub Issues](https://github.com/ZMGID/kivio/issues) 或 QQ 群 **1104450740** 联系。

<details open>
<summary>点击折叠</summary>

<table>
<tr>
<td width="180" align="center" valign="middle">
<a href="https://crab-ai.net/register?aff=KIVIO"><img src="docs/sponsors/crab-ai.png" alt="Crab-ai" width="150"></a>
</td>
<td>
感谢 Crab-ai 赞助本项目。Crab-ai 提供统一的 API，可通过一个 API Key 接入多款模型。<a href="https://crab-ai.net/register?aff=KIVIO">注册 Crab-ai</a>。
</td>
</tr>
</table>

</details>

## 为什么用 Kivio

屏幕上的字、框选的画面、本机已装的编码 CLI，不必拆成三套软件。Kivio 把它们收进同一个托盘应用：热键随时呼出，对话走你自己的供应商。

- **一个循环，多种宿主** — 内置 Agent、只读研究用的 Kivio Chat、以及本机外部 CLI（Claude Code、Codex、Antigravity、OpenCode、Gemini、Kimi、Pi、Hermes、Grok、DeepSeek Harness），共用同一套聊天界面
- **屏幕级工具** — 快速翻译、选中翻译、截图翻译、替换翻译（译文画回原位置）；Lens 冻结屏幕后提问、标注，并可把对话交回客户端
- **自带 Key** — OpenAI Chat Completions / Responses、Anthropic、Gemini、Grok（xAI Responses）；翻译、截图、Lens、每条对话可各用不同模型
- **扩展** — Skills、MCP、知识库、子代理、插件、连接器；右侧 Dock 带文件树、Git 与终端
- **跨平台** — macOS（Apple Silicon）与 Windows 10/11，Tauri 2 原生应用

## 截图

| 聊天客户端 | 设置 |
| :--------: | :--: |
| ![聊天客户端](docs/screenshots/chat-client.png) | ![设置](docs/screenshots/settings.png) |

<p align="center">
  <img src="docs/screenshots/lens-formula-extraction.gif" width="760" alt="Lens 公式提取">
</p>

<p align="center">
  <img src="docs/screenshots/screenshot-translation.png" width="760" alt="截图翻译">
</p>

## 功能

完整记录见 [Releases](https://github.com/ZMGID/kivio/releases) · [v4.0.4 发行说明](docs/releases/v4.0.4.md)

### 聊天与 Agent

- 工具循环、子代理、Skills、MCP、知识库、附件；一问多模型对比
- 三种运行时：Kivio Agent（完整工具）、Kivio Chat（检索 / 抓取 / 知识库等只读能力）、外部 CLI
- 模型供应商的 API Key 可留空：聊天、获取模型和测试连接会直接请求配置的地址，不再要求填占位密钥；空密钥不发送密钥认证头，服务端返回的认证错误仍会显示。OAuth 方式仍需先登录。
- Goal 模式可通过底栏菜单或 Shift+Tab 选择：未发送的目标保存在当前会话草稿中，只保留一个 `/goal` 标签，底栏同步显示 Goal，输入框移到底部并将光标放在草稿末尾；切换到其他模式时移除标签、保留正文。
- 对话可交给本机已装的 Claude Code、Codex、Antigravity、OpenCode、Gemini、Kimi、Pi、Hermes、Grok 或 DeepSeek Harness
- 可从本机 CLI 导入原生会话（钉在原 CLI 与原工作目录上续聊）
- 内置上下文面板区分总容量与分类：顶部显示最近主请求 API 实报的输入＋输出 Token，数值使用 k（如 `53.0k/1000.0k`），不使用万或百万缩写。分类合并为系统提示词（含设定、记忆等注入内容）、工具（含系统工具、MCP、技能）、对话（含消息、摘要、附件）；各行显示独立估算用量（`≈`）及明确标注的字符占比，按占比排序，只为已用区域分色。分类直接统计实际请求材料，不在刷新时重建另一份提示词；分项估算不按总量缩放，合计可能与顶部实报不同。平均缓存命中率只累计同时上报输入与缓存读取的主请求，按缓存读取 / 输入加权，缺失字段不按零计，低于 78% 或未知时隐藏。刷新、恢复和流式事件遵循同一计量序号，旧快照不覆盖新实报。无实报、压缩 / 清空后或切换模型时等待新实报，切回原模型也不复活旧值；本地估算不替代顶部实报，外部 CLI 保持自己的统计口径。
- 上下文弹层采用紧凑布局；无计量时只显示 `—`，不显示等待或待刷新提示，分类为空时不占位。刷新、压缩和清空操作仍保留。
- 手动与自动压缩使用同一压缩模型设置，按 Token 预算保留近期完整消息 / 工具轮次。超窗重试保留旧信息，不再丢弃最旧历史；摘要必须缩小上下文，自动压缩还须留出余量，否则保留原历史并报告失败。界面原始消息不删除。
- 媒体站：生成图片与视频；视频结果和创作记录详情在播放前加载首帧画面，不自动播放
- 聊天 SVG 渐进预览：`svg` 代码块和以 SVG 为根的纯 `html` 图形在生成中逐步显示；可切换源码，标签、属性或字符实体未完成时保留已有画面，包括 Markdown 补入末尾换行的情况。普通 HTML 页面仍在生成结束后隔离预览

### 翻译与 Lens

- 快速翻译、选中翻译、截图 OCR 翻译、替换翻译
- Lens：热键冻结屏幕，框选（macOS 可点窗口）后提问，可画箭头 / 矩形 / 马赛克，可把对话交回客户端
- OCR：系统引擎（Apple Vision / Windows OCR）或可选 RapidOCR 离线包

### 系统

- 全局热键（可改、带冲突检测）、托盘常驻、浅色 / 深色
- 用量统计、生命周期钩子、可选聊天窗口保活（关闭后隐藏而不是销毁）
- 用量价格在后台自动更新，遇到缺价型号会限频重试并补算未计价记录。中转服务的型号名称与价表不一致时，可在「模型详情 → 计费参考型号」指定价表型号，也可填写完整的自定义输入、输出单价；这些设置不改变实际调用型号。费用为参考估算，无法确认价格的记录保留 Token 并标为未计价。
- 墨墨桌宠：默认关闭，可从侧栏账号菜单「界面语言」下方的「桌面宠物」开关或托盘「显示墨墨桌宠」开启；两个入口与右键隐藏实时同步，切换失败保留原状态并提示重试。在应用现有进程中原生绘制，不新增桌宠 WebView 或外部进程。跟随思考、执行、回答、等待确认、完成和失败状态；单击戳一下、拖动移动、双击打开对应聊天、右键隐藏。开关和位置保存在本机，关闭后停止动画；没有喂养、打卡或死亡机制。
  - 桌面版是正面朝向、带小脚的蓝色小墨团，八种状态共用轮廓、五官比例和道具配色，不随点击或拖动拉伸。空闲轻微呼吸，思考时三点起伏，搜索时移动视线，工作时轻敲紧凑键盘，回答时嘴型变化，等待时显示问号，完成时笑眼轻跃，失败时短暂摇头。只有工作时显示键盘；状态小卡片和键盘带细边，在浅深背景上均可辨认。完成短暂反馈后回到闲置，失败提示与对应聊天入口保留到下一次运行；等待确认优先于其他运行状态。原生几何和动画由 `src-tauri/src/desktop_pet/sim.rs` 维护，不影响聊天页墨墨。
  - macOS 与 Windows 共用平面几何；身体和道具可见部分接收鼠标，透明空隙穿透。闲置时鼠标靠近会关注并停止闲逛；拖动不拉伸，松手保存并停留在拖放位置，不自动下落或吸附底边。只有放在工作区底边时才会空闲短距离活动，任务进行中或等待确认时不闲逛。系统「减少动态效果」停用动画但保留状态标记；隐藏停止更新，再次显示恢复保存的位置。
  - 陪伴行为不改变工作状态：空闲时轻微呼吸、眨眼和打盹，鼠标靠近或点击就清醒，底边闲逛时双脚交替抬起；减少动态效果时不播放这些动作。单击会搭一句话，持续空闲时约每四分钟说一句本地短句，不调用模型、不增加 Token 费用。文字使用居中贴近墨墨、按内容收缩的圆角原生小气泡：浅色主题白底深字，深色主题深底浅字，随主题更新，十秒后收起；拖动、隐藏、锁屏和任务状态变化会撤下旧话，不排队补播。
  - 今日 Token 与费用分开用一句话播报，复用用量统计的本地日历日和计费口径，仅包含 Kivio 已记录调用，外部 CLI 未回传的用量不在其中。费用可能含估算，缺失费用不按免费展示；读取失败或记录不完整会说明，不编造数字。异步读取不阻塞动画，过期结果不会重新弹出气泡。
- 电脑操控：同一窗口内切换页面保留安装 / 更新进度；后台完成后刷新工具状态，失败提示保留并允许重试
- 页面任务：技能与插件安装、模型下载、媒体提交、原生会话导入、对话库批量处理及归档 / 删除 / 导出在同一窗口内持续执行；返回可查看进度、结果或失败提示，同一运行中的操作不会重复提交。技能与媒体站保留当前视图；技能卸载后商店恢复安装入口，旧预览、媒体引用和 Pi 安装回调不覆盖更新的草稿或反馈。前端状态保留限于当前窗口，不是应用重启恢复机制。
- 编辑草稿：笔记与自动化保存跨页面继续；笔记导航前同步读取编辑器正文，避免延迟回传丢字。助手只在手动保存时写入，旧删除或复制回调不清除、替换另一编辑会话。返回任务页恢复原自动化画布；加载远端新版本时同步更新画布，迟到读取不覆盖期间产生的编辑，包括已经保存成功的版本。
- 笔记页面及其富文本编辑器在首次打开笔记时按需加载，不参与聊天启动预加载；同一窗口后续打开复用已加载模块。
- TinyFish 授权：离开页面取消当前授权；再次进入只接受新授权的结果，不保存旧流程迟到的凭据。

### 主题

- 设置 → **主题**：独立管理显示模式、半透明侧边栏和主题库；内置中性、暖白、冷白，以及参考 T3 Code 配色适配的石墨、樱粉、森林、海湾、余烬、鸢尾，另有纯白、北欧 Nord、日晒 Solarized，共十二套主题，均包含浅色与深色色板。纯白的浅色主背景为 `#FFFFFF`，区别于中性的奶白；Nord 使用冷灰蓝与冰蓝强调，Solarized 使用米黄 / 深青底色与青绿强调。原有九套配色保持不变。
- 主题卡片同时展示明暗缩略图，支持方向键选择预览。复制内置主题创建自定义主题，颜色按表面、文字与边框、强调色、危险状态分组，可用取色器或 HEX 输入编辑；编辑时显示实时预览，窄窗口自动改为单列。预览不影响当前界面；保存后点击「应用主题」切换。正在使用的自定义主题保存修改后立即更新。
- 编辑草稿在设置页之间切换时保留，保存失败可重试；删除正在使用的主题后回到中性主题。主题随本机设置及设置备份保存。
- JSON 分享：导出弹窗显示完整 JSON，可直接复制；导入弹窗粘贴 JSON 后读取、预览并保存，Escape 关闭并恢复原按钮焦点。格式为 `version: 1`，`theme` 包含 `name`、`light` 和 `dark`；每个色板必须包含全部 17 个颜色字段，值为 `#RRGGBB`。导入分配新 ID，不覆盖同名主题；不支持任意 CSS。
- 界面表面与文字使用语义主题颜色：聊天消息、审批与提问卡、运行时菜单、Markdown 图表、自动化画布、用量统计、Lens 控件、图片查看器和知识库设置均随主题切换；正在使用的自定义色板修改后同步更新。截图和图片像素、品牌图标、语法高亮及状态标识保留各自颜色，不做全局白色替换。
- 刷新首屏在应用脚本和后端设置加载前同步恢复上次已应用的明暗色板，加载背景随主题显示；跟随系统模式会重新读取当前系统明暗。首屏缓存只保存颜色，不保存供应商或凭据，后端设置读取后覆盖缓存；内容外壳挂载后恢复透明画布，保留原生材质和截图浮窗透明性。浏览器存储不可用时仍正常应用后端主题。

## 热键

以下为正式版的默认热键，可在设置中修改。

| 功能 | macOS | Windows |
|---|---|---|
| 打开聊天 | `⌘⇧K` | `Ctrl+Shift+K` |
| 快速翻译 | `⌘⌥T` | `Ctrl+Alt+T` |
| 截图翻译 | `⌘⇧A` | `Ctrl+Shift+A` |
| 选中翻译 | `⌘⇧T` | `Ctrl+Shift+T` |
| 替换翻译 | `⌘⇧R` | `Ctrl+Shift+R` |
| Lens | `⌘⇧G` | `Ctrl+Shift+G` |
| 截图标注 | `⌘⇧S` | `Ctrl+Shift+S` |
| 关闭聊天窗口 | `⌘⇧W` | `Ctrl+Shift+W` |

## 下载安装

### 系统要求

- **macOS**：Apple Silicon（`.dmg` 内应用使用临时签名，未公证）
- **Windows**：Windows 10 / 11（需要 Edge WebView2，系统通常已带）

从 [Releases](https://github.com/ZMGID/kivio/releases/latest) 下载：

- macOS：`Kivio.Desktop_*_aarch64.dmg`
- Windows 安装包：`Kivio.Desktop_*_x64-setup.exe`
- Windows 便携版：`Kivio.Desktop_*_x64-portable.zip`（解压即用）

macOS 首次请右键打开，或：

```bash
xattr -cr "/Applications/Kivio Desktop.app"
```

macOS 需要**辅助功能**与**屏幕录制**权限。启动后按引导填供应商即可。

当前临时签名不保证升级后保留授权。如果系统设置已开启权限但应用仍提示未授权，请退出 Kivio，在对应权限列表删除旧条目，重新添加 `/Applications/Kivio Desktop.app` 并启动。完整临时签名修复应用包的签名校验；跨版本保留授权还需要稳定的签名身份。

## 帮助

- [更新日志](https://github.com/ZMGID/kivio/releases) — 各版本下载与亮点
- [问题反馈](https://github.com/ZMGID/kivio/issues)
- QQ 群 **1104450740**

## 快速开始

1. 安装并打开 Kivio，完成首次引导（供应商 + 热键）。
2. **添加供应商**：设置 → 供应商 → 添加驱动 → 选预设或自定义地址。按服务要求填写 API Key 或登录授权，获取模型后勾选要使用的型号。[供应商账号授权](docs/provider-oauth.md)
3. **聊天**：`⌘⇧K` / `Ctrl+Shift+K` 打开客户端，选模型后发送。需要本机 CLI 时，在运行时选择器里切换。
4. **屏幕**：用热键翻译或打开 Lens；需要的权限在系统设置里打开。

## 常见问题

<details>
<summary><strong>需要注册账号吗？数据存在哪？</strong></summary>

使用 Kivio 无需注册。API Key 写在本机 `settings.json` 里，对话、知识库、笔记都在应用数据目录：

- Windows：`%APPDATA%\com.zmair.kivio`
- macOS：`~/Library/Application Support/com.zmair.kivio`

模型请求发往所选供应商。启用联网搜索或手动 WebDAV 备份时，数据也会发往对应服务。[备份与恢复](docs/backup.md)

</details>

<details>
<summary><strong>支持哪些外部 CLI？</strong></summary>

本机已安装即可作为对话后端：Claude Code、Codex、Antigravity、OpenCode、Gemini、Kimi、Pi、Hermes、Grok、DeepSeek Harness。可用性按本机探测；模型列表按所选 CLI 懒加载。

Hermes 的选择题需要启用原生 `clarify` 工具。在 Hermes 配置的 `platform_toolsets.acp` 列表中保留原有工具集并加入 `clarify`。使用默认 ACP 工具集时，列表可写成 `[hermes-acp, clarify]`。本机 Gemini CLI 通过 Kivio 的本地 MCP 服务提问，Windows 运行 WSL 内的 Gemini 时，此服务暂不可用。

在 Kivio 打开的本机 CLI 聊天里，直接对 Codex 说「让 Antigravity 审查当前工作区的改动，完成后告诉我结论」。CLI 通过 Kivio-server 的 `tool_search` 查询能力，使用 `delegate_task` 派工。要指定目标时，`kivio_thread_list` 的 `view="agents"` 会列出本机可用代理。子任务默认完成后通知父对话，`task_status` 可以读取文字或通过 JSON Schema 校验的结果。

查看当前会话的完整按需目录，可向 `tool_search` 传入 `{"query":"","names_only":true}`，再用具体名称查询参数。可发现的能力还包括线程与消息队列、定时与工作流、项目与 Git 工作树、附件与用户交互、GitHub Issue/PR/CI、网页预览和本机设备。目录会随会话权限及启用的服务变化。

跨设备委派时，在目标设备打开「设置 → Kivio Agent → 已连接的环境 → 管理连接」，选择一个可写对话并生成邀请。把源设备上的回环端口通过你管理的认证隧道转发到设置显示的目标回环端口。在源设备的 CLI 对话中要求连接另一台设备，再到同一设置页批准连接，填写邀请和本机转发端口。邀请五分钟内有效，请仅在连接设置的密码框中粘贴。配对后的任务继承目标对话的工作区和权限。可以逐个审阅，也可在签发邀请时预先授权一项重复任务。需要结构化结果时，将 `output_schema` 随任务提交，目标用户审阅完整结构后运行，发起方从 `task_status` 的 `output` 字段读取结果。

</details>

<details>
<summary><strong>macOS 提示已损坏 / 无法打开？</strong></summary>

安装包未公证。请右键 → 打开，或执行 `xattr -cr "/Applications/Kivio Desktop.app"`。截图与替换翻译还需要屏幕录制权限。

</details>

<details>
<summary><strong>导入的 CLI 对话为什么要用原来的 CLI 续聊？</strong></summary>

导入只做显示快照，历史真身仍在原 CLI。续聊走该 CLI 的原生会话，并钉在原来的工作目录。详见 [ADR-0001](docs/adr/0001-imported-cli-conversations-stay-on-their-cli.md)、[ADR-0002](docs/adr/0002-imported-history-is-a-snapshot.md)。

</details>

## 开发

<details>
<summary><strong>环境与命令</strong></summary>

需要 Node.js 20.19+（且版本须受 ESLint 支持）、npm、Rust，以及 Tauri 2 的平台依赖。macOS 上 OCR sidecar 还需要 Swift。

```bash
npm install
npm run dev          # 独立 Kivio Dev：Rust + UI（macOS 会编 Swift sidecar）
npm run build:dev    # 打包独立 Kivio Dev
npm run build        # 正式版构建（保留原应用标识）
npm run dev:ui       # 只开 Vite
npm run lint
npm run typecheck
npm test
```

`Kivio Dev` 使用橙色 DEV 图标和 `com.zmair.kivio.dev` 应用标识。macOS 数据目录为
`~/Library/Application Support/com.zmair.kivio.dev`；Windows / Linux 同样按独立标识分目录。
正式版的 `com.zmair.kivio` 数据保持原位，开发版不自动复制或迁移现有配置、对话、附件、任务及备份设置。
Dev 的用户技能写入 `~/.kivio-dev/skills`，供应商 OAuth 凭据、Study Word 插件及本机端口也独立；首次启动全局快捷键为空，自动检查更新关闭，开发版不能安装正式版更新。
需要测试的模型请在 Dev 单独配置。项目源文件、项目技能、共享 `~/.agents/skills` 和外部 CLI 的安装及其原生会话仍是本机共享资源；不要在两个版本同时续聊同一条外部 CLI 原生会话。

直接调用 Tauri 时，开发版使用 `npx tauri dev --config src-tauri/tauri.dev.conf.json`，或
`npx tauri build --debug --bundles app --config src-tauri/tauri.dev.conf.json`（macOS 原生验证包）。
未传开发配置的 debug GUI 会在访问用户数据前拒绝启动；正式版 release 构建继续使用原身份。
外部 CLI 验收脚本 `npm run probe:e2e` 默认连接 Dev。运行 `npm run probe:e2e -- --list` 可查看场景，自定义目录用 `--probe-dir` 指定。[Probe 使用说明](docs/chat-probe.md)

Lint 配置位于 [`eslint.config.mjs`](eslint.config.mjs)。`@shadcn/lint` 已注册，尚未启用新规则；需要时在其中的 `rules` 对象添加所选的 `shadcn/*` 规则。参见[可用规则](https://github.com/shadcn-ui/lint#rules)和[配置示例](https://github.com/shadcn-ui/lint/blob/main/docs/design-systems.md)。

Rust 测试：

```bash
# macOS / Linux
cargo test --manifest-path src-tauri/Cargo.toml

# Windows（请用脚本；直接 cargo test 的测试二进制可能起不来）
powershell -File scripts/win-cargo-test.ps1
```

[Kivio Agent SDK](crates/kivio-agent-sdk/README.md) 可供独立 Rust 程序使用，桌面、自动化和 OMP 共用同一核心。接入、工具授权、运行控制、可运行示例和独立检查见 SDK 文档。

协议类型由 Rust 生成，改协议后需要：

```bash
npm run protocol:generate
npm run protocol:check
```

</details>

<details>
<summary><strong>架构总览</strong></summary>

桌面界面使用 React 18、Vite 和 Tailwind，通过 Tauri IPC 调用 Rust 后端。内置聊天、自动化与 OMP 子代理共用 Kivio Agent SDK 的工具循环。外部 CLI 通过各自的协议运行，Kivio 将输出显示在同一聊天界面。模块归属见[架构总览](docs/ARCHITECTURE.md)。

- 实时聊天走版本化 `chat-protocol`（`npm run protocol:check` 校验生成物）
- 供应商适配器：OpenAI Chat、Anthropic Messages、Gemini、OpenAI Responses（含 xAI Grok）
- 设置存在 `settings.json`（含 API Key），对话在 `conversations/`，崩溃草稿走 JSONL journal

开发约定见[统一工程规范](docs/engineering-standards.md)。

</details>

## 模型库更新

模型资料在公开仓库 [kivio-models](https://github.com/ZMGID/kivio-models) 维护。在「设置 → 关于 → 检查更新」点击「更新模型库」，即可更新模型名称、上下文、能力和参考价格，无需升级应用。更新成功后立即用于后续请求，保留用户自定义设置；启动时不自动联网更新，下载失败继续使用原库。

Kivio 发版时自动同步最新兼容的模型库，并让 macOS 和 Windows 携带同一个提交的快照。开发时 `npm run models:check` 校验内置数据，`npm run models:sync` 手动同步；可通过 `-- --ref <模型库提交 SHA>` 固定来源。遇到 GitHub API 限流，可设置 `GITHUB_TOKEN` 或指定提交 SHA。模型资料的修改和升版方式见模型库仓库的 README。

## 贡献

欢迎 [Issues](https://github.com/ZMGID/kivio/issues) 与 PR。提交前请确保：

- `npm run lint`
- `npm run typecheck`
- `npm test`

较大的功能请先开 issue 讨论。议题约定见 [docs/agents/issue-tracker.md](docs/agents/issue-tracker.md)。

## Star History

[![Star History Chart](docs/star-history.svg)](https://github.com/ZMGID/kivio/stargazers)

## License

[GPL-3.0-or-later](LICENSE) © ZM
