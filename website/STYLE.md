# Kivio 官网视觉设计系统（v4.0 Flagship Design System）

> 适用范围：Kivio 官方网站（`website/index.html`、`website/styles.css`、`website/app.js`）及官方在线文档（`website/docs/index.html`）。
> 说明：旧版 v1 像素抖动模板（Silkscreen + Bayer dithering）已彻底退役，新页面与迭代统一遵循本 v4.0 规范。

---

## 1. 设计北极星

**安静而精密的工程工作台（Tactile Precision Workbench）。**

官网与 Kivio Desktop 客户端「安静的工作台」（见根目录 `DESIGN.md`）一脉相承，面向多代理工程编排与桌面知识工作：

- **双主题等价**：暖纸白浅色模式（Warm Paper Light）与深黑曜暗色模式（Deep Obsidian Dark），首帧内联脚本读取 `localStorage('kivio-theme')` 与系统 `prefers-color-scheme`，零闪烁切换并跨首页与文档页共享状态。
- **双语等价**：完整 `简体中文` / `English` 实时切换，首帧读取 `localStorage('kivio-lang')` 与浏览器语言。
- **零外部字体阻塞**：严禁加载跨境外部网页字体 CDN，全部采用原生系统无衬线、中日韩回退与等宽数字字体栈，确保中国大陆与全球网络零阻塞首屏渲染。
- **真实产品证据**：所有窗口舞台、CLI 图标与性能基准均来自仓库真实截图、真实 SVG 资产与 Apple M4 实测数据。

---

## 2. 语义色板

### 2.1 Light Mode（`[data-theme="light"]`）

| Token | 值 | 用途 |
| --- | --- | --- |
| `--bg` | `#fbfaf8` | 页面暖纸白主背景 |
| `--bg-elevated` | `#ffffff` | 抬升卡片、macOS 窗口主体、控件底色 |
| `--bg-subtle` | `#f4f3ef` | 次级面板、代码底、分段轨道 |
| `--ink` | `#141416` | 主标题与核心正文 |
| `--ink-secondary` | `#4f5159` | 说明段落与导航次级文字 |
| `--ink-tertiary` | `#828590` | 元信息、快捷键标注、辅助说明 |
| `--border` / `--border-strong` | `rgba(20,20,22,0.09)` / `0.16` | 1px 建筑感细边框与卡片描边 |
| `--accent` | `#2f6ff0` | 钴蓝主强调色（主按钮、激活 Tab、架构标识） |
| `--emerald` | `#0e9463` | 实测领先倍率、在线连接状态点与成功校验标记 |

### 2.2 Dark Mode（`[data-theme="dark"]`）

| Token | 值 | 用途 |
| --- | --- | --- |
| `--bg` | `#0a0b0e` | 黑曜石深色主画布 |
| `--bg-elevated` | `#12141a` | 抬升卡片与窗口容器 |
| `--bg-subtle` | `#161922` | 次级面板与代码块表面 |
| `--ink` | `#f2f3f7` | 主标题与核心正文 |
| `--ink-secondary` | `#a1a6b5` | 次级说明文字 |
| `--ink-tertiary` | `#6c7182` | 弱化元信息 |
| `--border` / `--border-strong` | `rgba(255,255,255,0.085)` / `0.16` | 暗色 1px 细描边 |
| `--accent` | `#5c8df7` | 暗色高可读钴蓝强调色 |
| `--emerald` | `#34d399` | 暗色在线状态与基准领先徽章 |

单色深色图标（`logo-mark.png`、`opencode.svg`、`grok.svg`、`hermes.svg`）通过 `.icon-invert` 在暗色模式下自动反色，保留多色品牌图标原色。

---

## 3. 字体与数字排版

```css
--font-sans: -apple-system, BlinkMacSystemFont, "SF Pro Display", "SF Pro Text", "Inter", "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif;
--font-mono: "SF Mono", "JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, Consolas, "Cascadia Mono", monospace;
```

- 所有基准数值、版本号、延迟/内存指标与编号统一开启 `font-variant-numeric: tabular-nums`。
- 英文大标题紧字距（`-0.035em`），中文大标题适度收紧（`-0.02em`）并放宽行高至 `1.18`。

---

## 4. 文件组织与核心交互模块

- `website/index.html`：语义化页面骨架、零闪烁主题/语言引导脚本、SEO/OG 元信息。
- `website/styles.css`：双主题 Token、64px 建筑网格背景、macOS 窗口框架、响应式断点（`1080px` / `720px`）与 `prefers-reduced-motion` 无障碍降级。
- `website/app.js`：中英双语字典、访客操作系统自动识别下载按钮、5-Tab 产品实机舞台、11-Agent CLI 探测与 `Kivio-server` 跨代理委派模拟器、`kivio-agent-sdk` 四维实测基准切换器、Bot 家目录检视器、Kivio Link 三态零信任拓扑切换器、一键复制命令胶囊与 QQ 群二维码弹窗。
- `website/docs/index.html`：共享同一套双主题 Token 与顶部导航规范，插件相关章节由 `node scripts/sync-plugin-docs.mjs` 从 `docs/agents/*.md` 自动同步。
