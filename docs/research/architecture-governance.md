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
| API 与数据契约 | `src/api` 是 Tauri 适配入口；Chat、媒体站和 WebDAV 的生成文件由 `src-tauri/src/bin/export_chat_protocol.rs` 更新。扩展 SDK、历史导入和原生 IPC 属于兼容面。检查命令为 `npm run protocol:check`，SDK 另有独立消费方夹具。 |
| 状态与数据流 | 见[所有权清单](../architecture-state-ownership.md)。设置保存使用 epoch/revision，Chat 使用 run 或导航世代管理迟到结果。Git 当前状态来自仓库，窗口内按工作目录共享只读快照。 |
| 数据访问与缓存 | 会话及索引使用文件、CAS 和仓库锁。用量统计与知识检索使用 SQLite；后者另用 FTS/向量索引。Study 与设置保存有独立生命周期。原子替换只解决单文件的发布，不替代领域事务。 |
| 配置与环境 | Tauri 配置和编译身份决定应用数据目录、凭据服务名及 Dev/Test 默认值；`path_env.rs` 准备 GUI 子进程环境，`network_proxy.rs` 管理 HTTP 客户端。快捷键显式恢复预设与开发版首次启动保留不同语义。 |
| 错误与重试 | `api.rs` 决定模型传输重试与 key failover，模型适配层处理协议特有的降级。页面普通失败交给 `AppNotice`；模态内可恢复错误、时间线终态和后台诊断有各自承载位置。 |
| 日志与可观测性 | 用量读写入口 `usage.rs`、`usage/store.rs`；模型请求调试由 `chat/request_debug.rs` 处理，CLI 诊断另有自己的采集开关和清理。原生工具输出和用户消息走各自的存储契约。 |
| 权限与身份 | Tauri 窗口能力、MCP 凭据、外部 CLI 沙箱与 provider OAuth 约束不同主体。`src-tauri/capabilities`、`app_mcp.rs`、`external_agents`、`provider_oauth` 是各自入口。未改动授权规则和凭据。 |
| 命名与边界 | `architecture-boundaries.json` 管理前端模块；Rust 桌面库、独立 SDK、Study 源码扩展、官网静态站与构建脚本有不同分发边界。按 `lib.rs` 的实际注册定位宿主服务，避免把目录层级当作依赖图。 |
| 工具函数与基础设施 | 局部显示格式先核对舍入、缺失值、单位和提示语义。UsageStats 的十亿单位和有效数字、聊天紧凑计数与任务空值占位都是真实可见差异。文件写入要区分应用私有记录、保留用户文件权限的工作区编辑和独占发布请求。 |
| 测试、构建与开发 | `package.json`、`.github/workflows/ci.yml` 和 `agent-sdk.yml` 分别负责前端、桌面与独立 SDK；macOS 测试与正式发布共用 DMG 验收。Swift OCR 是平台产物，Word 面板随应用构建，`website/` 单独发布。 |

## 迁移记录与下一轮

| 状态 | 调查或决定 | 可复验的边界 |
|---|---|---|
| 已提交 | 两条自动化写路径使用既有原子写入，新运行首次成功落盘后才清理历史 | 定义保存及重开，历史替换失败保护原文件、无孤立临时文件。共享写入在 Unix 创建 0600 文件。 |
| 已提交 | 按工作目录合并 Git 快照，迁移侧栏、标题栏和 Dock，删除两条前端读方法；三个注册的原生命令保留 | 真实组件组合在旧版产生两个订阅；迁移后 129 项定向检查通过，含同总量不同文件、操作完成后迟到读、隐藏后重开 |
| 已提交 | 八个快捷键预设由 Settings 的共享 JSON 提供，首次启动仍由 Rust 区分发行渠道，设置恢复与引导提示复用预设 | 热键恢复、提示和录制测试；设置子页直接引用录制器的类型，去掉经页面壳转发的类型依赖 |
| 集成验证中 | 模型用量在每次协议请求边界记录，保留 Anthropic 续步的单独计费与流首 token 时间 | 四个适配器的生成、流式和异常路径；本地 HTTP 端点及磁盘账本 |
| 验证中 | 原子写入实际被多个平级领域调用，调查收回 Chat 对通用存储的所有权 | 保留扩展 SDK 契约、失败注入与 Windows 重试；工作区文件编辑、Bot 受管文件需单独核对权限 |
| 验证中 | 资源复制和清理的配置不一致，插件退役文件能残留 | 旧构建的插件残留、增删文件触发 Cargo 重建、混合映射保留非应用资产 |
| 待确认 | 自动化在开始后部分历史落盘错误未反馈到执行事件。标记运行失败还是保留可继续执行需要确定产品策略 | `automation/runner.rs` 的节点与终态写入；不把 I/O 整理扩展为运行语义变更 |
| 待分批 | 检查开发探针的独占发布、关闭和并行执行约定 | 同一待处理文件有多个生产者，检查后 rename、超时清理和结果 ID 复用须一起核对 |
