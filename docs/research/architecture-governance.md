# 架构治理进度与任务池

基线 `f87872ac`，隔离分支 `codex/architecture-governance`，2026-12-04。工程规则以[统一工程规范](../engineering-standards.md)为准。已有[架构地图](../ARCHITECTURE.md)、[状态生命周期与锁顺序](../architecture-state-ownership.md)和[产品 ADR](../adr/)分别维护长期事实。本页记录调查、取舍、验收和未决事项。

## 执行顺序与验收

1. 核对组合根、模块登记、状态所有者、持久化边界、扩展及构建入口。保留基线测试和真实依赖。
2. 让边界诊断和依赖图读取同一份解析结果，保留例外和循环证据，包含没有导入的文件。
3. 从前端、Rust 与构建工具的独立调查中选择有真实调用方的重复实现。每批列出语义差异，迁移所有等价调用方，删除原路径，复审并提交。
4. 核对变更影响的行为测试、类型与全仓门禁。分开记录实际运行、环境失败与尚需平台验收的项目。

## 基线

前端的模块声明由根目录 `architecture-boundaries.json` 持有。基线的 13 项边界夹具通过；扫描得到 2,703 对文件依赖，临时例外为零。检查覆盖生产 TS/TSX 的编译器可解析本地导入、类型引用、再导出和字面量动态导入。Vite 的扩展入口发现、Rust 事件、IPC 和样式加载需要在各自装配入口核对。

## 批次 1 · 前端依赖图和边界门禁

选择在现有 TypeScript 解析器上输出图，移除仅供测试使用的第二组查询入口。原先每次门禁扫描两次 AST、第三次遍历目录；现在同一份文件和导入证据驱动所有权检查、直接边及两类循环检查。`node scripts/check-architecture.mjs --graph` 输出可重建的清单。实仓检查 630 个节点（含 3 个作为导入目标的 JSON）、2,804 条带位置的导入、2,703 对不同依赖，所有端点均有归属。原 13 项门禁测试通过，无例外；夹具直接检查生产诊断。

## 批次 2 · macOS 安装包验收

发布与 macOS 测试工作流原先分别实现查找、挂载、签名及资源检查和卸载。现在两者调用 `scripts/check-macos-dmg.sh`，要求输出目录里恰有一个待发布镜像，资源和签名仍交给原检查器。隔离分支使用本机临时签名的 DMG 运行新旧检查，通过 199 个资源校验；删除必需资源、提供零个或两个镜像均被拒绝。集成工作树另跑 9 个打包测试。正式签名和发布属于发布流水线验收。

## 批次 3 · 模块内部的加载循环

原门禁允许模块内部出现急切加载循环。基线实仓图去除纯类型引用后没有文件循环；包含类型时有四组强连通分量，分别在 Chat（两组）、API 和 Settings。本批沿用现有 SCC 算法，拒绝同模块的同步导入与再导出循环，同时保留局部类型依赖和延迟加载的语义。混合默认值导入和命名 type 导入按运行时边计。新增夹具在旧检查器上漏报，在新检查器上通过；实仓门禁通过，例外为零。

独立复审核实了另一种漏报：带 import attributes 的字面量动态导入原先跳过。扩展夹具使用 JSON 私有文件，观察到旧版漏报、新版拒绝，14 项规则与全图通过。同步环门禁识别的是语法上的值导入。涉及纯类型的绑定应显式标记，构建器最终擦除隐式类型绑定的行为与静态边分类有别。

## 系统入口与依赖

下图列出由组装和契约定义的调用方向。前端逐文件图可由批次 1 的命令重建；Rust 包与特性依赖使用 `cargo tree --locked --manifest-path src-tauri/Cargo.toml` 及 `cargo tree --locked --manifest-path crates/kivio-agent-sdk/Cargo.toml -e features`。Cargo 包图不展示同一 crate 内各函数之间的调用。

```mermaid
flowchart LR
  Shell["React 窗口组合根"] --> Chat["Chat / Dock / 任务 / Bot"]
  Shell --> Settings["Settings / Onboarding"]
  Shell --> Lens["Lens"]
  Shell --> Host["扩展宿主"]
  Host -->|Vite glob| Study["Study 页面"]
  Study --> ES["扩展 SDK"]
  Chat & Settings & Lens & ES --> API["类型化前端 Adapter"]
  API -->|Tauri 命令、事件、channel| Native["桌面 Rust 宿主"]
  Native --> Repo["ConversationRepository / 领域存储"]
  Native --> Builtin["内置模型适配与运行时"]
  Builtin --> SDK["独立 kivio-agent-sdk"]
  Native --> Cli["外部 CLI 会话与协议适配"]
  Native --> OS["窗口、截图、热键、Swift OCR"]
  Native -->|编译注册| NS["Study 原生服务"]
  Cli -->|获授权工具| MCP["Kivio-server"]
```

| 检查范围 | 权威入口、技术选择与独立验收 |
|---|---|
| UI 与设计系统 | `DESIGN.md` 对应 `src/theme/theme.ts`、全局 CSS 和共享控件。渲染状态可用 Vitest 检查，涉及布局、焦点和动画时需真实浏览器。Dock 的确认弹窗还承担进行中操作的禁用与失败恢复，需先核对行为再决定是否迁移。 |
| 领域与业务规则 | `CONTEXT.md`、`docs/adr` 标记导入快照、外部会话绑定、手工排序、子代理和按需工具等不变量。内置 SDK 提供协议中立的循环和模型契约；桌面宿主负责产品规则，外部 CLI 保持各自续聊协议。 |
| API 与数据契约 | `src/api` 是 Tauri 适配入口；Chat、媒体站、WebDAV 与 Bot 枚举的生成文件由 `src-tauri/src/bin/export_chat_protocol.rs` 更新。扩展 SDK、历史导入和原生 IPC 属于兼容面。检查命令为 `npm run protocol:check`，SDK 另有独立消费方夹具。 |
| 状态与数据流 | 见[所有权清单](../architecture-state-ownership.md)。设置保存使用 epoch/revision，Chat 使用 run 或导航世代管理迟到结果。Git 当前状态来自仓库，窗口内按工作目录共享只读快照。 |
| 数据访问与缓存 | 会话及索引使用文件、CAS 和仓库锁。用量统计与知识检索使用 SQLite；后者另用 FTS/向量索引。Study 与设置保存有独立生命周期。原子替换只解决单文件的发布，不替代领域事务。 |
| 配置与环境 | Tauri 配置和编译身份决定应用数据目录、凭据服务名及 Dev/Test 默认值；`path_env.rs` 准备 GUI 子进程环境，`network_proxy.rs` 管理 HTTP 客户端。快捷键显式恢复预设与开发版首次启动保留不同语义。 |
| 错误与重试 | `api.rs` 决定模型传输重试与 key failover，模型适配层处理协议特有的降级。页面普通失败交给 `AppNotice`；模态内可恢复错误、时间线终态和后台诊断有各自承载位置。 |
| 日志与可观测性 | 用量读写入口 `usage.rs`、`usage/store.rs`；模型请求调试由 `chat/request_debug.rs` 处理，CLI 诊断另有自己的采集开关和清理。原生工具输出和用户消息走各自的存储契约。 |
| 权限与身份 | Tauri 窗口能力、MCP 凭据、外部 CLI 沙箱与 provider OAuth 约束不同主体。`src-tauri/capabilities`、`app_mcp.rs`、`external_agents`、`provider_oauth` 是各自入口。未改动授权规则和凭据。 |
| 命名与边界 | `architecture-boundaries.json` 管理前端模块；Rust 桌面库、独立 SDK、Study 源码扩展、官网静态站与构建脚本有不同分发边界。按 `lib.rs` 的实际注册定位宿主服务，避免把目录层级当作依赖图。 |
| 工具函数与基础设施 | 局部显示格式先核对舍入、缺失值、单位和提示语义。UsageStats 的十亿单位和有效数字、聊天紧凑计数与任务空值占位都是真实可见差异。文件写入要区分应用私有记录、保留用户文件权限的工作区编辑和独占发布请求。 |
| 测试、构建与开发 | `package.json`、`.github/workflows/ci.yml` 和 `agent-sdk.yml` 分别负责前端、桌面与独立 SDK；macOS 测试与正式发布共用 DMG 验收。Swift OCR 是平台产物，Word 面板随应用构建，`website/` 单独发布。 |

### 原生模块定位

原生顶层名称以 `src-tauri/src/lib.rs` 的 `mod` 声明为准，包含按平台编译的模块。下表用于从产品动作找到修改入口。进入该入口后，仍应核对实际调用与特性开关。

| 修改对象 | 宿主入口与协作边界 |
|---|---|
| 会话、模型、工具和委派 | `chat` 持有会话、执行和协议。模型传输依赖 `api`、`provider_request`、`network_proxy` 和 `usage`；`external_agents` 管理外部 CLI；`native_tools` 提供宿主工具。独立 crate `kivio-agent-sdk` 由单独消费者编译验收。 |
| Bot、连接器和定时执行 | `bots` 经 Chat 创建或复用对话，`connectors` 对接消息渠道。`automation` 管理流程与节点，`scheduled_tasks` 管理定时向对话发送的任务；两者各自持有持久化和取消。 |
| 用户配置和可安装内容 | `settings` 持有持久设置及迁移，`app_data` 提供应用身份和目录。`self_config` 对设置和扩展执行受限操作；`agents`、`skills`、`plugins`、`market`、`prompts` 和 `offline_models` 分别负责各自内容及来源。`backup` 管理备份。 |
| 扩展、外部工具与访问凭据 | `extensions` 负责本地扩展准入，`extension_sdk` 和 `reading` 通过显式路径装入宿主。出站 MCP 使用 `mcp`，Kivio 对外提供工具使用 `app_mcp`。供应商身份由 `provider_oauth` 等适配，`opencode_free` 有独立服务适配。 |
| 工作区和内容 | `dock` 提供文件、Git 和终端等工作区功能；`notes`、`html_preview`、`html_render` 和 `web_search` 分别处理笔记、预览、渲染与搜索。Chat 的轮次差异属于会话恢复语义；仓库最新状态属于 Git 工作区。 |
| 窗口、截图、翻译和输入 | `windows`、`window_focus`、`shortcuts`、`fonts`、`desktop_pet` 与 `macos_hang_watchdog` 接入桌面生命周期。`lens_commands`、`lens`、`replace_translation`、`computer_control`、`capture_geometry`、`screenshot` 和 `sck` 连接交互与屏幕能力。OCR 包含 `macos_ocr`、`windows_ocr` 和 `rapidocr`；实时语音通过 `voice_codex` 和 `voice_live` 适配。 |
| 组装、系统服务与持久化 | `state` 组装状态所有者；`commands` 和 `lib.rs` 连接桌面调用。`atomic_file` 发布私有记录，`proc` 管理共用子进程机制，`path_env` 准备 GUI 进程环境。`updates` 管理更新；`utils` 内的既有操作按具体签名核对。 |

独立交付入口包括 `src-tauri/src/bin` 下的可执行程序、`extensions/study/word` 的 Word 面板、`src-tauri` 的 Swift sidecar、`public` 的启动资源及 `website` 的静态官网。官网和 Word 面板有自己的入口与样式生命周期。

## 已迁移的职责

| 批次 | 原有分歧、权威入口与取舍 | 回归证据 |
|---|---|---|
| 自动化持久化 · `5e4baa84`、`3f1520a8` | 定义和历史共用 `atomic_file` 的同目录临时文件、同步和替换。该原语从 Chat 收回到宿主，平级调用方全部迁移。领域锁、CAS、首次成功后清理、SDK 接口继续由原负责人维护。 | 磁盘上注入替换失败后旧记录可重开，临时文件清理。Unix 私有文件模式为 0600；工作区用户文件的权限契约和 Bot 受管文件的策略独立。 |
| Git 工作区 · `4a0756c2`、[ADR 0009](../adr/0009-git-worktree-snapshot-consumers.md) | 侧栏、标题栏和 Dock 按目录共享订阅、查询和版本，隐藏面板可保留展示。旧注册命令继续服务已有 IPC 调用方。 | 原组件组合在旧代码触发两个监听。129 项定向检查和使用临时真实 Git 仓库的 Chromium 交互覆盖逐文件统计、暂存、失败重试、迟到读取和重开历史。浏览器夹具替代原生 IPC 与文件监听。 |
| 快捷键 · `40cace38` | Rust、引导界面和设置的八个显式预设使用同一 JSON；首次启动仍由 Rust 按渠道决定。 | 恢复预设、引导提示、录制与 Dev/Test 空快捷键检查。 |
| 构建资源 · `777614a9` | 构建脚本按 Tauri 合并后的生效配置列举资源，仅清理打包器拥有的四个根。平台覆盖、混合映射、共享输出和 Windows 固定运行时作为边界处理。 | 两个隔离的真实 Cargo 构建检查空操作、文件增删后的重建与清理；三个 Rust 资源夹具、九个 Node 打包检查。 |
| 文本编辑菜单 · `77270841` | Chat 和 Settings 使用同一共享控件，删除 Settings 的转发入口。 | 46 项定向测试；Chromium 检查原生 dialog 的焦点、只读、选择和 Escape。 |
| 跨窗口编辑器 · `b619fdee` | 主窗口和独立聊天窗读取同一搜索偏好和附加目录别名；发送准备沿用已有规则。 | 复审与旧提交对比 snake/camel、缺失、空值、优先顺序。 |
| 侧栏 · `2271548c` | `conversationPins.ts` 管理全局置顶与组内手工行序。Bot 归属读取在 `conversationFields.ts`，选择动作类型回到会话领域。 | 独立运行新旧模块，1,000 组排序结果相同。覆盖项目、集、Bot 和最近列表。[ADR 0004](../adr/0004-sidebar-group-order-is-manual.md) |
| Bot 传输契约 · `9ba0aee0` | 七个枚举和启动提示前缀从 Rust 生成。前端保留既有导出名，容纳旧记录的可选字段仍按原兼容规则定义。 | 比较导出文件字节与枚举双向类型兼容，Bot 工作台 Chromium 用例。 |
| CLI 预设 · `832dae77` | Grok、Kimi、Codex 复用单行字段读取、键转义和字符串输出。各供应商独有的表结构与缺失字段处理留在原编辑器。 | 新旧实现比较 59 组读取、重建及写入；与编辑器、侧栏等相邻改动合计 9 个测试文件、85 项测试。 |
| 调试探针 · `f3dbf1a1` | 两个已有同语义的聊天探针共用独占发布；竞争生产者无法覆盖已发布的文件。 | 两个脚本各自的 `--self-test` 通过。子代理探针需要不同取消保证，见未决事项。 |
| 模型请求用量 · `8596f403` | 四个适配器的生成和流式路径在真实请求边界创建 `ModelCall`。它持有实际供应商、开始时间和用量归属，协议解析和继续请求留在适配器。 | 迁移前后 84 项模型测试均通过。本地 HTTP 验证 Anthropic 续步落两条账，总计 8 个输入、3 个输出 token；四种协议 401/403、流式与非流式各记一笔失败。 |
| Git 子进程 · `e0d0a99b` | 两处 Git 调用共用 `proc` 启动独立进程组和超时回收。Dock、GH 与 Chat 轮次差异保留各自的超时、stdin、输出上限和错误。 | macOS 临时真实仓库与后代进程验证了 stdin/stdout、非零退出、独立 session、组终止与 leader 回收。 |
| 协议生成 · `bd765a25` | 四个 TypeScript 产物共用模块头、导出前缀与行尾规则。 | 新旧格式化器逐项比较 84 个声明、四个 TS 和两个 JSON 产物；语义相同，媒体站的一处行尾空格消除。 |
| 共享样式 · `f57ea553` | 已有工程规范中，滚动条规则纳入原架构命令。PostCSS 检查 src 和 extensions 的生产 CSS 声明。 | 注入违规后真实 CLI 退出失败并列出确切行列；注释、示例、能力查询与自定义属性不触发。规则夹具共 15 项，实仓零例外。 |

## 复审后的任务池

| 状态 | 证据 | 下一步或保留理由 |
|---|---|---|
| 需产品决定 | 自动化执行开始后，部分节点和终态的历史写入错误没有反馈到执行事件。 | 确定无法保存时是否停止任务、如何通知用户和恢复，再修改 `automation/runner.rs`。 |
| 需兼容设计 | 子代理探针超时后必须取消尚待处理的请求。单独换成独占发布会让超时请求在应用重开后被执行。当前消费者先读再改名；生产者不能用可移植的原子操作比对并删除。 | 一起设计消费者认领、请求身份、截止时间和旧客户端互操作；用并发生产者、超时与重开夹具验收。本轮拒收会改变取消行为的补丁。 |
| 需平台设计 | macOS 合成登录 shell 的后代继承 stdout，三秒超时仍用了约五秒；即使 shell 成功退出，也可能等到后代关闭管道。 | 为共享的 macOS/Windows 路径采集设计有界读取，保留用户 shell 启动的合法后台服务，并在两种平台检查句柄和线程回收。 |
| 已有解析局限 | Grok/Kimi 编辑器读取带行末注释的 `base_url` 时连同引号和注释一起接收，旧提交行为相同。 | 扩展支持的 TOML 语法前明确自由编辑文本的往返契约，补充引号内井号、行末注释和重建测试。 |
| 保留领域差异 | 用量页和聊天计数的精度、任务空值提示、模态操作失败恢复、用户工作区文件权限分别有实际调用方；Shell 子进程的温和终止和外部 CLI 的 Windows Job 也有不同约定。 | 局部格式、文件写入和进程退出按实际契约维护。只迁移经证实等价的行为。 |
| 已检查加载语义 | 前端图含类型边时余下 Chat、API 两组分量。API 的运行时调用需要 `isTauriRuntime`；Chat 的页面加载与类型引用共同构成全图中的环。 | 两组均无纯同步值导入环。未来可从真实功能边界收紧类型归属，已有同步环和跨模块门禁持续运行。 |
| 需原生架构决定 | Chat 在 `chat/commands/reply.rs` 把开始和结束通知 Bots，Bots 在 `bots/mod.rs` 创建 Chat 对话并在 `bots/items.rs` 投递工作。Chat 入队和实际发送时都复查暂停态，两个失败面向不同受众。外部 CLI 还依赖 Chat 的持久化、审批、代际和原生历史。 | 保留两次准入检查。调整跨领域生命周期需要同时决定哪一侧负责投递、恢复和身份绑定，并用 ADR 0001、0002、0006 的历史兼容用例验收。 |
| 编辑器键盘导航 | 已存草稿自动聚焦后 14–42 毫秒内按 Home，Chromium 的原生选区先到开头再回到末尾，3/3 次复现。250 毫秒后 3/3 次停在开头。堆栈指向 ProseMirror 的焦点恢复逻辑。 | 粘贴应按派发瞬间的选区处理。编辑器需单独评估程序化聚焦与浏览器回退的契约，并在 Chromium、WebKit 与键盘输入法上验收。 |
| 需平台验收 | 浏览器可观察 DOM 和 Git 操作，文件监听、系统热键、原生窗口、真实签名和 Windows 进程退出另有平台依赖。 | 发布或合并前按变更影响执行目标平台桌面验收。此前运行的夹具与人工桌面操作分开计算。 |

本轮前端最终图包含 631 个文件节点、2,808 条带行号和种类的导入、2,708 对不同文件依赖。与基线的四组含类型引用的分量相比，快捷键与侧栏迁移移除了两组。对本机 Cargo 锁定版本运行了桌面包图和独立 SDK 特性图。
