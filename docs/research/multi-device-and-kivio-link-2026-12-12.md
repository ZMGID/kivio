# Kivio 多设备协同与 Kivio Link 全链路架构调研及实施总纲

- **归档日期**：2026-12-12
- **参考基线**：`pingdotgg/t3code` 主分支（Commit `918983ef16`，2026-12-11）+ Kivio 当前代码基线（`v4.0.7`）
- **关联规范**：[Kivio 统一工程规范](../engineering-standards.md)、[领域词汇与不变量](../../CONTEXT.md)、[Kivio 架构说明](../ARCHITECTURE.md)、[远程网页一期设计](../design/remote-web-phase1.md)

---

## 1. 核心架构定调：宿主执行、多径直连、云端零数据转发

Kivio 多设备体系完全采用与 T3 Code 同构的 **「计算与状态归属宿主环境（Server-Owned Environment）+ 多端共享控制面（Multi-Environment Client Runtime）+ Kivio Link 零信任边缘穿透」** 模型：

### 1.1 两条铁律
1. **主力工作电脑自己就是 Server（`Environment`），绝不拿云端数据库同步业务状态**：
   - 每台运行 Kivio 后端服务的机器（桌面端内置服务、`kivio up` 无头后台守护进程、SSH 远端机器、Linux VPS）都是一个独立的 `Environment`，拥有持久唯一的 `environmentId`（UUIDv4）。
   - 代码文件、外部 CLI 代理进程（Claude Code / Codex / Gemini / Pi 等）及其原生会话绑定、PTY 终端、Git Worktree、Bot 家目录、13 路 IM 渠道长连接、定时任务与本地 SQLite 全部**只跑在所属宿主机器本地**。
   - 手机、网页（`app.kivio...` 或局域网 PWA）、另一台电脑的 Kivio 桌面端均为**遥控客户端（Client）**：客户端绝不用自己的文件系统、凭据或本地时钟替代宿主状态；连桌面端自己的 UI 连接本机内置后端也走同一套环境抽象（支持关闭本机后端纯作远程遥控器，也支持一个侧栏同时连「本机 + 家里主力机 + 云端 VPS」）。
2. **传输层与云端完全解耦——本地直连零云端依赖，外网穿透零业务流量过自家服务器**：
   - **纯直连路径（0 云端依赖）**：同一局域网 Wi-Fi（`192.168.x.x:3773`）、Tailscale（含 `Tailscale HTTPS`）、VPN、公网域名或桌面托管 SSH 隧道下，设备与宿主**点对点直接建立 HTTP + WebSocket 连接**，无需登录云账号，断外网照常满速运行。
   - **`Kivio Link` 云端穿透路径（对标 T3 Connect）**：当手机在户外 5G 而主力电脑在家庭 NAT 路由器后时，`Kivio Link` 云端（Cloudflare Workers）**只充当“身份核验与一次性门票介绍人（Broker）”**，绝不转发聊天 WebSocket 或文件流量。宿主在后台托管运行 `cloudflared` 打通到 Cloudflare 全球边缘节点，实际业务流量路径为：
     `客户端 ↔ Cloudflare 最近边缘节点 (Post-Quantum TLS) ↔ 宿主本地 cloudflared ↔ 宿主 Kivio Server (127.0.0.1)`
   - **多路由无感热切**：即便设备通过 `Kivio Link` 账号自动发现并连上宿主，宿主也会向已授权客户端汇报自身局域网与 Tailscale 地址；人在外面走 Cloudflare 隧道，**回家连上 Wi-Fi 后客户端后台静默探测并自动切回局域网千兆直连**，出门断 Wi-Fi 再自动切回隧道。

```mermaid
flowchart TB
  subgraph Clients["多端控制面 (共享 src/environment-runtime)"]
    DesktopUI["Kivio 桌面端 UI (可同时挂载本机 + N 台远程主机)"]
    WebPWA["Kivio Web / 手机 PWA (独立托管源或宿主直出)"]
    MobileApp["移动端客户端 (推送 / 灵动岛实时进度)"]
  end

  subgraph KivioLink["Kivio Link 云端控制面 (Cloudflare Workers + Postgres + DO)"]
    Auth["云账号认证 (OAuth2 / PKCE / Device Grant)"]
    Broker["Link Broker (仅签发 DPoP 绑定一次性引导票据，不走业务数据流)"]
    TunnelMgr["托管 Cloudflare Tunnel 分配与 5 分钟闲置回收器"]
    PushHook["脱敏进度推送 (APNs/FCM) & 离线 Webhook 暂存 (Durable Object)"]
  end

  subgraph Hosts["多宿主执行环境 (Rust KivioHostServer)"]
    HostMain["主力台式机 / Mac (alwaysOn: true)"]
    HostLaptop["随身笔记本 (alwaysOn: false)"]
    HostVPS["远程 Linux VPS (kivio up 无头守护 / Desktop SSH)"]
  end

  Clients <-->|"路径 A: Loopback / LAN / Tailscale HTTPS / SSH 点对点直连"| Hosts
  Clients <-->|"路径 B: Kivio Link 托管 Cloudflare Tunnel 端到端直连"| Hosts
  Clients -.->|"1. 请求 DPoP 公钥绑定的一次性 Bootstrap 凭据"| Broker
  Broker -.->|"2. Ed25519 双向验签健康检查 & 请求宿主签发凭据"| Hosts
  TunnelMgr -.->|"动态创建/回收专属隧道域名"| Hosts
  Hosts -.->|"Ed25519 签名上报脱敏运行状态摘要"| PushHook
  HostMain <-->|"Peer Links (持久跨机委派 / SSE 实时流 / Git Bundle 连代码热迁移)"| HostVPS
```

---

## 2. Kivio 现有代码基线盘点与结构性改造点

Kivio 已有 [`src-tauri/src/remote_web/`](../../src-tauri/src/remote_web/mod.rs)、[`src/api/remoteBridge.ts`](../../src/api/remoteBridge.ts)、[`src-tauri/src/chat/protocol.rs`](../../src-tauri/src/chat/protocol.rs) 与 [`src-tauri/src/app_mcp/peers.rs`](../../src-tauri/src/app_mcp/peers.rs) 四块基础，升级到完整多设备体系需要解决以下 **5 个核心架构差异**：

| 模块 | Kivio 当前实现 | 目标架构改造（对标 T3 Code 并契合 Kivio 工程规范） |
| :--- | :--- | :--- |
| **宿主 RPC 执行引擎** | [`remote_web/backend.rs`](../../src-tauri/src/remote_web/backend.rs) 调 `ensure_rpc_window` 强依赖隐藏的 `remote-standby` Tauri WebView，经 `window.on_message` 转发 IPC | **彻底去 WebView 化**：Axum HTTP/WS 路由直接调用纯 Rust 业务层入口（与本地 Tauri command 共用同一套领域函数与内部事件总线），支持无 GUI 的 `kivio up` 纯无头守护运行 |
| **前端连接与寻址模型** | [`remoteBridge.ts`](../../src/api/remoteBridge.ts) 劫持全局单例 `window.__TAURI_INTERNALS__`，仅能连 1 台宿主；桌面端只能连本机 | **引入 `src/environment-runtime/`**：用 `(EnvironmentId, EntityId)` 复合键隔离多宿主状态；不引入 Effect-TS，采用精简 TypeScript 状态机统一管理 `PrimaryLocal` + N 台远程环境 |
| **认证与跨源会话** | `remote_web/auth.rs` 使用静态 `master_token` + `HttpOnly; SameSite=Strict` Cookie（仅限同源网页，不支持多主机跨域或跨路由漫游） | **升级为 ES256 DPoP 密钥绑定令牌 + 30s 一次性 WS Ticket**：令牌与域名解耦、每次请求按当前路由 URL 现签 DPoP Proof，天然支持跨域多主机与 `隧道 ↔ 局域网` 零重登热切 |
| **凭据安全存储** | T3 Code 桌面端使用 `ElectronSafeStorage`（系统钥匙串）；Kivio 已有 `0700/0600` 原子 JSON 规范 | **严格执行 Kivio 禁系统钥匙串红线**：所有宿主私钥、会话哈希、桌面客户端 DPoP 私钥与远端 Token 一律存放在 `app_data_dir()/kivio_link/` 下（`0700` 目录、`0600` 文件、`temp + fsync + rename`）；Web 端用 IndexedDB `extractable: false` WebCrypto 密钥 |
| **静态与媒体资源访问** | `/api/v1/asset?path=...` 依赖同源 Cookie 鉴权（多主机跨域下 `<img>` / `<video>` / `<iframe>` 无法带自定义认证头） | **升级为 HMAC 签名资产 URL（`/api/v1/assets/<signed-token>/<name>`）**：1 小时有效、30 分钟时间分桶命中浏览器缓存、响应时二次核对 `(dev, ino)` 并支持 `html_render` 同目录相对资源沙箱 |

---

## 3. Kivio 全领域状态归属三分法（防脑裂设计）

Kivio 拥有比 T3 Code 丰富得多的领域模块，所有可变状态按以下三分法严格定界，**绝不做多主双向隐式同步**：

### 3.1 环境独占状态（Environment-Owned：活在哪台宿主，就在哪台宿主唯一落盘与执行）
- **聊天对话、集（Set）、项目（Project）、附加目录、钉住顺序**。
- **外部 CLI 代理进程、原生会话绑定、工作目录与 Git Worktree**。
- **OMP 子代理（`running / idle / parked / aborted`）与代理间 IRC 消息总线**。
- **Bot（数字员工）全生命周期**：`<appDataDir>/bots/<slug>/`（`SOUL.md`、`MEMORY.md`、专属技能、`Items` 交付看板、Bot 间私聊）。
- **消息渠道网关（`ImGateway` 13 大平台连接器）**：
  - **关键防脑裂约束**：飞书、企微、微信 iLink、QQ、Telegram、钉钉、Discord、Slack 等出站长连接**只允许在持有该 Bot 的唯一宿主环境上运行**，绝不允许其他登录了同一 `Kivio Link` 账号的电脑重复拉起同一凭证的连接器。其他设备通过连接该宿主环境的 RPC 实时查看通道状态灯、审批配对码与处理 `NeedsYou` 事项。
- **定时任务（含操作系统原生 `FileWatch`、Shell 前置预检、Webhook）与自动化画布运行实例**。
- **知识库向量库、Kivio Study 文献库及 PDF 翻译/批注资产**。
- **环境级业务设置**：模型供应商与 API Key / OAuth、MCP 服务池、默认运行权限档位（沿用后端 `{ epoch, revision }` CAS 版本校验；目标环境离线时禁止静默回退写往本机环境）。

### 3.2 宿主物理硬件专属（Host-Physical-Only：仅本机桌面端就地执行）
- **屏幕级工具**：划词替换翻译、截图 OCR、Lens 视觉问答、桌宠（Desktop Pet）、全局快捷键、窗口焦点控制。远程 Web/手机端通过环境能力位隐藏本机屏幕操作入口。
- **语音输入适配**：本机桌面端继续用原生声卡 helper（`voice_codex_native`）；手机与远程端采用客户端采集 `PCM16` 音频流经 RPC 上传宿主转写或走 `GPT-Live` 编排。

### 3.3 客户端本地偏好（Client-Local：仅保存在当前控制设备）
- 已连接环境注册表（`ConnectionCatalog`）、各环境的可用路由列表与用户自定义路由顺序、已手动移除的云环境黑名单。
- 当前设备的 ES256 DPoP 密钥对、短期访问令牌缓存、各环境的离线只读投影缓存（Shell Snapshot + 最近打开的对话快照）与未发出草稿。
- 当前设备的 UI 外观偏好（主题明暗、字号缩放、侧栏折叠宽度、界面语言）以及跨机器新建对话的**负载均衡权重配置**。

---

## 4. 核心子系统源码级机制与协议规格

### 4.1 环境身份、单数据目录排他锁与描述符探针
1. **环境 ID 无锁原子初始化**（参考 T3 `ServerEnvironment.ts`）：
   - 首次启动在 `kivio_link/environment_id` 同目录生成临时文件写入 UUIDv4 并 `fsync`，使用硬链接 `fs::hard_link(tmp, dest)` 原子发布（已存在则不覆盖），辅以 `.recovery` 恢复文件保证多进程并发初始化收敛到同一 ID。
2. **`server-owner.sqlite` 崩溃安全的单目录排他锁**（参考 T3 `serverOwnership.ts`）：
   - 弃用普通 PID 锁文件（`SIGKILL` 或断电后残留会阻塞下次启动）。宿主启动时打开专用空库 `server-owner.sqlite` 执行 `PRAGMA busy_timeout = 250; BEGIN EXCLUSIVE;` 并在整个进程生命周期保持句柄打开——即使进程被 `SIGKILL` 强杀，OS 内核也会立即释放 FD 锁。
   - **POSIX `fcntl` 锁巡检禁忌**：后台每 5 秒调用异步 `fs::metadata(lock_path)` 检查 `(dev, ino)` 未被外部删除替换；**严禁在同进程内对该文件再次 `open` + `close`**（POSIX 下关闭同一 inode 的任何 FD 都会释放整个进程在该文件上的排他锁）。
   - **桌面端与本地后台守护进程（`kivio up`）协同**：若桌面端启动时检测到本机同版本 `kivio up` 已持有 `server-owner.sqlite`，桌面端渲染进程直接作为本地客户端接入该守护进程（无需杀掉重起，不打断正在跑的 Agent 任务），仅本机屏幕级工具（Lens/划词）在桌面壳进程内运行。
3. **非阻塞公开存活探针 `GET /api/v1/descriptor`**：
   - 无需鉴权，返回 `{ environmentId, label, serverVersion, protocolVersion, dbMigration, platform: { os, arch, machine }, alwaysOn, capabilities }`。
   - 由于所有客户端路由竞速与死连接检测都高频打这个接口，涉及磁盘读取的动态字段（`alwaysOn`、环境自定义名称、云发布状态）必须包裹 **1 秒超时单飞刷新 + 内存上次快照兜底（Stale-While-Revalidate）**，杜绝磁盘 I/O 抖动导致客户端误判机器掉线。
4. **`alwaysOn` 常驻主机 vs 随身笔记本自学习算法**（参考 T3 `alwaysOn.ts`）：
   - 以 5 分钟为 1 个时间槽（每天 288 槽），在宿主本地滚动记录最近 3 天的在线槽位数组。
   - 过去 3 个完整日中有 **≥2 天在线满 22 小时（≥264 槽）** 判定为 `alwaysOn: true`；有 **≥2 天不足 22 小时** 判定为 `alwaysOn: false`（留出 1 天维护重启容错）；测量不满 2 整天时返回缺省（按常驻对待）。
   - 客户端缓存该标记：当笔记本合盖离线（`alwaysOn: false`）且还有其他机器在线时，手机端启动**不等待该笔记本超时、不弹红字报错**，跨机负载均衡也自动避开它。

### 4.2 DPoP 零信任认证与三种配对流程
**信任边界原则**：`Kivio Link` 云端身份（账号 JWT）与宿主环境会话（Environment Session）完全隔离——云端永远拿不到宿主会话 Token。

```mermaid
sequenceDiagram
  autonumber
  participant C as 客户端 (持有 ES256 DPoP 私钥)
  participant L as Kivio Link 云端 (Ed25519)
  participant H as 宿主 Kivio Server (Ed25519)

  C->>L: connectEnvironment(云账号 Token, environmentId, 客户端 DPoP 公钥指纹)
  L->>H: POST 托管隧道 /api/v1/cloud/mint (携带云端 Ed25519 签名 JWT + Nonce)
  Note over H: 1. 验签云端公钥 & Nonce/JTI 防重放<br/>2. 若开启新设备审批则核查本地已批准 DPoP 指纹白名单
  H-->>L: 返回绑定该客户端 DPoP 指纹的一次性 Bootstrap 凭据 + 宿主 Ed25519 签名回执
  L-->>C: 验签宿主回执 (绑定 requestNonce 与指纹防隧道后伪造) 后透传给客户端
  C->>H: POST /oauth/token (一次性 Bootstrap 凭据 + ES256 DPoP Proof)
  H-->>C: 签发 1 小时有效、绑定 DPoP 公钥的环境 Access Token
  C->>H: POST /api/v1/auth/ws-ticket (DPoP 签名请求换取 30s 一次性 Ticket)
  C->>H: WebSocket Upgrade /ws/v1?ticket=... (Upgrade 时再次核验同一把 DPoP 公钥)
```

1. **局域网 / Tailscale / 公网直连一次性配对**：
   - `kivio pair` 或桌面设置页生成 5 分钟有效的一次性配对链接。若跳往独立托管 Web 端（如 `https://app.kivio.../pair?host=...#pair=<secret>`），目标地址放 Query，**配对密钥必须放在 `#fragment` 锚点中并在前端读取后立刻 `history.replaceState` 抹除**，确保密钥绝不上传到静态托管服务器。
   - 兑换得到的直连 DPoP 会话单次 Token 有效期 **1 小时**，客户端后台协程提前 **60 秒** 用同一把 DPoP 私钥调宿主 `/oauth/token` 原地续期，宿主将当前存活 WebSocket 平滑续挂到新有效期而不踢线；连续 **30 天** 无活动才需重新扫码配对。
2. **`Kivio Link` 云引导会话（禁宿主自续期）**：
   - 经 `Kivio Link` 兑换的环境 Token 有效期同样为 **1 小时**，但标记 `subject = "cloud-connect"`，**禁止直接在宿主上自续期**，每次到期前由客户端重新走 `Kivio Link` 申请新 Bootstrap 凭据——从而保证用户在云端解绑设备或修改密码后，即使宿主处于无外网通知状态也能在 1 小时内彻底切断访问。
   - **新设备二次短码审批（`requireConnectDeviceApproval`）**：宿主开启后，未在宿主本地白名单内的 DPoP 公钥指纹请求 `/oauth/token` 时返回 `approval_pending` 及由公钥指纹派生的短核验码；客户端每 **4 秒** 轮询重试（最多 150 次 / 10 分钟），由已连接老设备或宿主 CLI 一键批准该指纹。
3. **从 `Kivio Link` 一键升级为独立局域网直连（`bindToSessionKey`）**：
   - 在已通过 `Kivio Link` 连上宿主时，对自动学到的局域网路由点击「直接配对」，宿主签发**绑定当前会话 DPoP 公钥指纹**的一次性配对码并在局域网地址兑换——即使局域网是明文 HTTP 被嗅探，其他人没有该设备私钥也无法抢兑；同时客户端标记 `pairedOver: "kivio-link"`，退出云账号时自动连带清理这些衍生路由。

### 4.3 多路由自动发现、防降级校验与 500ms 抢跑热切
1. **默认路由优先级排序**（支持用户手动拖拽覆盖）：
   `loopback (0)` > `lan (1)` > `tailnet / vpn (2)` > `public (3)` > `ssh (4)` > `kivio-link relay (5)`
2. **宿主智能网卡广播（`DirectEndpoints`）**：
   - 启动期对 `169.254.169.254:80` 做 300ms 原生 TCP 直连探测（绕过代理）：一旦识别自身运行在 AWS/GCP/Azure/阿里云/Hetzner 等云虚拟机上，**自动屏蔽所有客户端根本无法互通的云内网私网 IP**，仅广播 Tailscale 网卡地址。
   - Linux 下遍历 `/sys/class/net/<bridge>/brif` 向下追踪 3 层 `lower_*`，剔除无物理网卡上联的 Docker/容器虚拟网桥；Windows 下按 MAC 前缀剔除 Hyper-V/WSL 宿主机虚拟网卡；Tailscale Serve 开启时须先自检 `https://<magicDnsName>` 返回匹配的 `environmentId` 才对外广播。
3. **客户端路由安全三原则**：
   - **绝不采信远端汇报的 `loopback`**（`127.0.0.1/localhost` 指向客户端自己）。
   - **零凭据先行验身**：拨号前先发无凭据 `GET /api/v1/descriptor`（`cache: "no-store"`，局域网 2.5s~3s 超时），核对 `environmentId` 完全匹配才允许发认证请求；仅在 HTTPS 或 Loopback 路由上将验身结果短期缓存 5 秒省 1 次 RTT（明文 HTTP 局域网切 Wi-Fi 后 IP 可能变成别人的电脑，绝不跨次复用）。
   - **严禁 HTTPS 凭据向明文 HTTP 降级（`sendsTokenInClear`）**：凡通过 HTTPS、Loopback 或 Tailscale 配对签发的凭据，禁止借用到自动学到的明文 `http://` 局域网地址上。
4. **500ms 抢跑竞速（Responsive Head-Start）与 60s 在线热切**：
   - **建连竞速**：并发向所有可用路由发起 `checkDescriptor`。默认模式下给排在前面的直连路由（LAN / Tailscale）共享 **500ms 抢跑窗口**——在家几毫秒内 LAN 响应直接连；在外 LAN 沉默满 500ms 立即放行 `Kivio Link` 隧道建连，绝不傻等 2.5s 超时（Android 端可选严格按保存顺序等待以兼容蜂窝与局域网并存路由表）。
   - **后台升级热切**：当目前连接在次优路由（如 `Kivio Link`，路由索引 `> 0`）时，每 **60 秒**（及收到网络恢复事件、学到新路由时）并发 `preflight` 所有更高优路由；连续沉默的路由探测间隔指数退避至最高 **30 分钟**（网络变化时重置）；若某高优路由 `preflight` 成功但正式握手失败，打入 **5 分钟冷静期** 防止在弱 Wi-Fi 边缘反复断连抖动。

### 4.4 `Kivio Link` 云端服务（适配低配 Linux VPS 自托管单二进制架构）与隧道自愈
> **针对自有低配 Linux VPS 的工程适配**：T3 Connect 依赖 Cloudflare 专有 Workers + Postgres + Cloudflare Managed Tunnels API；而在 Kivio 自有低配 Linux VPS 部署场景下，`Kivio Link` 应收敛为**本地交叉编译的轻量级 Rust 单二进制服务 `kivio-link-server`（嵌入式 SQLite WAL，常驻内存 < 30 MB，严禁在低配服务器上现场编译）**，内置「零信任 DPoP Broker 控制面 + 纯出站多路复用加密反向隧道（`kivio_tunnel`）」，同时保留可选 `cloudflare_tunnel` 扩展接口。回家或同 Tailscale 下客户端自动通过 `500ms` 抢跑与 `60s` 后台热切走局域网直连，日常大流量自动卸载出低配 VPS。

1. **`kivio-link-server` 核心表结构（SQLite WAL / Postgres 通用 7 张精简表）**：
   - `link_environment_credentials`：环境公钥、出站凭据哈希、吊销时间。
   - `link_environment_links`：`(user_id, environment_id)` 绑定、标签、托管隧道开关、推送与离线暂存 Webhook 开关。
   - `link_managed_endpoint_allocations`：专属子域名、`tunnel_id`、`dns_record_id`、**`generation`（乐观锁代数）**、`recovery_enabled`、`tunnel_released_at`。
   - `link_host_requests`：支持无头机器 `kivio link --for <email>` 免登录生成绑定申请，7 天内在已登录手机/电脑上核对机器码批准。
   - `link_dpop_proofs`：`(thumbprint, jti)` 防重放记录（**注意不建 `expires_at` 二级索引**，避免高频鉴权写放大）。
   - `link_mobile_devices` / `link_live_activities` / `link_agent_activity_rows` / `link_delivery_attempts`：移动推送状态（`delivery_attempts` 表须配置 `fillfactor = 80` 与 `autovacuum_vacuum_scale_factor = 0.01` 避免死行堆积引发 WAL 同步卡顿）。
   - `link_upstream_api_pauses`：Cloudflare API 返回 `429` 时写入全局冷却时间戳，跨所有 Worker 实例统一暂停调配/回收。
2. **闲置隧道回收与乐观代数锁**：
   - 宿主正常下线或断连满 **5 分钟**（从未连上过的新建隧道满 **60 分钟**）后，Cron Reaper 并发（上限 8，总预算 90s，起始页按时间槽轮转防饥饿）删除闲置 Cloudflare Tunnel 释放配额，但**保留域名分配行并记录 `tunnel_released_at`**（客户端诊断明确显示“机器离线”而非“无权限”）；宿主重新上线时凭环境私钥签名自动重建隧道。
   - 桌面端版本升级重启（写入 1 分钟有效 `update-restart` 标记）期间**保留隧道不释放**，省去重启后的 DNS 与路由传播延迟。
3. **宿主侧 `cloudflared` 三重自愈守护**：
   - **防孤儿进程账本（`RelayClientLedger`）**：在 `kivio_link/relay-clients/<pid>.json` 原子记录 `cloudflared` 与宿主进程的 `{ pid, start_time, cmdline }`，宿主崩溃重启后精确比对启动时间清理残留 `cloudflared`；升级 `cloudflared` 二进制采用**新进程注册成功后再停旧进程**的蓝绿热替换。
   - **QUIC 被墙/阻断自动降级 HTTP/2**：实时解析 `cloudflared` 输出，若连续 3 次启动 QUIC 注册超时，或 5 分钟窗口内出现 3 次跨多连接通道的 QUIC 断流 / 30 次停滞，自动切换 `--protocol http2` 重启并持久化记忆 24 小时（若 HTTP/2 未能注册则标记 `suspect` 自动回滚）。
   - **死边缘 IP 巡检与强杀兜底**：每 30 秒检查本地 metrics `127.0.0.1:<port>/ready`，连续 6 次 `503` 自动重启；终止进程时若 `SIGTERM` 满 **5 秒** 未退出立即升级 `SIGKILL`（应对死 HTTP/2 连接无视 `SIGTERM` 的通病）。

### 4.5 状态同步：三级游标追赶、幂等发件箱与移动端唤醒三路赛马
1. **全局单调 `application_sequence` 与两级订阅流**：
   - **全局轻量骨架流（`ShellStream`）**：同步项目、集、Bot 看板计数、所有活跃/钉住/未读对话，以及每组**最新 25 条已完结对话**（更早的已完结对话折叠为 `olderSettled` 计数按需分页拉取；空闲子代理默认隐藏，仅保留运行中子代理及其完整祖先链，当休眠子代理被唤醒时自动补发祖先链快照）。
   - **三级断线游标追赶（`planShellResume`）**：
     - **Tier 1（精确事件流 `events`）**：客户端缓存的 `serverVersion + dbMigration` 一致、缓存未超 12 小时、落后步数 `<= 1000` 且区间事件 JSON `<= 8 MiB` → 直接重放增量事件。
     - **Tier 2（脏聚合行直推 `changes`）**：超出事件预算，但落在服务端内存环形 `ShellChangeLog`（记录最近 **50 个** 变更过的会话/项目/Bot 聚合 ID）覆盖范围内 → 直接查询并只推这 ≤50 个实体的当前最新行。
     - **Tier 3（裁剪快照 `snapshot`）**：落后超过 50 个聚合实体或跨版本升级 → 下发最新裁剪版骨架快照。
   - **`openingSession` 握手流水线**：WS 刚连通即并发请求 `subscribeShell`，返回数据先暂存内存，待 `initialConfig` 校验 `environmentId` 通过后立即应用，省 1 个完整 RTT。
   - **单会话详情流（`ThreadStream`）**：保留并升级 Kivio 现有 `ChatProtocolState` 的 25ms 合帧与有界快照，重连落后 `<= 128` 条事件且 `<= 1 MiB` 时增量补齐，否则返回最新轮次有界窗口 + `historyCursor` 向上滚动分页；流式文本采用 `{ offset, chunk, done }` 前缀增量编码。
2. **弱网幂等发件箱（`ThreadOutbox` + `CommandReceiptStore`）**：
   - 所有写操作携带客户端生成的 `commandId`（UUID），服务端在业务落盘同一 SQLite 事务内记录 `command_receipts`，重复投递直接幂等返回已有回执。
   - **离线新建会话防重发守卫**：客户端发件箱中待发的新建对话，在重连后必须等 `shellStatus === "live"` 追平列表——确认列表里不存在该 `threadId` 才真正重发，若已存在则直接移除本地乐观项。
3. **WebSocket 防误杀心跳、滑动窗口 ACK 与移动端唤醒「三路赛马」**：
   - **防误杀心跳**：仅在实际向 Socket 写出 `Ping` 帧后才启动超时计时，避免后台标签页或手机挂起冻结定时器导致唤醒瞬间误判超时；大流量 RPC 流启用滑动窗口批量 ACK（`wsAckWindow`）提升高延迟链路吞吐。
   - **移动端从后台切回前台的三路并行竞速**（0 闪屏、0 白屏傻等）：
     1. `0ms`：旧 Socket 立即发 `probe`（屏幕保持原内容，不弹重连遮罩）。
     2. `150ms`（未收到回复）：后台静默拨号建**备胎新连接**（拨号前先每隔 300ms 阶梯发 3 个 HTTP 探针排空系统连接池中假死的 Keep-Alive 连接）。
     3. `500ms`：对比旧 Socket `inboundFrames` 帧计数与新鲜 HTTP 探针——HTTP 通而旧 Socket 零进帧则立即确诊半开死连接。
     4. **裁决**：旧连接先回包则销毁备胎并记 `confirmedResumes`（TCP 保序无丢包，现有订阅零重连继续跑）；备胎新连接先完成同步则原子替换底层会话，界面零闪烁无缝接管。
   - **滑动手势优先落盘**：移动端每次编码 JSON 写入本地 SQLite/IndexedDB 缓存前均等待 `waitUntilScrollIdle`，绝不在手指滑动列表时抢占主线程。

### 4.6 多主机算力协同、持久 Peer Links 与连代码热迁移
1. **同仓库跨机自动聚类与实时算力负载均衡**：
   - 按 Git 远端规范化标识（优先 `upstream`，其次 `origin`，支持 Monorepo 子路径 `canonicalKey::relativePath`）自动将不同机器上的同一仓库聚合为逻辑项目组。
   - 开启新对话自动均衡时，拉取各候选机器 15s 内新鲜硬件快照（剔除 `CPU >= 95%`、`可用内存 <= 5%`、未就绪对应 CLI/Provider 或权重为 `0` 的机器），**常驻机器（`alwaysOn !== false`）无条件优先于笔记本**，同级按以下公式选分最高者：
     $$\text{Score} = \text{weight} \times \text{cpuCount} \times (1 - \text{cpuUtilization}) \times \frac{\text{availableMemoryBytes}}{\text{totalMemoryBytes}}$$
2. **升级 `/peer/v1` 为持久化多路由 `PeerLinks` + `PeerThreadRelay` SSE 流**：
   - 将 [`src-tauri/src/app_mcp/peers.rs`](../../src-tauri/src/app_mcp/peers.rs) 从“1 小时纯内存 + 手工本地端口转发 + 2 秒轮询”升级为持久化在 `kivio_link/peers.json` 的 30 天滑动有效期链接，原生支持 `Kivio Link` 隧道域名与 Tailscale HTTPS 直连，收紧权限天花板（`Kivio-Mode-Limit` + `linkOrigin` 围栏）。
   - 用 SSE 实时流中继（`PeerThreadRelay`，20s 心跳 / 75s 超时）替换 2 秒轮询：手机哪怕只配对了机器 A，也能实时只读观看机器 A 委派到机器 B 上的子任务流式输出，并支持一键铸造配对码直连机器 B。
3. **对话连带未提交 Git 代码跨机器热迁移（Continue on another machine）**：
   - 将当前对话关联分支的未推送 Commit、**暂存区（Index）与工作区未提交修改（含新文件临时快照 Commit）** 及子代理分支打包为单个 `<= 50 MiB` 的 **Git Bundle**，上传至目标机器新建独立 Worktree 原子解包还原（失败则完整 `undo` 回滚），并携带裁剪后的对话上下文与附件无缝续跑，原机器旧会话转为只读跳转入口。
4. **桌面端远程 `localhost` 预览回环隧道与四跳连接诊断**：
   - 桌面端预览远程机器的 `http://localhost:<port>` Web 服务时，在本地起固定 SOCKS5 代理（macOS 经 `lsof`、Linux 经 `/proc/net/tcp` 校验连接发起方必须是当前 OS 登录用户 UID），仅将回环流量经 WebSocket 隧道转发至远程主机 `/api/v1/preview/tunnel`，失败直接报错绝不静默回退到本机 `localhost`。
   - 所有连接错误统一标注 `{ hop: "device" | "relay" | "tunnel" | "server", via, failureCause, traceId }`，在设置与连接浮层直接渲染 `本设备 → Kivio Link → 主机隧道 → 主机服务` 四跳可视化排障引导。

---

## 5. 分阶段实施路线图（Phase 1 → Phase 4）

遵循 [Kivio 统一工程规范](../engineering-standards.md)「短流程、单一归属、每阶段独立闭环验证、及时移除旧重复路径」，按以下四期推进：

### Phase 1：宿主去 WebView 化、单目录排他锁与 DPoP 直连基座（本仓 Rust 后端先行）
- [ ] **解耦 `remote_web` 隐藏 WebView 依赖**：重构 `src-tauri/src/remote_web/backend.rs`，让 HTTP/WS RPC 直接分发至纯 Rust 命令/服务入口与统一事件广播中心，移除 `remote-standby` 隐藏窗口；抽出 `kivio up` 无头启动能力。
- [ ] **单数据目录排他锁与生命周期**：落地 `server-owner.sqlite` `BEGIN EXCLUSIVE` 排他锁 + 5 秒无 FD `stat` 巡检，以及桌面端对本机同版本守护进程的自动复用。
- [ ] **Descriptor 探针、DPoP 认证与签名资产路由**：
  - 新增 `GET /api/v1/descriptor`（含原子 `environmentId`、3 天 288 槽 `alwaysOn` 统计、智能网卡 `directEndpoints` 发现与云 VM 私网 IP 抑制、1s 超时内存兜底）。
  - 在 `app_data_dir()/kivio_link/`（`0700/0600` 原子 JSON，**零系统钥匙串**）落地 ES256 DPoP 配对兑换、1h 原地续期会话、30s 单次 WS Ticket。
  - 落地 30 分钟时间分桶 + `(dev, ino)` 校验的 `/api/v1/assets/<signed-token>` 签名资源与 `html_render` 子资源沙箱路由。

### Phase 2：前端多环境连接内核与丝滑状态同步（本仓 `src/environment-runtime/`）
- [ ] **多环境连接与状态隔离**：新增 `src/environment-runtime/`（`EnvironmentRegistry`、`EnvironmentSupervisor`、`ConnectionDriver`），将桌面本机设为 `PrimaryLocalTarget`，支持在桌面端与独立 Web/PWA 端同时挂载多台远程机器（含桌面一键托管 SSH 环境）。
- [ ] **三级游标同步与幂等 Outbox**：落地全局单调 `application_sequence`、`ShellStream` 裁剪快照（前 25 条已完结 + 运行中子代理链）+ `events / ShellChangeLog(50) / snapshot` 三级恢复 + `openingSession` 握手流水线 + `CommandReceipt` 幂等发件箱。
- [ ] **多路由竞速热切与移动端无闪恢复**：落地 `500ms` 直连抢跑窗口、`60s` 后台高优路由热切、`withIdleOnlyClientPings` 防误杀心跳、移动端切前台 `0ms Probe / 150ms 备胎拨号 / 500ms 帧差检测` 三路赛马与滚动空闲落盘。

### Phase 3：`Kivio Link` 云端单二进制服务、反向穿透隧道与实机部署
- [ ] **构建轻量级 Rust `kivio-link-server`（本地交叉编译部署，零远端编译）**：基于 Axum + SQLite WAL 实现云账号认证（Web / CLI PKCE / Device Grant）、`kivio link --for <email>` 免登录主机认领、Ed25519 + DPoP 双向验签 Bootstrap 凭据签发、新设备短码审批、内置纯出站多路复用反向隧道（含 5 分钟闲置休眠保域名记录、`generation` 乐观锁与流控背压，兼容可选 `cloudflared` 通道）。
- [ ] **宿主隧道守护与四跳诊断**：落地宿主侧隧道自动重连自愈（及可选外部隧道进程的 `RelayClientLedger` 孤儿清理、QUIC→HTTP/2 降级与 `/ready` 巡检），以及客户端四跳可视化连接诊断面板与远程一键升级通道。
- [ ] **后台通知与离线 Webhook 暂存**：接入宿主签名脱敏进度上报与每环境有界离线 Webhook 暂存队列，完成线上 VPS 实机端到端联调。

### Phase 4：多主机算力负载均衡、持久 Peer Links 与连代码热迁移
- [ ] **跨机逻辑项目聚类与实时算力负载均衡**：按 Git 远端自动聚合多机项目，基于 `alwaysOn` 与实时 CPU/内存快照自动路由新对话草稿。
- [ ] **升级 `/peer/v1` 为持久化多路由 `PeerLinks` + `PeerThreadRelay` SSE 流**：淘汰 1h 纯内存连接与 2s 状态轮询，支持未配对目标机的客户端跨机只读实时观流与一键直连配对。
- [ ] **会话 + Git 工作区热迁移（Continue on another machine）**：落地 `<= 50 MiB` Git Bundle 打包（未推送分支 + Index + 未提交工作树 + 子代理分支）、远端新 Worktree 原子还原回滚与上下文接力。

---

## 6. 实施红线与验收门禁

1. **凭据与仓库安全**：严禁使用任何系统钥匙串（`keyring` / macOS Keychain / Windows Credential Manager）；所有本机敏感凭据统一存放在 `app_data_dir()/kivio_link/`（目录 `0700`、文件 `0600`、`temp + fsync + rename`），Web 端用 IndexedDB `extractable: false` WebCrypto 私钥。严禁把部署服务器 IP、SSH 私钥或密钥路径提交进 Git 仓库。
2. **低配测试/生产服务器部署铁律**：所有部署到远程 Linux VPS 的二进制（如 `kivio-link-server`、无头 `kivio`）与前端静态产物**必须在本机完成交叉编译与构建后直接上传产物，严禁在远程服务器上执行任何编译或依赖构建（`cargo build` / `npm install` / `vite build` / `docker build`）**。部署前须先只读排查服务器上已有的线上站点、端口与反代配置，仅占用空闲端口与独立 systemd 服务，修改反代前备份并校验配置，确保零中断现有线上服务。
3. **代码与架构一致性**：不引入 Effect-TS 重写前端；遵守 `architecture-boundaries.json` 模块边界与全局 UI 组件复用规范；提交信息遵循 `docs/engineering-standards.md`（不写外部参考项目名）。
4. **全链路完成标准**：`npm run protocol:check`、`npm run architecture:check`、`npm run lint`、`npm run typecheck`、`npm run test`、`cargo test --manifest-path src-tauri/Cargo.toml` 及 `kivio-link-server` 测试全部通过，且完成「本机宿主 ↔ 线上 VPS `Kivio Link` ↔ 远端客户端连接、流式对话、签名资源、断线恢复、同网直连热切与跨机迁移」端到端实测。

