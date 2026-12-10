# 消息渠道（IM Gateway）

Kivio 内置面向 **Bot（数字员工）** 的纯 Rust 多平台即时通讯网关（领域负责人：`src-tauri/src/im/`），零外部 sidecar、免公网 IP 出站直连。一个 Bot 可同时挂载多个消息渠道（`1 Bot ↔ N Channels`），一条渠道归属一个 Bot。

## 入口与界面

- **全局管理中心**：**设置 → Agent → 消息渠道**（路由 `#chat/settings?tab=im`，实现位于 `src/settings/im/`）
  - 支持筛选（全部 / 在线 / 待配对）、搜索、实时连接状态灯、一键重连、启停开关、陌生人 6 位配对码审批、渠道新增/编辑/删除与 IM 快捷指令参考。
- **Bot 内联入口**：打开任意 Bot 的设置面板（`BotImSection`，通过 `src/settings/public/im.ts` 接入），可直接查看该 Bot 挂载的全部 IM 渠道、快速挂载 **13 大平台**，并与全局管理中心共用同一份后端实时快照（`im-changed` 事件）。

## 支持平台与协议矩阵（共 13 大免公网 IP 平台）

全部 13 个平台均采用**纯出站连接或本机直连**（WebSocket 长连接 / HTTPS 长轮询 / macOS 本机 Messages），无需公网服务器、域名或 Webhook 反向代理：

| 平台 | 传输协议 | 接入方式 | 流式 / 即时反馈 | 渲染、引用与媒体能力 |
| :--- | :--- | :--- | :--- | :--- |
| **飞书 / Lark** | 官方 Protobuf WSS | 一键扫码建应用 / `App ID` + `App Secret`（飞书 / Lark 国际版） | 原生流式卡片 + `Typing` 表情回执 | Markdown 卡片（含表格压平）+ `parent_id` 引用正文拉取 + 图片与文件收发 |
| **企业微信（WeCom）** | 智能机器人 WSS | `Bot ID` + `Secret` | 原生流式回复 | Markdown（含表格压平）；首条被动回复、后续分段气泡与审批走主动发送 |
| **个人微信（WeChat）** | 腾讯 iLink HTTPS 长轮询 | 一键扫码登录（自动加入白名单） | `sendtyping` 输入中 + 实时分段气泡（默认开） | 纯文本清洗 + `ref_msg` 引用解析 + CDN AES-128-ECB 双向媒体（支持本地 T2I PNG） |
| **QQ 机器人** | 官方 Bot API v2 WSS | 一键扫码绑定（AES-256-GCM 解密）/ `AppID` + `AppSecret` | 私聊原生流式（`stream_messages`） | 原生 Markdown（`msg_type: 2`，无权限自动降级缓存）+ 出站媒体（上限 10 MiB，支持 T2I PNG） |
| **Telegram** | Bot API HTTPS 长轮询（支持独立代理） | `@BotFather` `Bot Token` | `sendMessageDraft` 流式草稿 + `✍️` 表情 + `typing` | 安全 Telegram HTML 转换 + 内联 `reply_to_message` 引用 + 媒体收发 + 内联审批按钮 |
| **钉钉（DingTalk）** | 官方 Stream Mode WSS | `Client ID` + `Client Secret` | 实时分段气泡 | Markdown（含表格压平）+ `sessionWebhook`/OpenAPI 主动推送 + 媒体下载与上传 |
| **Discord** | 官方 Gateway v10 WSS | `Bot Token`（开启 Message Content Intent） | `🤔` 表情回执 + `typing` + 实时分段气泡 | 原生 Markdown（1950 字分片）+ `referenced_message` 引用 + `@everyone` 识别 + 附件收发 |
| **Slack** | 官方 Socket Mode WSS | `Bot Token (xoxb-)` + `App Token (xapp-)` | 原生流式编辑（`chat.update`）+ `eyes` 表情 | Thread 话题回复 + Block Kit 审批按钮 + 文件下载与外部上传 |
| **QQ 个人号（OneBot v11）** | 正向 WS（NapCat / Lagrange / LLOneBot） | `WebSocket 地址` + 可选 `Access Token` | 实时分段气泡 | 消息段 & CQ 码解析 + `get_msg` 引用拉取 + Base64 传图（支持本地 T2I PNG）与群/私聊回复 |
| **KOOK（开黑啦）** | 官方 Gateway v3 WSS | `Bot Token` | `👀` 表情回执 + 实时分段气泡 | KMarkdown（含表格压平）+ `quote` 引用解析 + 媒体资源上传与下载 |
| **Mattermost** | WebSocket v4 + REST | `服务器地址` + `Bot Token` | `eyes` 表情回执 + `typing` + 实时分段气泡 | Markdown + `root_id` 话题与引用拉取 + 文件上传与下载 |
| **Matrix** | Client-Server v3 `/sync` 长轮询 | `Homeserver 地址` + `Access Token` | `typing` 保活 + 实时分段气泡 | `matrix_since` 游标持久化 + `m.mentions`/`@room` + `m.in_reply_to` 引用 + MXC 媒体收发 |
| **iMessage（macOS）** | 本机只读 `chat.db` + `osascript` | 无需密钥（需 macOS 完全磁盘访问与自动化权限） | 实时分段气泡 | `imessage_rowid` 游标防历史重放 + `attributedBody` 解码 + 安全 `argv` 传参 + 本机图片发送（支持本地 T2I PNG） |

## IM 对话体验与安全能力

网关内置面向真实聊天软件的全链路对话与风控能力：

1. **智能会话路由（`sessionRouting`）**
   - `smart`（默认）：**私聊**自动汇入 Bot 主对话（Home Chat），桌面端与手机端连续同步；**群聊**按群/话题自动建立独立子话题，互不串上下文。
   - `home_chat` / `per_external_thread`：全部汇入主对话，或按会话拆独立子话题。
2. **即时反馈三件套**：入站即触发原生表情回执（飞书 `Typing` / Telegram `✍️` / Discord `🤔` / Slack `eyes` / KOOK `👀` / Mattermost `eyes`）与定时 `typing` 保活；Bot 调用耗时工具超过阈值时推送轻量进度提示（`showToolStatus`）。
3. **实时边生成边分段（`realtimeSegmenting`）+ 拟人清洗**：在非流式分段模式下边接收模型增量边按句/段实时吐出气泡（保护代码块、表格、强调、URL 与小数），支持自动去掉短气泡末尾生硬句号（`stripTrailingPeriod`，微信/QQ/OneBot/iMessage 默认开）。
4. **本地文转图（Local T2I）**：复用 Kivio 内置无头浏览器渲染引擎（`src-tauri/src/html_render/`），在本地将包含复杂表格、代码块或超过字数阈值（默认 `320` 字）的回复渲染成浅色排版卡片 PNG 直接发给弱渲染平台（微信、无 Markdown 权限的 QQ、OneBot、iMessage；支持 `auto` / `always` / `off`，失败自动无感回退纯文本）。
5. **连发消息防抖合并（Debounce）**：默认 `1500 ms` 窗口合并连发短消息（可设 `0` 关闭，关闭时仍严格保序并保留引用/提及）；`/` 快捷指令与审批按钮即时直通。
6. **引用消息与群聊上下文（Group ICL）**：自动提取被引用消息正文与发送者注入提示词；群聊 `mention_only` 模式下将未触发的群消息缓存在有界内存滑动窗口（`groupContextWindow`，默认 15 条），被 `@` 时自动带入近期群聊背景；支持 **30 秒空 `@` 等待续接**、自定义**唤醒前缀（`wakePrefix`）**与**忽略 `@全体成员`（`ignoreAtAll`）**。
7. **入站语音自动转文字（STT）**：收到语音附件时，默认尝试调用本机已配置的 OpenAI 兼容供应商 `/audio/transcriptions`（默认模型 `whisper-1`，`.amr`/`.opus` 在本机装有 `ffmpeg` 时自动转码）将转写文本附加入轮次并保留原附件；无可用 STT 服务时静默跳过，不阻断对话。
8. **安全防护与远程协作**：支持发件人黑名单（`blockedSenders`）、每会话滑动窗口限流（`rateLimitPerMin`，默认 20 次/分钟）、陌生人 6 位配对码审批、外部消息安全围栏、`NO_REPLY` 静默抑制、定时任务与 `NeedsYou` 主动推送，以及快捷指令 `/new`、`/stop`、`/status`、`/approve`、`/always`、`/deny`、`/help`。

## 凭据存储与安全红线

遵循 [统一工程规范：严禁使用系统钥匙串存储凭据](engineering-standards.md#严禁使用系统钥匙串存储凭据)，IM 网关**绝对不使用系统钥匙串（macOS Keychain / Windows Credential Manager / Linux Secret Service / Rust `keyring`）**，避免开发重编译或应用升级签名变更反复弹出系统密码框。

- **非敏感元数据**：`<app_data_dir>/im/im.sqlite`（SQLite WAL），存储渠道配置、Bot 绑定、会话路由绑定、有界去重表、配对请求、轮询游标与不可逆的 SHA-256 `identity_fingerprint`（防同一上游账号重复挂载）。
- **敏感凭据**：`<app_data_dir>/im/credentials/<credential_ref>.json`，由 `src-tauri/src/im/credentials.rs` 串行锁保护，临时文件 + `fsync` + 原子 `rename` 写入，Unix 下强制目录 `0700`、文件 `0600` 权限，严禁写入业务 SQLite、日志或前端 IPC 快照；OneBot（可选 Token）与 macOS iMessage 支持无远程密钥直连。

## 模块结构与验证

- **Rust 后端**：`src-tauri/src/im/`
  - `mod.rs`（`ImGateway` 唯一领域负责人，与 `AppState` 并列由 Tauri `manage` 托管）
  - `types.rs` / `store.rs` / `credentials.rs` / `format.rs` / `t2i.rs` / `stt.rs` / `router.rs` / `commands.rs`
  - `adapters/{mod,ws,feishu,wecom,wechat,qq,telegram,dingtalk,discord,slack,onebot,kook,mattermost,matrix,imessage}.rs`
- **TypeScript 前端**：
  - `src/api/imContracts.ts`（命令与类型适配）
  - `src/settings/public/im.ts`（跨特性公开接口，供 `BotSettingsPanel` 挂载 `BotImSection`）
  - `src/settings/im/{ImChannelsTab,ImChannelModal,BotImSection,ImPlatformIcon,im.css,icons/*}`

常用验证命令：

```bash
cargo test --manifest-path src-tauri/Cargo.toml --lib "im::"
npm run architecture:check
npx vitest run src/settings/im/ImChannelsTab.test.tsx src/chat/bots/BotsWorkbench.test.tsx
npm run lint && npx tsc --noEmit
```
