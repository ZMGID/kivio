# Kivio 官网设计规范（Architectural Paper & Warm Ink）

本目录（`website/`）承载 Kivio 官网（`https://kivio-desktop.xyz`）与官方文档站（`https://kivio-desktop.xyz/docs/index.html`）。整站采用为 Kivio 独立原创设计的**纸本建筑风（Architectural Paper & Warm Ink）**视觉语言——以开发者的真实目标流为主线，不堆砌功能清单、不使用产品界面截图、不使用廉价彩虹渐变字。

## 1. 叙事结构：按目标展开，而非功能罗列

官网围绕开发者从坐到电脑前、离开工位到切换设备的完整闭环组织为五幕：

1. **首屏 · 回到同一张安静的桌面（Hero & Live Desk）**：左侧阐明核心主张与一键下载 / `kivio up` 启动命令；右侧以纯 HTML/CSS 构建三幕可交互「实时工作台沙盘」（Ⅰ 协同改码 / Ⅱ 离座值守 / Ⅲ 跨机接力）。
2. **01 / ORCHESTRATION · 分工与制衡**：回答「我已经有顺手的 CLI，为什么还需要 Kivio？」——自带订阅零环境污染、跨代理只读复核、独立 Git Worktree 就地审阅。
3. **02 / RESIDENT BOTS · 常驻数字员工**：回答「关掉聊天窗口后，长期任务谁来盯？」——独立家目录（`SOUL.md` / `MEMORY.md` / `ITEMS` / `skills`）与 13 大免公网 IP 纯出站消息渠道。
4. **03 / KIVIO LINK & CONTINUITY · 零信任跨机续接**：回答「出门在外或换台电脑怎么无缝接着干？」——可切换查看 `Kivio Link` 零信任 DPoP 隧道、`~2 ms` 局域网无感热切与 `HandoffGit` 带脏代码跨机迁移拓扑。
5. **04 / NATIVE CRAFT & 05 / GET STARTED · 原生底色与落座下载**：收敛至纯 Rust 内核实测指标（`~33 MB` 包体、`8.8 MiB` 16 路并发内存、`0600` 本机私有金库零钥匙串弹窗）与分平台下载台账。

## 2. 色彩与纸墨体系（双主题）

默认呈现温润护眼的**纸白（Paper Light）**主题，同时内置一键切换的**夜读（Warm Graphite Dark）**主题（通过 `localStorage['kivio-site-theme']` 在首页与文档站之间共享）：

| 语义 Token | 纸白（Light） | 夜读（Dark） | 用途 |
| --- | --- | --- | --- |
| `--paper` | `#f4f1ea` | `#131311` | 页面底纸 |
| `--sheet` / `--sheet-elev` | `#faf8f4` / `#ffffff` | `#1a1917` / `#21201d` | 建筑画幅、交互沙盘台面 |
| `--well` | `#eae5db` | `#252420` | 代码槽、命令条与内嵌标签底色 |
| `--ink` / `--ink-2` / `--ink-3` | `#171614` / `#4e4b45` / `#807c73` | `#ece9e1` / `#aba69c` / `#78746b` | 主墨、正文与辅助刻度 |
| `--rule` / `--rule-strong` | `rgba(23,22,20,0.11/0.22)` | `rgba(236,233,225,0.09/0.20)` | `1px` 建筑网线与十字准星交点 |
| `--vermilion` | `#c84628` | `#e05d3d` | 朱砂信号色（章节编号、焦点框、删除 Diff） |
| `--moss` | `#1f6e4a` | `#3ca675` | 苔绿状态色（在线指示灯、验证通过、新增 Diff） |

## 3. 版式与工程约束

- **零产品截图**：所有工作流演示均采用高精度排版的原生 DOM 交互示意图与架构拓扑，缩放至任意 DPI 均保持锐利，且中英双语（`localStorage['kivio-lang']`）实时联动。
- **零外部字体与零构建运行时依赖**：纯系统原生无衬线 + 等宽字体栈，首屏零第三方请求阻塞。
- **生成文档同步契约**：修改插件或工作流 Hook 规范后，运行 `node scripts/sync-plugin-docs.mjs` 同步更新 `website/docs/index.html` 中的对应 `<article data-page="...">` 节点与 `schemas/kivio-plugin.v1.schema.json`。
