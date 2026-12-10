<div align="center">

<img src="public/icon.png" width="104" height="104" alt="Kivio Desktop">

# Kivio Desktop

**macOS / Windows 本地多 CLI 编排工作台 · 纯 Rust Agent 引擎 · 屏幕级 AI 助手**

[![Release](https://img.shields.io/github/v/release/ZMGID/kivio?style=flat-square&color=4f46e5&label=release)](https://github.com/ZMGID/kivio/releases/latest)
[![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-64748b?style=flat-square)](https://github.com/ZMGID/kivio/releases/latest)
[![Engine](https://img.shields.io/badge/engine-Tauri%202%20%2B%20Rust-ea580c?style=flat-square)](https://tauri.app/)
[![Installer](https://img.shields.io/badge/installer-~33%20MiB-0d9488?style=flat-square)](https://github.com/ZMGID/kivio/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/ZMGID/kivio/total?style=flat-square&color=0ea5e9)](https://github.com/ZMGID/kivio/releases/latest)
[![License](https://img.shields.io/badge/license-GPL--3.0-2563eb?style=flat-square)](LICENSE)

**简体中文** · [English](README.en.md) · [发行说明](docs/releases/v4.0.7.md) · [更新日志](https://github.com/ZMGID/kivio/releases)

[下载安装](#下载与安装) · [本地 CLI 编排](#1-本地多-cli-接入与跨代理编排) · [Rust 引擎实测](#2-纯-rust-内置-agent-与轻量控制) · [翻译与 Lens](#3-屏幕级工具翻译ocr-与-lens) · [默认热键](#默认热键) · [开发指南](#本地开发) · QQ 群 **1104450740**

<br>

<img src="docs/screenshots/chat-client.png" width="920" alt="Kivio Desktop 统一工作台与代码差异审查">

</div>

不必替换本机已装好的 Claude Code、Codex 或 Antigravity——Kivio 用一个 **~33 MiB** 的原生桌面应用，把 **10+ 本地编码 CLI 调度与跨代理派工**、**纯 Rust 内置 Agent 循环**，以及常驻托盘的 **翻译 / 截图 OCR / Lens 视觉问答** 收进同一个工作区。无需注册账号，自带订阅或 API Key，对话与资料均保存在本机。

## ❤️ 赞助

> 欢迎通过 [GitHub Issues](https://github.com/ZMGID/kivio/issues) 或 QQ 群 **1104450740** 联系赞助合作。

<details open>
<summary>赞助伙伴（点击折叠）</summary>

<table>
<tr>
<td width="88" align="center" valign="middle">
<a href="https://crab-ai.net/register?aff=KIVIO"><img src="docs/sponsors/crab-ai.png" alt="Crab-ai" width="56"></a>
</td>
<td valign="middle">
感谢 <strong>Crab-ai</strong> 赞助本项目。Crab-ai 提供统一的大模型聚合 API，可通过一个 API Key 接入多款主流模型。<a href="https://crab-ai.net/register?aff=KIVIO">注册 Crab-ai →</a>
</td>
</tr>
</table>

</details>

---

## 1. 本地多 CLI 接入与跨代理编排

只要本机安装并登录了对应的编码 CLI，无需二次配置即可在同一个工作台中切换调用、审查代码改动，并让不同 CLI 互相协同。

<table>
<tr>
<th width="50%" align="center">顶栏切换本地 CLI 与跨代理审查</th>
<th width="50%" align="center">独立管理各 CLI 模型与中转配置</th>
</tr>
<tr>
<td width="50%" align="center"><img src="docs/screenshots/cli-orchestration.png" width="100%" alt="跨 CLI 编排与模型选择"></td>
<td width="50%" align="center"><img src="docs/screenshots/settings.png" width="100%" alt="本地 CLI 管理"></td>
</tr>
</table>

- **支持 10 款外部 CLI 代理** — 自动探测本机 `Claude Code`、`Codex CLI`、`Antigravity`、`Gemini CLI`、`OpenCode`、`Grok CLI`、`Kimi CLI`、`Pi`、`Hermes`、`DeepSeek Harness`；支持导入既有原生会话，绑定原工作目录无缝续聊。
- **不污染原生配置的独立环境** — 支持从 `cc-switch` 导入或单独指定第三方供应商与环境变量，**仅对 Kivio 拉起的进程生效**，不修改本机原有的 `~/.claude`、`~/.codex` 等配置文件。
- **跨 CLI 派工与语音编排** — 内置 `Kivio-server` 本机 MCP 服务，可在 Codex 对话中直接让 Antigravity 独立审查代码（子对话自动归组在父对话下）；支持通过实时语音编排跨项目派发任务，以及跨设备配对委派。
- **Git Worktree 隔离与右侧审查 Dock** — 支持按项目与独立 Git Worktree 隔离多代理并行修改，每轮回复自动生成变更文件卡片，一键联动右侧文件树、行级 Diff、分支提交与内置终端。

---

## 2. 纯 Rust 内置 Agent 与轻量控制

除编排外部 CLI 代理外，Kivio 内置自研纯 Rust 引擎 [`kivio-agent-sdk`](crates/kivio-agent-sdk/README.md)。直接使用 API Key、中转服务或本地模型（Ollama / vLLM / LM Studio）时，内置运行时的工具循环与最高 **32 路并发子代理** 均在单个原生进程内闭环执行，支持一问多模型并排对比、换模型回答与多密钥自动容灾。

<p align="center">
  <img src="docs/screenshots/rust-benchmark.png" width="920" alt="Kivio 纯 Rust 引擎对比 Pi Agent 与 OpenCode 实测基准">
</p>

- **同负载对比主流开源编码 Agent（热态常驻 + 冷启动双场景）** — 在 Apple M4（16 GB）同一本机回环 OpenAI SSE + 4 工具 Schema + 磁盘文件读取负载下，对比 `Pi Agent v1.7.0`（TypeScript · Node.js v24）与 `OpenCode v1.18.34`（TypeScript · Bun）：即便排除冷启动、全部采用各自原生常驻热态（Kivio 进程内 `Tokio` vs Pi 常驻 `--mode rpc` vs OpenCode 单守护 `serve` HTTP `/session`），**16 路并发会话**下 Kivio 仅需 **3.25 ms / 8.8 MiB 总物理内存**，较热态 Pi 快 **7.1×**、省 **212×** 内存（`1.83 GiB`），较 OpenCode 单守护快 **108×**、省 **107×** 内存（`950 MiB`）；单次子进程冷启动执行时 Kivio 仅 **7.15 ms / 4.9 MiB**（较 `pi -p` 快 **22×**，较 `opencode run` 快 **135×**）。
- **完整桌面 GUI 比纯终端 CLI 更轻量** — 独立 `kivio-agent-sdk` 引擎仅 **12.0 MiB**，含完整桌面界面、Rust 核心与 OCR 的 macOS 安装包仅 **32.6 MiB**（解包 `.app` **82.0 MiB**），体积不足 OpenCode 终端单文件（`138 MiB`）的 **1/4**、不足 Pi + Node 运行时（`278 MiB`）的 **1/8**；长对话按 **60 条 / 512 KiB** 尾窗分页（千步工具流 DOM 从 `36,095` 压至 **456**），关闭主窗口默认释放 WebView。

> 复现说明：常驻热态与单次进程物理内存分别由 macOS `vmmap -summary` 与 `/usr/bin/time -l` 采集；内置引擎基准源码见 [`crates/kivio-agent-sdk/examples`](crates/kivio-agent-sdk/examples)，长会话渲染基线见 [`docs/perf/chat-rendering-baseline.md`](docs/perf/chat-rendering-baseline.md)。

---

## 3. 屏幕级工具：翻译、OCR 与 Lens

常驻系统托盘，无需额外安装截图与划词工具，按下全局热键即可处理屏幕任意内容：

<table>
<tr>
<th width="50%" align="center">Lens 冻结屏幕标注与视觉问答</th>
<th width="50%" align="center">截图 OCR 翻译浮窗</th>
</tr>
<tr>
<td width="50%" align="center"><img src="docs/screenshots/lens-formula-extraction.gif" width="100%" alt="Lens 视觉问答与公式提取"></td>
<td width="50%" align="center"><img src="docs/screenshots/screenshot-translation.png" width="100%" alt="截图翻译"></td>
</tr>
</table>

- **四重翻译模式** — 支持输入浮层 **快速翻译**、跨应用 **选中翻译**、**截图 OCR 翻译**，以及将译文直接还原绘制回原画面位置的 **替换翻译**。
- **Lens 屏幕取景与交接** — 热键冻结当前屏幕，框选区域或点选窗口，内置箭头、矩形与马赛克标注；支持当场多轮视觉追问、提取公式代码，并可一键将截图与对话交接回主窗口继续深挖。
- **系统与离线双 OCR** — 默认零体积调用系统原生识别（macOS Apple Vision / Windows OCR），亦可在设置中一键安装 RapidOCR 离线识别包。

---

## 4. 自动化工作流与扩展套件

<table>
<tr>
<th width="50%" align="center">可视化节点自动化画布</th>
<th width="50%" align="center">Kivio Study 学术文献与双语精读</th>
</tr>
<tr>
<td width="50%" align="center"><img src="docs/screenshots/automation-canvas.png" width="100%" alt="自动化工作流画布"></td>
<td width="50%" align="center"><img src="docs/screenshots/kivio-study.png" width="100%" alt="Kivio Study 文献库"></td>
</tr>
</table>

- **数字员工（Bots）与多平台消息渠道（IM）** — 为专项角色创建拥有独立家目录、长期记忆与事项看板的数字员工，并可在「设置 → 消息渠道」一键挂载 **13 大免公网 IP 平台**（飞书 / 企业微信 / 个人微信 / QQ 官方 & OneBot 个人号 / Telegram / 钉钉 / Discord / Slack / KOOK / Mattermost / Matrix / macOS iMessage），支持扫码接入、智能私聊/群聊路由、实时分段气泡、本地文转图、语音转文字、群聊上下文与 IM 侧远程审批（详见 [消息渠道说明](docs/im-channels.md)）。
- **节点自动化与定时任务** — 侧栏「任务」同时提供类 n8n 的可视化 **自动化** 画布（串联触发器、可插拔槽位 Agent、HTTP、命令与条件分支）与按日历/Cron 向绑定对话投递消息的 **定时任务**。
- **Kivio Study 论文精读** — 可按需启用的内置扩展，支持多级文献集、DOI 书目检索、自动隔离环境的 **PDF2zh** 论文双语对照翻译、带页码溯源问答与 Pandoc 多格式导出。
- **完整知识与创作组件** — 内置本地知识库、Milkdown 富文本笔记、图像/视频生成媒体站、Skills 与 MCP 插件市场、12 套明暗主题及进程内原生绘制的墨墨桌宠。

---

## 下载与安装

前往 [**GitHub Releases**](https://github.com/ZMGID/kivio/releases/latest) 下载最新版本：

- **macOS (Apple Silicon)**：`Kivio.Desktop_*_aarch64.dmg`
- **Windows 10 / 11 安装版**：`Kivio.Desktop_*_x64-setup.exe`（需系统自带 Edge WebView2）
- **Windows 便携版**：`Kivio.Desktop_*_x64-portable.zip`（解压后直接运行 `Kivio Desktop.exe`）

> [!IMPORTANT]
> **macOS 首次打开与权限说明**：当前安装包采用临时签名（未公证）。首次启动若被拦截，请**右键应用 → 打开**，或执行：
>
> ```bash
> xattr -cr "/Applications/Kivio Desktop.app"
> ```
>
> 屏幕工具需在系统设置中授予 **辅助功能** 与 **屏幕录制** 权限。若升级版本后仍提示未授权，请退出应用，在对应权限列表中删除旧条目后重新添加。

### 快速开始

1. **选择模型或本地 CLI**：打开应用完成首次引导。本机已装的 CLI 可直接在顶栏选用；内置 Agent 与翻译可在「设置 → 供应商」填写 API Key、[登录供应商账号](docs/provider-oauth.md) 或连接本地推理端口。
2. **关联项目目录**：按 `⌘⇧K` / `Ctrl+Shift+K` 打开工作台，在侧栏「项目」绑定代码目录以启用 Git Worktree 与右侧审查 Dock。
3. **热键调用屏幕工具**：在任意界面按 `⌘⇧G` / `Ctrl+Shift+G` 呼出 Lens 框选提问，或按 `⌘⇧A` / `Ctrl+Shift+A` 截图翻译。

---

## 默认热键

所有快捷键均可在「设置 → 快捷键」中修改并自动检测冲突：

| 功能 | macOS | Windows | 功能 | macOS | Windows |
| :--- | :---: | :---: | :--- | :---: | :---: |
| **打开聊天** | `⌘ ⇧ K` | `Ctrl + Shift + K` | **选中翻译** | `⌘ ⇧ T` | `Ctrl + Shift + T` |
| **关闭聊天窗口** | `⌘ ⇧ W` | `Ctrl + Shift + W` | **截图翻译** | `⌘ ⇧ A` | `Ctrl + Shift + A` |
| **快速翻译** | `⌘ ⌥ T` | `Ctrl + Alt + T` | **替换翻译** | `⌘ ⇧ R` | `Ctrl + Shift + R` |
| **Lens 视觉问答** | `⌘ ⇧ G` | `Ctrl + Shift + G` | **截图标注** | `⌘ ⇧ S` | `Ctrl + Shift + S` |

---

## 本地开发

需要 Node.js `20.19+`、npm、Rust 工具链及 Tauri 2 平台依赖（macOS 另需 Swift 编译 OCR 助手）：

```bash
npm install
npm run dev                  # 启动数据独立隔离的 Kivio Dev 开发版
npm run build                # 构建正式发行包（开发包用 npm run build:dev）
npm run architecture:check   # 校验模块依赖边界
npm run lint && npm run typecheck && npm test
cargo test --manifest-path src-tauri/Cargo.toml   # Windows 用 powershell -File scripts/win-cargo-test.ps1
```

<details>
<summary><strong>开发隔离、架构文档与常见问题</strong></summary>

- **开发环境隔离**：`Kivio Dev` 使用 `com.zmair.kivio.dev` 独立数据目录、技能目录与端口，不会覆盖正式版 `com.zmair.kivio` 数据（请勿在两个版本同时续聊同一条外部 CLI 原生会话）。修改 `chat-protocol` 后请执行 `npm run protocol:generate && npm run protocol:check`；模型资料库由 [`kivio-models`](https://github.com/ZMGID/kivio-models) 维护。
- **多 Worktree 共享 Rust 构建缓存（可选）**：频繁开多个 Git Worktree 并行开发导致 `src-tauri/target` 体积膨胀或重复编译时，可按需在本机选用第三方 Cargo 分支 [`huacnlee/cargo`](https://huacnlee.github.io/cargo/)（自动跨 worktree 共享依赖并按配额回收，非必需；CI 与正式发包仍使用官方 Cargo）。
- **深入阅读**：[架构总览](docs/ARCHITECTURE.md) · [领域术语](CONTEXT.md) · [统一工程规范](docs/engineering-standards.md) · [消息渠道（IM）](docs/im-channels.md) · [Kivio Agent SDK](crates/kivio-agent-sdk/README.md) · [备份与恢复](docs/backup.md) · [无头测试探针](docs/chat-probe.md)
- **数据存储路径**：无需注册账号，数据保存在本机 `~/Library/Application Support/com.zmair.kivio`（macOS）或 `%APPDATA%\com.zmair.kivio`（Windows）。
- **导入的原生会话为何固定原 CLI 续聊**：导入仅生成本地展示快照并建立会话绑定，历史真身仍由原 CLI 维护（见 [ADR-0001](docs/adr/0001-imported-cli-conversations-stay-on-their-cli.md)、[ADR-0002](docs/adr/0002-imported-history-is-a-snapshot.md)）。

</details>

---

## 社区与贡献

欢迎提交 [Issues](https://github.com/ZMGID/kivio/issues) 与 PR（较大改动请先开 Issue 讨论，规范见 [`docs/agents/issue-tracker.md`](docs/agents/issue-tracker.md)）。

<table>
<tr>
<td width="160" align="center">
<img src="docs/screenshots/qq-group.png" width="136" alt="Kivio QQ 群 1104450740">
</td>
<td valign="middle">
<strong>Kivio 交流与反馈</strong><br><br>
• 官方交流 QQ 群：<strong>1104450740</strong><br>
• 问题反馈与建议：<a href="https://github.com/ZMGID/kivio/issues">GitHub Issues</a> · 版本下载：<a href="https://github.com/ZMGID/kivio/releases">GitHub Releases</a>
</td>
</tr>
</table>

## Star History

[![Star History Chart](docs/star-history.svg)](https://github.com/ZMGID/kivio/stargazers)

## License

[GPL-3.0-or-later](LICENSE) © ZM
