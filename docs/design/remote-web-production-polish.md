# 远程网页与手机端「成品级」优化设计方案

> 基于对 **OpenCode**（Tauri + Web 共享前端架构）、**T3 Code**（多端控制面与移动响应式）、**Open WebUI / LobeChat**（移动端 Web AI 聊天与 PWA/软键盘/上传最佳实践）及 **Happy**（移动端 Coding Agent 断线续连与审批）的深度调研，结合本仓库现有代码逐项排查，将当前的远程访问从「可用原型」升级为「日常顺手的成品级体验」。

---

## 1. 标杆项目深度调研与核心经验提炼

| 标杆项目 | 最值得借鉴的工程实践 | 对应本项目的直接落地 |
| :--- | :--- | :--- |
| **OpenCode** (`packages/app` + `packages/desktop`) | 1. 显式平台能力边界（`PlatformProvider`），桌面专属入口在 Web 端不呈现为点不动或报 403 的假按钮；<br>2. 监听 `document.visibilitychange` 在移动端 App 切回前台时立即重建实时流并同步会话。 | 1. 统一 `isRemoteWebSession()` 守卫，干净隐藏纯桌面入口（独立弹窗 Popout、本机麦克风语音通话、宿主机目录选择器、远程管理页）；<br>2. 在 `remoteBridge.ts` 监听 `visibilitychange` + `online`，切回前台立刻探活/重连并触发协议与目录追平。 |
| **T3 Code** (`apps/web` + `apps/server`) | 1. 宿主机后台服务与桌面窗口生命周期解耦，不因关掉桌面窗口而中断远程客户端；<br>2. PWA `manifest.webmanifest`（`display: "standalone"`）提供全屏原生 App 形态；<br>3. 窄屏下将多列检查器/侧栏转换为单一浮层抽屉，保持极低延迟。 | 1. 宿主机在远程服务运行中点击主窗口关闭按钮时，自动走 `hide()` 保活而非销毁 `chat` WebView；<br>2. 补齐 `public/manifest.webmanifest` 与 iOS 主屏元信息；<br>3. 完善移动端侧栏抽屉、右侧 Dock 全屏浮层及弹窗防溢出。 |
| **Open WebUI / LobeChat** | 1. **绝不用 `position: fixed` 放聊天输入框**，外层 App Shell 锁死 `overflow: hidden` + `overscroll-behavior: none`，仅消息列表内部滚动；<br>2. 用 **`window.visualViewport` (`resize` + `scroll`)** 动态设置根容器真实可视高度，根治 iOS Safari 弹起软键盘时顶栏飞出屏幕与页面乱弹；<br>3. 移动端 `+` 直接调用原生 `<input type="file" multiple>` 唤起系统「相册 / 拍照 / 文件」，超大图前端 Canvas 压缩后上传；<br>4. 左边缘右滑拉出侧栏、左滑收起，全局 `touch-action: manipulation` + 去点击闪框。 | 1. `remoteBridge.ts` 接入 `visualViewport` 实时驱动 `--kv-vvh` / `--kv-vvt`，配合 `remote-mobile.css` 锁死外层滚动与软键盘跟随；<br>2. `remoteBridge.ts` 拦截 `plugin:dialog\|open`（非目录模式），在浏览器内唤起原生 `<input type="file">`，自动压缩大图并经既有 `chat_save_pasted_image` / `chat_save_pasted_attachment` 安全落盘返回 `paste-*` 路径，同步在后端白名单放行受控 `chat_inspect_attachment_paths`；<br>3. `Chat.tsx` 增加轻量的左缘右滑展开 / 抽屉左滑关闭手势。 |

---

## 2. 7 大改造模块详细工程规格

### 模块 1：宿主机关窗保活与受控附件路径检查（Rust 后端）
- **关窗保活（`src-tauri/src/lib.rs`）**：
  - 在 `WindowEvent::CloseRequested` 处理 `window.label() == "chat"` 时：
    - `let remote_running = window.app_handle().try_state::<Arc<remote_web::RemoteWebGateway>>().is_some_and(|gw| gw.is_running());`
    - 只要 `keep_chat_window_alive || remote_running`，就执行 `api.prevent_close()` + `hide_chat_window(...)`，彻底根治“关掉电脑窗口、手机远程立瘫”的问题。
  - 在 `src-tauri/src/remote_web/mod.rs` 增加轻量只读方法 `pub fn is_running(&self) -> bool`。
- **手机端上传附件白名单与安全边界（`src-tauri/src/remote_web/backend.rs` + `server.rs`）**：
  - 在 `rpc_allowed` 中放行 `"chat_inspect_attachment_paths"`，并在 `validate_args` 中强制校验其 `paths` 数组中**每一个路径都必须位于 `<temp_dir>/kivio-chat-paste/paste-*`**（与 `attachments` 复用同一条严格路径约束，严禁探测宿主机任意路径！）。
  - 将 `/api/v1/rpc` 请求体上限从 `4 MiB` 适度提升至 `16 MiB`（`MAX_RPC_BYTES = 16 * 1024 * 1024`），保证手机上传高清图片或 PDF/Word 文档不被 413 截断。
- **静态托管支持 PWA 清单（`src-tauri/src/remote_web/server.rs`）**：
  - 确保 `/manifest.webmanifest`（`application/manifest+json`）与 `/icon.png` 在 dev 代理和生产 `asset_resolver()` 均正常返回且符合 CSP。

### 模块 2：iOS / Android `visualViewport` 软键盘追踪与 App Shell 防回弹
- **运行时追踪（`src/api/remoteBridge.ts`）**：
  - 在 `installRemoteTauriBridge` 中注册 `window.visualViewport` 的 `resize` 与 `scroll` 监听（以及 `window.resize` 兜底）：
    - 写入 `document.documentElement.style.setProperty('--kv-vvh', `${Math.round(vv.height)}px`)`；
    - 写入 `document.documentElement.style.setProperty('--kv-vvt', `${Math.max(0, Math.round(vv.offsetTop))}px`)`；
    - 检测软键盘是否弹起（`window.innerHeight - vv.height > 120`）时打上 `data-keyboard-open="1"`（键盘弹起时自动省去冗余底部 `env(safe-area-inset-bottom)` 留白，让输入栏紧贴键盘上沿，无难看大白边！）；
    - 当 `vv.offsetTop > 0` 且处于键盘态时平滑修正，防止 iOS Safari 把顶栏滚出屏幕；
    - 卸载桥接时完整清理监听器与 CSS 变量。
- **样式锁滚动（`src/styles/remote-mobile.css`）**：
  - `@media (max-width: 767px)` 下 `html, body` 设置 `overflow: hidden; overscroll-behavior: none; position: fixed; inset: 0; width: 100%;`；
  - `#root` 和 `.chat-window-shell` 高度使用 `height: var(--kv-vvh, 100dvh); transform: translateY(var(--kv-vvt, 0px));`；
  - 全局移动端加入 `-webkit-tap-highlight-color: transparent` 与 `button, a, input, textarea { touch-action: manipulation; }`；
  - `[data-keyboard-open="1"] .chat-composer-footer` 底部 padding 收缩为 `6px`（贴紧键盘），非键盘态保留 `calc(10px + env(safe-area-inset-bottom))`。

### 模块 3：移动端切后台回前台瞬时重连与状态追平
- **实现（`src/api/remoteBridge.ts`）**：
  - 监听 `document.visibilitychange`（当 `document.visibilityState === 'visible'`）与 `window.addEventListener('online', ...)`：
    - 若当前 WS 非 `OPEN`：立即取消退避定时器并重置 `retry = 1000`，0ms 触发重连；
    - 若当前 WS 看似仍 `OPEN`（iOS 后台挂起常见“半开死连接”）：立即发送一次探测 `ping` 并设定 2.5s 极速看门狗；2.5s 内未收到 `pong` 则立即主动 `close()` 触发瞬时重连！
    - 重连收到 `hello` 后，除了触发 `chat-protocol-channel-reset` 同步运行中消息外，同步触发一次 `chat-conversations-changed`（刷新可能新增的对话/标题/未读标），确保后台期间发生的一切变更 100% 追平。

### 模块 4：手机端浏览器原生选图 / 拍照 / 上传文件
- **实现（`src/api/remoteBridge.ts`）**：
  - 拦截 `plugin:dialog|open`：
    - 若 `args.directory === true`：明确返回 `null`（浏览器无法选择宿主机本地目录）；
    - 若 `args.directory !== true`（文件/图片附件选择）：
      1. 创建隐藏 `<input type="file">`（按 `args.multiple` 设置 `multiple`，按 `args.filters` 生成合理的 `accept`），触发 `.click()`，等待 `change` 或取消事件（安全处理移动端取消文件框不触发 `change` 的情况，配合 `focus` 兜底 resolve `null` 避免 Promise 永不结束！）；
      2. 对每个选中文件：
         - **图片（`image/*` 且非 SVG/GIF）**：若超过 `1.5 MB` 或长边超过 `2048px`，在客户端离屏 `<canvas>` 等比缩放到最长边 `2048px`（JPEG `0.85` 质量）以大幅提速并省视觉 Token；
         - 转为 base64 后调用既有受控 RPC：`chat_save_pasted_image`（图片）或 `chat_save_pasted_attachment`（普通文件，单文件上限 `10 MiB` 友好报错）；
      3. 将宿主机返回的 `paste-*` 路径数组（或单个路径）原样返回给 `InputBar.tsx`！
  - `InputBar.tsx` 无需改动即可调用 `chat_inspect_attachment_paths` 展示缩略图预览并在发送消息时把附件传给 AI！

### 模块 5：彻底清理远程浏览器下的「死按钮 / 假入口」
- 新增共享极简判断辅助 `isRemoteWebSession()`（导出自 `src/api/remoteBridge.ts`，检查 `document.documentElement.dataset.remoteWeb === '1'`）：
  1. **`src/chat/Sidebar.tsx`**：远程模式下隐藏底部 `<VoiceTrigger />`（宿主机本地声卡语音通话在手机浏览器不可用）；隐藏每个会话右键/悬停菜单里的「在新窗口打开（Popout）」；
  2. **`src/chat/ChatConversationPane.tsx`**：远程模式下隐藏 `<VoiceComposerOrb />`；
  3. **`src/chat/ComposerAddMenu.tsx`**：远程模式下隐藏「添加附加目录（打开宿主机文件夹对话框）」，只保留清晰可用的「添加文件/图片附件」；
  4. **`src/chat/ConversationContextMenu.tsx`**：远程模式下隐藏「独立窗口打开（Popout）」「打开项目文件夹」等纯本机桌面项；
  5. **`src/styles/remote-mobile.css`**：手机窄屏下收束所有弹出菜单/模型选择框/右键菜单的 `max-width: calc(100vw - 16px)` 与视口内对齐，彻底防止弹层裁切出屏。

### 模块 6：手机边缘手势（左缘右滑拉出侧栏 / 左滑关闭）
- **实现（`src/chat/Chat.tsx`）**：
  - 仅在 `isMobileViewport && !settingsPanelActive && chatView !== 'onboarding'` 时挂载轻量被动触摸监听器：
    - 抽屉关闭时：起点 `clientX <= 26`（左边缘）且水平右滑 `dx > 56`、`|dx| > |dy| * 1.5` → 展开侧栏抽屉；
    - 抽屉打开时：任意位置向左滑 `dx < -56`、`|dx| > |dy| * 1.5` → 关闭侧栏抽屉；
  - 完全不干扰正文上下滚动、代码块内部左右横滑和浏览器手势。

### 模块 7：PWA 原生全屏形态（添加到主屏幕）
- 新增 `public/manifest.webmanifest`：
  - `name`: `"Kivio"`, `short_name`: `"Kivio"`, `display`: `"standalone"`, `start_url`: `"/#chat"`, `background_color`: `"#fdfcfa"`, `theme_color`: `"#fdfcfa"`, 图标引用 `/icon.png`；
- 更新 `index.html`：
  - 添加 `<link rel="manifest" href="/manifest.webmanifest" />`
  - 添加 `<link rel="apple-touch-icon" href="/icon.png" />`
  - 添加 `<meta name="apple-mobile-web-app-capable" content="yes" />`
  - 添加 `<meta name="mobile-web-app-capable" content="yes" />`
  - 添加 `<meta name="apple-mobile-web-app-status-bar-style" content="default" />`
  - 添加 `<meta name="theme-color" content="#fdfcfa" />`
  - `viewport` 加上 `interactive-widget=resizes-content`（兼顾 Android Chrome 原生软键盘缩排）。

---

## 3. 分步施工与验收矩阵

| 阶段 | 涉及文件 | 验收标准 |
| :--- | :--- | :--- |
| **Phase A（后端）** | `src-tauri/src/lib.rs`、`src-tauri/src/remote_web/{mod,backend,server}.rs` | `cargo test --lib "remote_web::"` 新增测试覆盖 `is_running`、`chat_inspect_attachment_paths` 仅放行 `paste-*` 拒绝宿主机任意路径、`/manifest.webmanifest` 正确返回 |
| **Phase B（桥接与 PWA）** | `public/manifest.webmanifest`、`index.html`、`src/api/remoteBridge.ts`、`src/api/remoteBridge.test.ts` | 单测覆盖 `visualViewport` 软键盘 CSS 变量与 `data-keyboard-open`、`visibilitychange` 瞬时探活重连、`plugin:dialog\|open` 浏览器文件上传与目录拒绝 |
| **Phase C（死按钮清理、手势与移动端样式）** | `src/chat/{Chat,Sidebar,ChatConversationPane,ComposerAddMenu,ConversationContextMenu}.tsx`、`src/styles/remote-mobile.css` | 远程模式下零无效死按钮、左缘右滑/左滑手势单测、手机窄屏弹层不溢出 |
| **Phase D（全量验证与实机复核）** | 全仓检查 + Playwright 手机端模拟（含键盘弹起模拟、文件上传、手势与多屏截图） + 重启 `npm run dev` | `architecture:check`、`lint`、`tsc`、`test:packaging`、`vitest`、`cargo test` 全部通过 |
