# 远程网页与 SSH 隧道 · 第一期

远程浏览器通过宿主机的内置网关打开同一个桌面 React 应用。登录后，`src/main.tsx` 先安装浏览器桥，再执行桌面端共用的设置与模型目录同步并挂载 `App.tsx`。对话、项目、Bot、Dock、设置、主题、Markdown、HTML 预览和审批沿用各自的桌面组件与后端业务入口。

## 启用与配对

在宿主机打开「设置 → Agent → 远程访问」并启用网关。默认地址为 `http://127.0.0.1:3773`。另一台设备可通过 `ssh -N -L 3773:127.0.0.1:3773 <host>` 转发后访问这一地址，也可使用设置页提供的局域网或 Tailscale 地址。

浏览器可用主口令或五分钟有效的一次性配对码登录。配对链接在读取 `#pair=` 后立即从地址栏移除该片段。登录签发 `HttpOnly; SameSite=Strict` 会话 Cookie。桌面设置页管理设备、撤销会话和重置主口令。配置与凭据保存在应用数据目录的 `remote_web/` 下，采用原子写入与 Unix `0700` / `0600` 权限。登录失败按来源 IP 限流。

## 共用前端与传输

| 入口 | 行为 |
| --- | --- |
| `GET /` | 发布版通过 Tauri AssetResolver 提供已嵌入的主应用资源。开发版优先代理回环地址上的 Vite 与 HMR，Vite 停止时读取主应用 `dist/`。入口 HTML 注入 `kivio-remote-web` 标记。 |
| `GET /api/v1/health`、`GET /api/v1/auth/me` | 返回应用版本并确认会话。 |
| `POST /api/v1/rpc` | 校验 Cookie、`X-Remote-Client: 1` 与同源 `Origin`，JSON 上限 16 MiB。经显式准入与宿主边界校验后将命令和参数传给现有 Tauri WebView，保留原始 JSON、二进制或命令错误。 |
| `GET /api/v1/asset?path=…` | 认证后仅按白名单读取应用数据目录中的静态媒体与附件子目录（`assets`、`conversations`、`media-station`、`artifacts`、`lens-history`、`notes`、`bots/<slug>/{inbox,references}`），规范化路径并拒绝越界、凭据、设置、外部 CLI 凭据目录和业务数据库。文件响应隔离活动内容。 |
| `GET /api/v1/preview?path=…` | 在浏览器中复用现有 HTML 预览解析与沙箱。 |
| `GET /ws/v1?ticket=…` | 登录后取用 30 秒有效的一次性票据。连接推送 `chat_protocol`、订阅的 `tauri_event` 以及 `session_revoked`。 |

浏览器每 25 秒发送心跳。断线后按 1–15 秒退避重试，恢复订阅并发出 `chat-protocol-channel-reset`，由主应用通过 `chat_sync_state` 补齐状态。

主口令管理、网关配置、系统窗口、截屏、全局快捷键、本机终端、MCP 探针、项目根目录修改、宿主命令/文件/剪贴板自动化节点与定时 Shell 预检仍由宿主机处理。浏览器窗口与文件对话框通过浏览器环境适配。Dock 工作区读取限于宿主机已登记的项目，附件上传沿用主应用的粘贴与保存流程。当宿主机以托盘最小化或开机自启运行且开启远程访问时，后端会自动准备隐藏的待命 WebView 以承接 RPC。

## 验证

Rust 实际监听回环 TCP，覆盖认证、RPC、受控资源、事件订阅、撤销和 HTML 标记。Vitest 使用实际 Tauri JS SDK 验证浏览器桥的 Channel、窗口和事件接口、重连与错误处理。打包测试检查主应用的资源映射。
