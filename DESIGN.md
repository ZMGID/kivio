---
name: Kivio Desktop
description: "安静的工作台：克制、清晰、紧凑的桌面 AI 客户端"
colors:
  surface: "#fdfcfa"
  surface-soft: "#f9f8f6"
  surface-muted: "#f4f3f1"
  surface-hover: "#eeedeb"
  surface-active: "#e7e6e4"
  surface-titlebar: "#eae9e7"
  border: "#e2e1df"
  border-strong: "#d2d1cf"
  text: "#1d1d1f"
  text-muted: "#737373"
  text-faint: "#9c9ca3"
  accent: "#2f6ff0"
  accent-hover: "#2960d8"
  accent-soft: "#e6efff"
  on-accent: "#ffffff"
  danger: "#c4341c"
  danger-soft: "#fdecea"
  dark-surface: "#212121"
  dark-surface-soft: "#262629"
  dark-surface-muted: "#2a2a2d"
  dark-surface-hover: "#2c2c30"
  dark-surface-active: "#36363c"
  dark-surface-titlebar: "#313136"
  dark-border: "#3a3a40"
  dark-border-strong: "#4e4e56"
  dark-text: "#f0f0f3"
  dark-text-muted: "#a1a1aa"
  dark-text-faint: "#6e6e76"
  dark-accent: "#5c8df7"
  dark-accent-hover: "#6f9bf8"
  dark-accent-soft: "#2a3243"
  dark-on-accent: "#ffffff"
  dark-danger: "#ef6a5a"
  dark-danger-soft: "#3e2b29"
typography:
  headline:
    fontFamily: "system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", \"PingFang SC\", \"Microsoft YaHei\", \"Hiragino Sans GB\", sans-serif"
    fontSize: "1.375rem"
    fontWeight: 500
    lineHeight: 1.2
    letterSpacing: "-0.02em"
  title:
    fontFamily: "system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", \"PingFang SC\", \"Microsoft YaHei\", \"Hiragino Sans GB\", sans-serif"
    fontSize: "20px"
    fontWeight: 600
    letterSpacing: "-0.02em"
  body:
    fontFamily: "system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", \"PingFang SC\", \"Microsoft YaHei\", \"Hiragino Sans GB\", sans-serif"
    fontSize: "13px"
    lineHeight: 1.4
  label:
    fontFamily: "system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", \"PingFang SC\", \"Microsoft YaHei\", \"Hiragino Sans GB\", sans-serif"
    fontSize: "12px"
    fontWeight: 500
    lineHeight: 1.4
  mono:
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, \"Cascadia Mono\", \"PingFang SC\", \"Microsoft YaHei\", \"Hiragino Sans GB\", monospace"
rounded:
  nav-standalone: "5px"
  control: "6px"
  icon-md: "7px"
  nav: "8px"
  menu: "10px"
  card: "12px"
  shell: "14px"
  frosted: "18px"
  pill: "999px"
spacing:
  gap-tight: "4px"
  gap-control: "5px"
  gap-small: "8px"
  inset-small: "12px"
  inset-card: "16px"
  gutter-standalone: "20px"
  gutter-embedded: "28px"
components:
  button-default:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
    typography: "{typography.label}"
    rounded: "{rounded.control}"
    padding: "4px 11px"
  button-primary:
    backgroundColor: "{colors.accent}"
    textColor: "{colors.on-accent}"
    typography: "{typography.label}"
    rounded: "{rounded.control}"
    padding: "4px 11px"
  button-ghost:
    backgroundColor: "transparent"
    textColor: "{colors.text}"
    typography: "{typography.label}"
    rounded: "{rounded.control}"
    padding: "4px 11px"
  button-danger:
    backgroundColor: "transparent"
    textColor: "{colors.danger}"
    typography: "{typography.label}"
    rounded: "{rounded.control}"
    padding: "4px 11px"
  button-primary-hover:
    backgroundColor: "{colors.accent-hover}"
    textColor: "{colors.on-accent}"
  input:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
    rounded: "{rounded.control}"
    height: "28px"
    padding: "0 9px"
  settings-card:
    backgroundColor: "{colors.surface}"
    textColor: "{colors.text}"
    rounded: "{rounded.card}"
    padding: "4px 16px 8px"
---

# Design System: Kivio Desktop

## Overview

**Creative North Star: "安静的工作台"**

Kivio 桌面客户端以克制、清晰、紧凑为共同气质。系统字体、低饱和表面、细边框与局部交互强调让界面退后，让对话、工具和当前任务成为主角。

控件紧凑、圆润、低干扰；平面为主，浮层抬升。文档描述现有系统，不把某个页面的构图推广为全局规则，也不将默认蓝色固定为所有主题的品牌色。

范围：React / Tauri 桌面 WebView 客户端及其共享控件，不覆盖官网。官网保留独立的 [website/STYLE.md](website/STYLE.md)。产品事实见 [PRODUCT.md](PRODUCT.md)，工程复用要求以 [统一工程规范](docs/engineering-standards.md) 为准。

**Key Characteristics:**
- 系统字体与 CJK 回退；代码使用等宽字体。
- 语义主题色支持明暗与自定义色板。
- 紧凑控件与桌面容器响应式布局。
- 色阶与细边框分区，菜单和弹窗用阴影表达浮层。

## Colors

默认 Neutral 主题用纸白、墨灰、清晰蓝描述；frontmatter 是该主题完整的明暗基准，带 dark- 前缀的条目是深色值。它不替代运行时主题选择。

### Primary

- **清晰蓝（accent / accent-hover / accent-soft）**：主动作、选中标记与聚焦反馈；文字使用 on-accent。其他主题可以改变该角色的色相。
- **高对比主色（text / surface）**：Streamdown 的 --color-primary 映射主要文字，不是交互强调色。

### Neutral

- **纸白与分层表面**：surface 为主内容，surface-soft / surface-muted 为次级区域，surface-hover / surface-active 为交互状态，surface-titlebar 为标题栏与部分分隔角色。
- **墨灰文字**：text / text-muted / text-faint 区分主要、次要与更弱的信息；border / border-strong 区分表面边界与控件边界。
- **危险状态**：danger / danger-soft 用于危险操作与反馈，不作为第二品牌强调色。设置内成功和警告有独立的局部语义变量，未纳入 17 字段主题契约。

**The Theme Roles Rule.** 默认色板是基准样本；界面实现必须引用现有语义变量，随用户主题切换。

来源：[theme.ts](src/theme/theme.ts)、[types.ts](src/theme/types.ts)、[index.css](src/index.css)。运行时 Neutral 的 text-muted 与启动兜底不同；本档采用运行时定义。共有十二套内置主题：neutral、warm、cool、graphite、blossom、grove、ocean、ember、iris、white、nord、solarized；其他色板继续由 theme.ts 维护，不在此复制。

配套 [.impeccable/design.json](.impeccable/design.json) 保存阴影、动效、断点、组件预览与叙述扩展。其八阶 OKLCH 色带是为面板合成的展示辅助，不是从代码提取的主题色阶，不得用作新增界面的规范色板。预览是无框架的外观片段，不实现设置写入或业务行为；按钮聚焦采用聊天宿主示例，不代表独立设置宿主。

## Typography

系统无衬线是界面字体；--font-serif 也映射同一系统栈，不代表另有展示衬线。全局等宽栈保留 CJK 无衬线回退。不另设品牌展示字体，也不存在单一数学比例的字号系统。

- **Headline**：聊天空态标题，使用 frontmatter 的 headline；低高度容器会缩小。
- **Title**：嵌入式设置页标题使用 title；独立设置标题保留较小规格（16px / 600），不是另一套品牌字体。
- **Body / Label**：设置正文与控件标签使用对应角色；聊天导航常用正文级字号，编辑输入另用（15px / 1.75）。辅助说明存在（11.5px）与元信息（11px）等局部规格，不强行统一。
- **Mono**：代码及技术内容使用等宽字体；部分已有输入框与芯片有更短的局部等宽栈，应按现有组件使用。

macOS 使用灰度抗锯齿；Windows 保持默认渲染，避免关闭 ClearType。来源：index.css、settings-01-embedded.css、settings-02-pages.css、chat-01-main.css。

## Layout

桌面外壳为侧栏、主区与可选右侧 Dock；主阅读列上限（53rem）。侧栏默认（240px），可调整（200–400px）；Dock 默认（360px），可调整（320–560px）。本档 spacing 是重复出现的提取值，不意味着代码已有全局间距 token。

Dock 启动页采用居中偏上的紧凑入口组，内容宽度上限 280px；文件、Git、PR、终端、任务各有入口和单键快捷键（F / G / P / T / K）。入口按 16px 图标、文字、20px 快捷键三列对齐，最小行高 34px；标题与列表间距 16px。短窗口在启动页内滚动，表面、正文和快捷键颜色跟随现有主题，不硬编码参考图配色。
Windows / Linux 的 Dock 工具栏并入窗口顶栏右段，与面板同宽同底色，左侧分隔线贯通到窗口顶部；拖拽调宽同步两段宽度。面板标签在空间不足时横向滚动，不挤占窗口三键。macOS 保留原生标题栏与面板内工具栏。
消息工具卡、Git 和任务入口的显式打开请求会退出 Dock 启动页，即使请求的标签与已记住的标签相同；普通开合保留启动页状态，已挂载终端不因切换面板而重建。
Dock 的 PR 面板通过 GitHub CLI 读取当前仓库的拉取请求：顶部是仓库名、搜索框（支持 `label:` `author:` `head:` `base:` `is:draft` 等限定词与 `#编号`）、状态分段（开放 / 已合并 / 已关闭 / 全部，选中片段滑动）、排序与筛选菜单；列表按「待我审查 / 我创建的 / 其他」分组。行内为状态图标（冲突时叠加警示角标）、标题与 CI 状态、作者和分支、增删行数与五格色块、更新时间；点击就地展开详情（打开、检出、复制链接，检查比例条与明细、审查、描述、文件）。当前分支卡片置顶：已有 PR 时显示该 PR，检查进行中卡片顶缘有流动细线；没有 PR 且不在默认分支时可就地创建（先推送未推送的提交）。未安装或未登录 gh、没有 GitHub 远程时显示引导空态。列表按工作目录与状态缓存，只在面板可见且缓存超过一分钟时后台刷新；动效只用 `--kv-dur-*` / `--kv-ease-*`，减少动态效果时停在静止态。

聊天过程将连续思考与普通工具调用合并为紧凑活动行：运行时优先显示仍在执行的工具及目标，结束后按读取、编辑、命令等类别汇总，文件路径去重。正文、交付、审批、提问与子代理专用卡片不混入普通工具簇。过程分页前确定分组边界，展开内容限高滚动；后续活动不重建已展开的簇，保留阅读位置。失败和停止数量在折叠状态仍可见，手动展开的过程不会在完成时自动收起。
活动汇总复用时间线已有的工具 ID 索引；折叠和分页不重新逐项扫描完整工具数组。

输入框上方采用无整行底色的环境行，项目与 Git 分支相邻且保持独立操作，长项目名让出分支空间；Goal、Todo、差异和子代理按需展示。费用、缓存命中率及输入／输出 token 常驻输入框底部功能栏、位于模式按钮左侧，直接显示而不需要点击展开，窄窗允许换行但不隐藏。未知显示破折号、部分费用带星号，统计口径通过悬浮提示说明。主窗口、独立窗与阅读器复用同一用量组件，不重复请求。上下文圆环继续负责容量与压缩等操作，详情可滚动、底部动作固定。
常驻用量仅显示费用数值、缓存百分比和 ↑输入／↓输出 token，不重复写“缓存”等标签；含义保留在悬浮提示和无障碍名称中。
上下文容量在首次发送前即可显示所选模型的分母，优先采用供应商的模型覆盖配置，再使用模型库；尚无实测用量时显示 `—/容量`，不把未知用量写成 0。主窗口与独立窗随模型、供应商及模型库更新；运行时回报的有效容量优先，外部 CLI 不套用 Kivio 供应商的覆盖值，无法识别的容量仍显示破折号。
阅读器只有在关联对话加载成功且身份匹配时显示上下文操作；加载中或读取失败时，不暴露上一条对话的压缩／清空入口。

设置的嵌入式导航（200px）与独立导航（172px）是现有宿主差异。导航按「通用 / 模型 / Agent / 屏幕工具 / 数据」分组，组名为 11px 弱化小标题，「关于」单独置底；收成图标栏时组名退化为一条分隔线。供应商页分两级：列表级是搜索与「添加供应商」工具栏、「已添加」卡片（图标、名称、地址、模型数、启用开关、编辑、删除，悬停出现拖拽手柄）；预设服务商不铺在列表页，只在「添加供应商」弹窗里与「自定义配置」一起选择；点开卡片进入详情级，顶栏放身份、状态与启用开关，正文按连接、模型、高级分区。本地 CLI 页是「左列表 + 右详情」：右侧顶栏放身份、版本状态与启用开关，正文按供应商、模型、扩展、高级分区，未安装的 CLI 只显示安装动作和路径。首次引导铺满整个窗口（Windows / Linux 不渲染聊天标题栏带，窗口三键并入引导顶栏；macOS 为红绿灯留出左侧位置），顶栏中部为步骤进度，主体为「左叙事吸顶 + 右配置」两栏，860px 容器宽度以下改为单栏；背景墨晕、插画与入场动效只用主题语义色，减少动态效果时停在静止结果态。普通设置内容上限（820px），会话设置允许（1200px）；嵌入式内容边距使用 gutter-embedded，独立宿主使用 gutter-standalone。

响应主要取决于容器，而非移动端产品假设：settings-shell 在（820px）以内将嵌入导航改为（52px）图标栏，在（720px）以内堆叠供应商区域，在（560px）以内收窄边距；独立导航在（480px）以内缩为图标栏。chat-main 在（560px）以内收窄输入和消息边距，在（520px / 480px）以内逐级隐藏非关键标签；消息与标题导航各有（719px / 959px）阈值。详细断点见 sidecar；已有部分设置页使用视口媒体查询，不将其描述为全仓统一规则。

滚动发生于内容容器；custom-scrollbar 使用细胶囊式滚动条（8px 槽，3px 透明边），不把滚动转移到整个文档。

## Elevation & Depth

平面为主，浮层抬升。区域主要通过表面色阶和细边框区分；菜单、选择列表、弹窗与输入区域使用轻阴影表达可操作性或覆盖关系。并非所有表面都使用毛玻璃。

阴影保留现有作用域差异：root 的 shadow-sm 是主题文字混色，设置 .kv 的 shadow-sm / shadow-md 使用自身明暗值；深色嵌入设置卡片取消阴影。菜单采用多层柔和投影，window-frosted 使用饱和度与模糊（160% / 28px）。准确值在 sidecar 的 extensions.shadows 中，不复制为新的 CSS 来源。

动效统一引用 index.css 中的 --kv-ease-*（standard 入场展开、firm 拖拽重排、spring 弹性反馈、out 颜色透明度、in 退场、inout 循环往复）与 --kv-dur-*（instant 90 / fast 150 / normal 220 / slow 320ms）；Tailwind 侧使用 ease-kv-* 工具类，未指定时长与曲线的 transition-* 默认 fast + kv-ease-out，组件内不再写 duration-150 之类的固定数值，也不用 transition-all。hover 颜色、箭头旋转、菜单项与小弹出用 fast；展开、Tab 切换与区块标题入场用 normal；整页、中心页与设置区块入场用 slow。退场使用 kv-ease-in，模态面板与遮罩同为 fast，同时收尾。循环加载动画、进度数值填充、压缩分隔线等仪式性动画按各自节奏；Lens 浮层的位置与尺寸动画与原生窗口动画同步，沿用 TRANSITION_MS。减少动态效果规则位于 chat-01-main.css，将时长压至（0.01ms），保留结束事件，取消按钮按压缩放。侧栏布局瞬时切换，仅透明度淡出，不动画 margin-left。

html、body 和 root 保持透明，让原生材质与截图浮窗继续工作。浏览器预览不能证明原生材质效果。

## Shapes

控件与区域使用分层圆角，不是一刀切：control 用于按钮、输入与选择器；nav 用于嵌入导航；menu 用于浮层；card 用于嵌入设置分组；shell 用于聊天外壳；frosted 用于独立轻量窗口；pill 用于芯片与状态标签。最大化及平台标题栏模式可将外壳圆角归零，保留已有平台分支。

## Components

**The Shared Owner Rule.** 共享控件的视觉规则由现有组件与全局样式维护，页面只负责内容与布局。

### Control Scale

基础控件共用 index.css 的 --kv-control-h（28px）、--kv-control-h-sm（24px）、--kv-control-radius（6px）与 --kv-control-font（12px）。同一行的 Button、IconButton sm、Input、SearchInput、Select、分段控件与快捷键框等高（28px），小号按钮为 24px；调整密度只改这组变量。样式集中在 settings-02-pages.css 的「共享基础控件」区块。

状态约定对所有基础控件一致：悬停加深边框或底色；按下使用 active 表面；禁用降低不透明度并显示禁止光标；光标统一为 default（桌面应用习惯），不用 pointer。字段校验失败由调用方设置 aria-invalid，红色边框与光环由共享样式给出。宽度属于页面布局：Input / TextArea 默认撑满容器，调用方可用 w-* 工具类指定；高度、圆角、颜色与状态不在页面覆盖。

### Buttons

紧凑、圆润、低干扰。[Button / IconButton](src/components/Button.tsx) 是动作按钮入口。Button 提供 default、primary、ghost、danger，以及 md（28px）/ sm（24px，2px 8px），字号均为 12px；fullWidth 用于面板底部占满整行的主动作。悬停加深底色与边框，普通按压缩放（0.97），禁用透明度（0.5）。danger 是透明底的危险文字按钮，删除确认也用它，不另写实心红色按钮。

IconButton 默认 sm（28px），另有 xs / md / lg（22px / 32px / 36px）与 circle；图标带 aria-label 和 title。静止图标使用 text-muted，悬停沿用既有 hover 表面与 text 主文字色；其尺寸、聚焦和禁用行为由同一共享控件维护。

会话顶栏（主窗口与独立窗）用一个合一选择器承载「代理 · 模型 · 思考强度」：胶囊像面包屑：代理图标（Kivio Agent / Chat 标志，外部 CLI 为 CLI 图标）、细淡的「/」、模型品牌图标与模型名（CLI 未定具体模型时只留代理图标），其后留白接更淡的强度文字、不加分隔符（快速模式亮闪电），不带展开箭头；静止时透明融入标题栏，悬停浮出带细边的浅底，展开时抬升为与弹层同材质的小卡片，按下只加深底色、不缩放内容；窄窗依次收起强度与模型名。弹层 420px、定高（按窗口可用空间封顶 460px，换代理时不伸缩；外部 CLI 首次探测时底栏先以空凹槽占位，「正在探测模型」超过 300ms 才出现）：左侧 52px 图标列选代理（Kivio Agent、Kivio Chat，分隔线后为本机 CLI，CLI 自动检测、不放手动刷新；名字在悬停提示里），代理图标始终原色显示（Kivio 标志按留白放大到与其他图标同等视觉宽度），当前代理抬升为一枚小卡片，已绑定会话的其余代理置灰；右侧顶部搜索框兼作标题（「搜索 {代理} 的模型」，已绑定时右侧带锁形「已绑定」标记），打开即聚焦，有字时 Esc 先清空、回车选中预先高亮的首个结果，打开时当前模型滚入视野，方向键逐行移动、不停在收藏星标上；收藏组里星标只在悬停时出现；CLI 模型行同样带图标（Auto 用 CLI 图标），CLI 档位名按内置写法统一大小写，模型列表用宽松行（kv-menu-row--lg，32px / 13px），选中只用字重与强调色对勾、不铺底色，悬停才有洗色，服务商之间只用留白分组、组名吸顶；底栏是一行思考强度滑杆：左侧定宽档位名，用与填充同组的强调色渐变文字；中间胶囊轨道是带细边与内阴影的凹槽，按档位等距落点，填充是铺满整条轨道的强调色渐变（左浅右深、顶部玻璃高光、深色主题起点压暗不掺白），按档位用裁切露出，档位越高露出越深、底部光晕越亮；打开面板和每次换档扫过一道高光，换档以轻弹曲线吸附，档位名重新淡入；纯白旋钮带顶光与层叠阴影、中心一粒强调色小核，在悬停、拖动或键盘聚焦时浮出强调色光环，拖动时略放大；减少动态效果时关闭扫光、淡入与过渡，右侧只有快速模式闪电（有快速档时）；拖动或点击吸附到最近可用档、松手才提交，方向键逐档移动；档位只来自模型库（服务商覆盖优先），CLI 的「默认」不占落点，未显式选择时显示 CLI 实际在用的档，模型能力说明只挂在对应档位的悬停提示上。选模型后关闭；换代理、调强度保持打开。权限与 CLI 账号仍是独立控件。

聊天标题栏的侧栏、新建与弹出窗口动作统一使用 28px 的共享 ghost IconButton。新建用加号；左右侧栏复用镜像分栏轮廓，内部隔线随开合状态变化，悬停和键盘聚焦预示操作方向，不再旋转或放大图标；减少动态效果时关闭隔线过渡。Dock 展开后的关闭按钮沿用同一图标，开合状态通过 aria-pressed 暴露，弹出窗口保留向右上方的外开箭头。

### Inputs / Fields

通过 [settings/public/controls.ts](src/settings/public/controls.ts) 使用 Input、SearchInput、TextArea、Select、Checkbox、Toggle 等既有控件。输入聚焦以加深中性边框（`--kv-focus-border`）与柔和光晕（3px、`--kv-focus-halo`：浅色 10% / 深色 14% 前景混色）反馈，悬停加深边框，禁用换成 muted 底色。

Select 是按钮加门户菜单，不是原生 select，选项默认高度（28px），菜单圆角使用 menu；展开时触发器保持聚焦边框、箭头翻转。打开后焦点落在当前项，方向键、Home / End 与首字母移动，Enter 选择，Esc 或 Tab 关闭并把焦点还给触发器。

SearchInput 是列表过滤与目录搜索的统一入口：左侧放大镜，有内容时右侧出现清除按钮，清除后焦点回到输入框；页面不再自行摆放图标和内边距。

Checkbox 用于多选列表、批量选择与附加选项（15px 方框，选中为强调色底，勾跟随 on-accent，全选框支持半选）；即时生效的设置用 Toggle。样式直接绘制在原生 input 上，行内已有 label 的列表给 input 加 kv-checkbox 类，不使用浏览器默认复选框。

Input、TextArea（含 plain）与聊天 composer 的占位提示使用 text-faint；Input / TextArea 显式保持完整占位不透明度（1）。这项角色由共享输入样式与 composer 的既有样式负责人实现，不在局部页面重写。

Toggle 是紧凑胶囊开关（30×18px），滑块（14px）固定为浅色，深色主题下也不跟随表面色；开关状态使用交互强调色，按下时滑块略微拉长。不要替换为另一套局部基础控件。

### Chips / Tabs

可移除技术芯片使用等宽字体、胶囊轮廓与小型删除按钮；状态标签使用较小标签字与语义状态颜色，两者不是同一组件。分段切换（kv-seg）在浅色轨道上抬升选中片段，整体与其他控件等高（28px），未选中片段悬停时加深文字并浮出薄底；深色状态使用 active 表面，在设置域内外表现一致。

### Cards / Containers

活跃的嵌入设置分组使用 settings-card 条目的提取规格、细边框与轻阴影；独立设置分组主要用分隔线，不套同样卡片。内嵌信息面板使用 muted 或 accent-soft 表面，现有圆角（7px，嵌入时 10px）。settings-controls.css 的同名基础样式目前无 TSX 使用，不作为已使用组件的证据。

### Navigation

聊天导航默认透明，悬停与选中使用文字色的薄洗色（4% / 6%）；对话行悬停洗色（4%），选中洗色（8%）并把标题提为主文字色与 500 字重，与悬停区分；行内不显示时间；行首是运行标记：空闲为一枚弱化小点，生成中绽开为 3×3 点阵，强调色光点沿外圈流转、中心点呼吸，结束时落回小点，减少动态效果时点阵静止；行尾只放状态（定时、所属集/项目图标），时间与归属名称放在标题悬停提示里；「最近」中置顶对话归入「置顶」小标题，与其余对话以分隔线隔开。嵌入设置导航沿用洗色，独立设置导航使用 hover / active 表面与强调图标。这是现状差异，不把其中一种追认为全仓规则。分组的手动顺序与对话钉住语义继续遵循既有领域规则。

### Dialogs / Focus

弹窗复用 kv-modal；基础圆角使用 menu、内边距使用 inset-card、宽度上限（340px），应用确认对话可为（360px）。保留 backdrop、焦点与 Escape 行为，不为单页重造弹窗。

新建项目是 kv-modal 上的两步面板（520px）：第一步顶部是无框搜索，下列「打开本地文件夹 / 新建空白文件夹 / 克隆 Git 仓库 / 仅整理对话」，行首 32px 描边图标块、选中行用 hover 表面并把图标提为强调色；粘贴 Git 地址、GitHub owner/repo 或绝对路径时，「快速操作」组置顶。方向键移动、Enter 选择、Esc 关闭；第二步顶栏换成返回箭头与来源标题，正文用共享字段，底栏左侧是 KeyBadge 键位提示、右侧主按钮，Esc 返回上一步。空白文件夹与克隆预填上次的存放位置，并以等宽字预览最终路径。编辑项目仍用单步表单。工具提示主要依赖原生 title；没有可提取的自定义 tooltip 皮肤。

所有宿主的键盘聚焦统一使用 [index.css](src/index.css) 定义的中性柔环令牌 `--kv-focus-ring`（2px 轮廓：浅色 46% / 深色 42% 前景混色，Tailwind `--color-ring` 同源映射）。共享基础控件（Button、IconButton、Toggle、分段片段、Checkbox 等）外偏 1px（主按钮 2px），聊天外壳与原生 dialog 内的其他按钮以零特异性 `:where` 兜底内偏 2px，不叠加双环。`public/input-bootstrap.js` 仅在键盘焦点导航键（Tab 与非文本编辑态的方向/Home/End/PageUp/PageDown）时进入 `data-focus-source="keyboard"`，打字、回车与 Esc 不误触焦点环；鼠标操作期间由 `data-focus-source="pointer"` 隐藏所有非文本输入控件的焦点环，文本输入框聚焦反馈不受影响。

## Do's and Don'ts

### Do:
- Do 复用 Button / IconButton、settings/public/controls、kv-modal 与 custom-scrollbar；共享能力缺口在原负责人中补齐。
- Do 使用语义主题变量，并区分默认中性色板、启动兜底与当前用户主题。
- Do 按宿主容器处理空间变化，保留键盘焦点、菜单焦点恢复与减少动态效果行为。
- Do 保留平台差异：透明画布、原生材质、标题栏和字体渲染由已有实现负责。

### Don't:
- Don’t 用页面 CSS 覆盖共享控件的尺寸、颜色、边框、圆角和交互状态。
- Don’t 将官网的 Geist / Silkscreen 字体与营销视觉规则搬进桌面客户端。
- Don’t 固定白底蓝色、全局替换图片或品牌图标颜色，或把 --color-primary 当作 --accent。
- Don’t 在局部滚动区域添加 scrollbar-width / scrollbar-color，覆盖全局胶囊滚动条。
- Don’t 将未使用的 settings-card 样式或不存在的自定义 tooltip 当成已经交付的标准组件。

提取证据：src/index.css、src/theme/theme.ts、src/styles/shared-surfaces.css、src/styles/settings-01-embedded.css、src/styles/settings-02-pages.css、src/styles/chat-01-main.css、src/chat/persistence.ts。浏览器聊天首屏确认了系统字体、默认表面、侧栏宽度与空态标题；未验证 Tauri 原生行为或全功能界面。

## Study 首次配置

沿用客户端主题与密度：主内容区居中呈现既有墨墨（`KivioBlob`）和 Kivio Study，下面依次为简短说明、真实进度、配置选项与主要动作。安装阶段不可确定总量时使用不定进度条并显示当前步骤，不模拟整体百分比。配置选项复用 `kv-modal`、`Toggle` 和共享按钮，PDF2zh 与 Pandoc 独立选择并显示各自就绪状态，Pandoc 展示对应平台的官方包下载大小；组件依赖以从属列表说明；取消组件不影响基础阅读，文献库保留再次配置入口。不新增栅格素材。

## Study 阅读工具

阅读器顶部按导航、页码和缩放分组，直接跳页使用共享输入框，缩放使用共享 Select，窄阅读区允许工具组换行。右侧 48px 工具栏与滚动条分开，翻译、图片提问、笔记、历史、导出使用统一线性图标与可访问名称，组件配置置底。翻译和导出在靠近触发位置的可关闭浮层展开，不常驻第四栏；语言、范围、模型、真实进度与输出各有清晰归属。所有控件沿用共享 Button、IconButton 和语义主题，不新增图片素材。

Study 翻译融入阅读流程：默认翻译全文，完成后自动收起配置并显示译文。顶部「阅读版本」提供原文、译文、双语对照；切换保留页码，长宽比按实际 PDF 设置，原文标注和译文标注分别显示。翻译面板优先展示「原文 / 译文 / 双语对照」与当前版本，翻译模型常显；已有译文时，语言与范围收进「重新翻译…」展开区域，文件保存只在导出面板中提供。

Study 文献列表使用可收起的父子行：论文保留标题、作者与年份，附件和笔记以紧凑缩进、线性图标和简短版本说明显示；标注再缩进一级，挂在确切的 PDF 版本下。默认收起，展开时加载历史译文；不为每个子项增加卡片或常驻复选框。单击在既有资料栏查看或编辑，双击进入阅读器，保留现有响应式资料栏。
