/* ==========================================================================
   Kivio Desktop v4.0 — Flagship Interactive Application & Bilingual Engine
   ========================================================================== */

(function () {
  'use strict';

  const SUN_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>';
  const MOON_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>';

  /* ---------------- Static UI Translations ---------------- */
  const I18N = {
    zh: {
      'meta.title': 'Kivio Desktop — 纯 Rust 智能体内核与本地多 CLI 编排工作台',
      'common.copy': '复制',
      'common.copied': '已复制 ✓',
      'common.close': '关闭',
      'nav.pillars': '四大支柱',
      'nav.cli': '多 CLI 编排',
      'nav.rust': 'Rust 引擎基准',
      'nav.bots': 'Bot 与 IM',
      'nav.link': '多设备与 Kivio Link',
      'nav.docs': '文档',
      'nav.console': 'Kivio Link 控制台',
      'nav.download': '下载 Kivio',

      'hero.eyebrow': 'Kivio Desktop v4.0.7 · ~33 MiB 原生安装包 · GPL-3.0 开源',
      'hero.title': '纯 Rust 智能体内核与<br /><span class="accent-gradient">10+ 本地 CLI 协同</span>的统一工作台',
      'hero.subtitle': '不必替换本机已装好的 Claude Code、Codex 或 Antigravity —— Kivio 用一个约 33 MiB 的 macOS 与 Windows 原生桌面应用，统一承载进程内纯 Rust 编程代理引擎、跨 CLI 独立审查、常驻数字员工（13 大消息渠道）与 Kivio Link 零信任多设备接力。',
      'hero.dlMac': '下载 macOS 版 (Apple Silicon)',
      'hero.dlWin': '下载 Windows 版 (x64)',
      'hero.dlDefault': '下载 Kivio Desktop',
      'hero.linkCta': 'Kivio Link 控制台',
      'hero.t1': '无需注册桌面账号',
      'hero.t2': '零遥测 · 对话与索引全本地',
      'hero.t3': '零系统钥匙串弹窗（0700/0600 原子存储）',
      'hero.t4': 'macOS · Windows · Linux 无头守护',

      'p1.title': '纯 Rust 编程代理内核',
      'p1.desc': '自研 kivio-agent-sdk，进程内最高 32 路并发子代理与 3.25 ms 热态调度，桌面与无头 CLI 同源执行。',
      'p2.title': '多代理工作台与跨 CLI 审查',
      'p2.desc': '原生驱动 Claude Code、Codex、Antigravity 等 10+ 本地 CLI，隔离环境变量，支持跨代理派工与 Worktree Diff。',
      'p3.title': '常驻数字员工与 13 大渠道',
      'p3.desc': '独立家目录承载 SOUL.md、受守卫 MEMORY.md 与事项看板，免公网 IP 纯出站直连飞书、企微、微信、Slack 等。',
      'p4.title': '零信任多设备协同与接力',
      'p4.desc': '宿主独立持有任务生命周期（手机锁屏继续执行），支持 ~2 ms 局域网自动无感热切与携带脏工作区跨机接力。',

      's1.kicker': '01 · Local Multi-CLI Control Plane',
      's1.title': '10+ 本地编码 CLI 统一接入与跨代理编排',
      's1.desc': '自动探测本机已安装的编码 CLI，导入原生会话并在原工作目录无缝续聊。通过内置 Kivio-server 本机回环 MCP 总线，不同 CLI 可在同一项目或独立 Git Worktree 中互相派发实现与代码审查任务，绝不污染全局 ~/.claude 或 ~/.codex 配置。',

      's2.kicker': '02 · Pure Rust Built-In Engine',
      's2.title': '纯 Rust 内置引擎 kivio-agent-sdk 实测基准',
      's2.desc': '在 Apple M4（16 GB）同一本机回环 OpenAI SSE + 4 工具 Schema + 磁盘文件读取负载下，对比主流 TypeScript 编码代理（热态常驻 RPC/HTTP 守护与单次冷启动双场景）。完整原生桌面 GUI 安装包比纯终端单二进制更小、更快、更省内存。',
      's2.envNote': 'Apple M4 (16 GB) · vmmap -summary & /usr/bin/time -l 实测',
      's2.c1.t': '进程内异步并发子代理',
      's2.c1.p': '单原生进程内运行最高 32 路并发子代理（running / idle / parked / aborted），支持 write agent://<id> 跨代理即时唤醒与多模型并排对比。',
      's2.c2.t': '尾窗分页与 WebView 释放',
      's2.c2.p': '千步工具流会话按 60 条 / 512 KiB 尾窗虚拟化，活动 DOM 节点从 36,095 压至 456；关闭主窗口默认释放 WebView 驻留内存。',
      's2.c3.t': '独立引擎与完整 GUI 同源',
      's2.c3.p': '独立 kivio-agent-sdk 仅 12.0 MiB；含完整图形界面、Rust 核心与 OCR 的 macOS .dmg 安装包仅 32.6 MiB（解包 .app 82.0 MiB）。',

      's3.kicker': '03 · Digital Coworkers & Outbound IM Gateway',
      's3.title': '常驻数字员工（Bots）与 13 大免公网 IP 消息渠道',
      's3.desc': '每个 Bot 拥有严格隔离的家目录、灵魂契约（SOUL.md）、受守卫长期记忆（MEMORY.md）、专属技能、挂载知识库与交付事项看板。用户显式指定驱动大脑与所属宿主，一键挂载 13 大即时通讯平台。',
      's3.imKicker': '13 Zero-Public-IP Platforms',
      's3.imTitle': '纯出站长连接网关，无需公网 IP 或反向代理',
      's3.imDesc': '全部渠道由 src-tauri/src/im/ 统一托管状态灯与 6 位陌生人配对码审批；密钥独立存放在 im/credentials/*.json（0700/0600 权限）。',
      's3.chip1': '实时流式分段气泡',
      's3.chip2': '本地无头浏览器文转图 (T2I)',
      's3.chip3': '入站语音转文字 (STT)',
      's3.chip4': '群聊滑动窗口记忆 (Group ICL)',
      's3.chip5': 'IM 侧 /approve 远程审批',

      's4.kicker': '04 · Zero-Trust Multi-Device Mesh',
      's4.title': '零信任多设备协同与 Kivio Link 实时拓扑',
      's4.desc': '每个宿主只运行自己拥有所有权的工作（server-owner.sqlite）：手机发令锁屏后宿主继续执行。通过 Google 或 GitHub OAuth 登录 Kivio Link，自动建立 Ed25519 + RFC 9449 ES256 DPoP 端到端绑定连接，并在回家进入局域网时无感热切至直连。',
      's4.openConsole': '打开 Kivio Link 控制台',

      's5.kicker': '05 · Complete Desktop Workbench',
      's5.title': '自动化、知识检索、屏幕热键与本地隐私架构',
      's5.desc': '开发者工程编排与屏幕级知识工作同等重要：从 DAG 节点工作流、Webhook 预检定时任务到全局热键翻译、Lens 取景与 Kivio Study 学术双语精读。',
      'b1.t': '可视化画布自动化与三重触发定时任务',
      'b1.p': '画布支持串联 action.bot 数字员工节点、action.agent 模块化插槽、HTTP、Shell 与 IF/Switch 分支并逐节点保存检查点；定时任务支持日历/Cron、原生 FileWatch 文件监听、零 Token Webhook 事件过滤与退出码 0 前置 Shell 预检。',
      'b2.t': '四重翻译、原位替换绘制与 Lens 冻结取景',
      'b2.p': '常驻系统托盘：支持快速悬浮翻译、跨应用选中粘贴回填、截图 OCR 翻译，以及直接将译文排版还原回原画面的原位替换翻译；Lens 冻结屏幕支持箭头/矩形/马赛克标注，多轮视觉追问后一键交接回主聊天窗口。',
      'b3.t': '本地混合检索知识库与论文双语精读',
      'b3.p': '向量 + FTS 全文混合检索、RRF 融合与可选 Cohere/Jina 重排，正文内联可点击 [n] 溯源徽标；可选启用 Kivio Study 扩展，内置隔离环境 PDF2zh 公式保留双语对照翻译、DOI 书目检索与 Pandoc 导出。',
      'b4.t': '四大原生模型协议与三引擎离线 OCR',
      'b4.p': '原生直连 OpenAI Chat、Anthropic Messages、Gemini generateContent 与 OpenAI Responses（每家支持多 Key 池 401/429 自动故障转移与 OAuth 额度看板）；内置 Apple Vision、Windows OCR 与离线 ONNX RapidOCR。',
      'b5.t': '零系统钥匙串 · 0700/0600 原子凭据隔离',
      'b5.p': '彻底摒弃易反复弹窗的操作系统钥匙串；所有 OAuth Token、IM 密钥与远程凭据采用临时文件 + fsync + 原子 rename 存放在本机私有目录（0700/0600），支持内容寻址媒体去重与超 4 GiB ZIP64 WebDAV 全量备份。',
      'hk.chat': '打开工作台',
      'hk.lens': 'Lens 取景',
      'hk.ocr': '截图翻译',
      'hk.rep': '替换翻译',

      's6.kicker': '06 · Get Started',
      's6.title': '下载 Kivio Desktop 或启动独立宿主',
      's6.desc': '全部源码以 GPL-3.0-or-later 开源。你的密钥、你的数据、你的机器。',
      'dl.macDesc': '支持 macOS 14+（aarch64 .dmg），内置原生 Apple Vision OCR 助手与完整 Tauri v2 工作台。',
      'dl.macBtn': '下载 macOS 安装包 (.dmg)',
      'dl.winDesc': '提供当前用户目录静默升级版（-x64-setup.exe，无 UAC 弹窗）与免安装便携压缩包（-x64-portable.zip）。',
      'dl.winBtn': '下载 Windows 安装版 / 便携版',
      'dl.hostTitle': '无头宿主与 Kivio Link',
      'dl.hostDesc': '在工作站或 Linux 服务器运行独立宿主，无需图形界面即可承载远程 Web 控制面、常驻 Bot 与跨机编码接力。',
      'dl.hostBtn': '进入 Kivio Link 控制台',

      'sp.title': '赞助伙伴 · Crab-ai',
      'sp.desc': '感谢 Crab-ai 赞助本项目。Crab-ai 提供统一的大模型聚合 API 网关，可通过一个 API Key 接入多款主流模型。',
      'sp.cta': '访问 Crab-ai',
      'sp.contact': '赞助合作咨询 ↗',
      'cm.title': '社区交流 · 官方 QQ 群 1104450740',
      'cm.desc': '欢迎加入官方交流群或通过 GitHub Issues 反馈使用体验、提交插件与参与架构讨论。',
      'cm.qrBtn': '扫码入群',
      'cm.modalTitle': 'Kivio 官方交流 QQ 群',
      'cm.copyGroup': '复制群号',

      'foot.desc': '开源桌面多 CLI 编排工作台、纯 Rust 编程智能体内核、常驻数字员工与零信任多设备协同平台。',
      'foot.col1': '核心架构',
      'foot.col2': '平台与文档',
      'foot.col3': '开源与发行',
      'foot.docsOverview': '使用文档',
      'foot.docsPlugins': 'Plugin v1 规范',
      'foot.docsHooks': 'Workflow Hooks',
      'foot.copy': '© 2026 ZM · 基于 GPL-3.0-or-later 许可开源'
    },

    en: {
      'meta.title': 'Kivio Desktop — Native Rust Agent Engine & Multi-CLI Workbench',
      'common.copy': 'Copy',
      'common.copied': 'Copied ✓',
      'common.close': 'Close',
      'nav.pillars': '4 Pillars',
      'nav.cli': 'CLI Mesh',
      'nav.rust': 'Rust Benchmarks',
      'nav.bots': 'Bots & IM',
      'nav.link': 'Kivio Link',
      'nav.docs': 'Docs',
      'nav.console': 'Kivio Link Console',
      'nav.download': 'Download',

      'hero.eyebrow': 'Kivio Desktop v4.0.7 · ~33 MiB Native Installer · GPL-3.0 Open Source',
      'hero.title': 'The Unified Workbench for <span class="accent-gradient">10+ Local CLIs</span><br />&amp; a Pure Rust Agent Core',
      'hero.subtitle': 'Keep using Claude Code, Codex, or Antigravity already installed on your machine — Kivio unifies an in-process pure Rust coding agent engine, cross-CLI code reviews, resident Bots across 13 IM channels, and Kivio Link zero-trust multi-device relay inside a ~33 MiB native macOS & Windows app.',
      'hero.dlMac': 'Download for macOS (Apple Silicon)',
      'hero.dlWin': 'Download for Windows (x64)',
      'hero.dlDefault': 'Download Kivio Desktop',
      'hero.linkCta': 'Kivio Link Console',
      'hero.t1': 'No Mandatory Desktop Account',
      'hero.t2': 'Zero Telemetry · 100% Local Chats & Indexes',
      'hero.t3': 'Zero OS Keychain Popups (0700/0600 Atomic JSON)',
      'hero.t4': 'macOS · Windows · Headless Linux Daemon',

      'p1.title': 'Pure Rust Coding Agent Core',
      'p1.desc': 'In-house kivio-agent-sdk with up to 32 concurrent in-process sub-agents and 3.25 ms warm dispatch across GUI and headless CLI.',
      'p2.title': '10+ Local CLI Control Plane',
      'p2.desc': 'Drive Claude Code, Codex, Antigravity, and 7+ more CLIs with isolated env overrides, cross-agent delegation, and Worktree diffs.',
      'p3.title': 'Resident Bots & 13 IM Channels',
      'p3.desc': 'Isolated home dirs with SOUL.md, guarded MEMORY.md, and deliverable boards over 13 zero-public-IP outbound IM platforms.',
      'p4.title': 'Zero-Trust Multi-Device Mesh',
      'p4.desc': 'Host-owned execution continues when your phone locks, with ~2 ms automatic LAN hot-switching and dirty-worktree Git handoff.',

      's1.kicker': '01 · Local Multi-CLI Control Plane',
      's1.title': 'Orchestrate 10+ Local Coding CLIs in One Workspace',
      's1.desc': 'Auto-detects installed coding CLIs, imports native sessions, and resumes them in their original working directories. Through the local Kivio-server loopback MCP bus, CLIs delegate coding and independent diff reviews to one another without touching ~/.claude or ~/.codex.',

      's2.kicker': '02 · Pure Rust Built-In Engine',
      's2.title': 'Pure Rust kivio-agent-sdk Verified Benchmarks',
      's2.desc': 'Measured head-to-head on Apple M4 (16 GB) under an identical loopback OpenAI SSE + 4-tool schema + disk file-read workload against leading TypeScript coding agents in both persistent warm daemon and cold one-shot modes.',
      's2.envNote': 'Apple M4 (16 GB) · Measured via vmmap -summary & /usr/bin/time -l',
      's2.c1.t': '32-Way In-Process Sub-Agents',
      's2.c1.p': 'Run up to 32 concurrent sub-agents (running / idle / parked / aborted) in one native process with write agent://<id> IRC wakeup and multi-model compare.',
      's2.c2.t': 'Tail-Window DOM Virtualization',
      's2.c2.p': '1,000-step tool streams page a 60-message / 512 KiB tail window, cutting live DOM nodes from 36,095 to 456 and freeing the WebView on close.',
      's2.c3.t': 'Full GUI Smaller Than CLI Binaries',
      's2.c3.p': 'Standalone kivio-agent-sdk is 12.0 MiB; the full macOS .dmg installer with GUI, Rust core, and OCR is just 32.6 MiB (82.0 MiB unpacked).',

      's3.kicker': '03 · Digital Coworkers & Outbound IM Gateway',
      's3.title': 'Resident Bots (SOUL.md + MEMORY.md) & 13 IM Channels',
      's3.desc': 'Each Bot owns an isolated home directory, persona charter (SOUL.md), guarded long-term memory (MEMORY.md), private skills, mounted RAG bases, and deliverable Items — connected to 13 outbound IM gateways.',
      's3.imKicker': '13 Zero-Public-IP Platforms',
      's3.imTitle': 'Pure Outbound Long-Connection Gateway — Zero Public IP Required',
      's3.imDesc': 'Unified under src-tauri/src/im/ with live health indicators and 6-digit pairing approvals; secrets live strictly in im/credentials/*.json (0700/0600).',
      's3.chip1': 'Real-Time Segmented Bubbles',
      's3.chip2': 'Local Headless Markdown-to-Image (T2I)',
      's3.chip3': 'Inbound Voice-to-Text (STT)',
      's3.chip4': 'Sliding Group Context (Group ICL)',
      's3.chip5': 'Remote /approve Tool Gating',

      's4.kicker': '04 · Zero-Trust Multi-Device Mesh',
      's4.title': 'Zero-Trust Multi-Device & Kivio Link Live Topology',
      's4.desc': 'Every host executes the work it owns (server-owner.sqlite) even after your mobile client locks. Sign in with Google or GitHub on Kivio Link to establish Ed25519 + RFC 9449 ES256 DPoP sessions with automatic LAN hot-switching.',
      's4.openConsole': 'Open Kivio Link Console',

      's5.kicker': '05 · Complete Desktop Workbench',
      's5.title': 'Visual DAG Automations, Hybrid RAG & Screen-Level AI',
      's5.desc': 'Built equally for software engineers and knowledge workers — from node workflows and prechecked schedules to hotkey translation, Lens capture, and Kivio Study.',
      'b1.t': 'Visual DAG Canvas & Prechecked Schedules',
      'b1.p': 'Chain action.bot digital coworkers, modular action.agent slots, HTTP, shell, and IF/Switch branches with per-node checkpoints; bind Cron, native FileWatch, or zero-token filtered Webhook schedules with exit-0 shell prechecks.',
      'b2.t': '4-Mode Translation & Lens Freeze-Screen Q&A',
      'b2.p': 'Always ready in the system tray: quick float translate, selection paste-back, screenshot OCR, and in-place visual layout replacement — plus Lens freeze-screen annotation (arrow, rect, mosaic) with 1-click chat handoff.',
      'b3.t': 'Local Hybrid RAG & Kivio Study PDF2zh',
      'b3.p': 'Vector + FTS5 hybrid retrieval with RRF fusion, optional Cohere/Jina reranking, and clickable [n] citations; opt-in Kivio Study adds isolated PDF2zh formula-preserving bilingual PDFs, DOI lookup, and Pandoc export.',
      'b4.t': '4 Native Model Protocols & Triple-Engine OCR',
      'b4.p': 'Direct OpenAI Chat, Anthropic Messages, Gemini generateContent, and OpenAI Responses with multi-key pool auto-failover (401/429) and OAuth quota meters; Apple Vision, Windows OCR, and offline ONNX RapidOCR.',
      'b5.t': 'Zero OS Keychain · 0700/0600 Atomic Storage',
      'b5.p': 'Eliminates repeated OS Keychain password popups; all OAuth, IM, and remote credentials write atomically via fsync + rename into 0700/0600 private JSON files, paired with content-addressed media and >4 GiB ZIP64 WebDAV backups.',
      'hk.chat': 'Open Workbench',
      'hk.lens': 'Lens Capture',
      'hk.ocr': 'Screenshot OCR',
      'hk.rep': 'Replace Translate',

      's6.kicker': '06 · Get Started',
      's6.title': 'Download Kivio Desktop or Run a Headless Host',
      's6.desc': 'Fully open source under GPL-3.0-or-later. Your keys, your data, your machine.',
      'dl.macDesc': 'For macOS 14+ (Apple Silicon aarch64 .dmg) with native Apple Vision OCR helper and Tauri v2 workbench.',
      'dl.macBtn': 'Download for macOS (.dmg)',
      'dl.winDesc': 'User-directory NSIS installer (-x64-setup.exe, silent updates without UAC prompts) and zero-install portable .zip.',
      'dl.winBtn': 'Download Windows Setup / Portable',
      'dl.hostTitle': 'Headless Host & Kivio Link',
      'dl.hostDesc': 'Run ./kivio up on workstations or Linux servers without a display to host Remote Web, resident Bots, and multi-device handoffs.',
      'dl.hostBtn': 'Launch Kivio Link Console',

      'sp.title': 'Sponsor · Crab-ai',
      'sp.desc': 'Thanks to Crab-ai for sponsoring Kivio. Crab-ai provides a unified LLM API gateway connecting leading frontier models with a single API key.',
      'sp.cta': 'Visit Crab-ai',
      'sp.contact': 'Sponsorship Inquiry ↗',
      'cm.title': 'Community · Official QQ Group 1104450740',
      'cm.desc': 'Join the official Kivio community group or open an issue on GitHub to share feedback, plugins, and architecture proposals.',
      'cm.qrBtn': 'Show QR Code',
      'cm.modalTitle': 'Kivio Official QQ Group',
      'cm.copyGroup': 'Copy Group ID',

      'foot.desc': 'Open-source local multi-CLI orchestration workbench, pure Rust coding agent engine, resident Bots, and zero-trust multi-device mesh.',
      'foot.col1': 'Architecture',
      'foot.col2': 'Platform & Docs',
      'foot.col3': 'Open Source',
      'foot.docsOverview': 'Documentation',
      'foot.docsPlugins': 'Plugin v1 Spec',
      'foot.docsHooks': 'Workflow Hooks',
      'foot.copy': '© 2026 ZM · Open source under GPL-3.0-or-later'
    }
  };

  /* ---------------- 5-Tab Hero Window Stage Data ---------------- */
  const STAGE_TABS = [
    {
      id: 'workbench',
      img: 'assets/screenshots/chat-client.png',
      badge: 'Right Review Dock · PTY',
      zh: {
        tab: '统一工作台与 Diff 审查',
        crumb: 'kivio-desktop — feat/dpop-auth · 右侧文件树 / 行级 Git Diff / 原生终端',
        caption: '<strong>对话与代码审查同屏联动：</strong>每轮代理修改自动生成变更摘要卡，一键在右侧 Dock 展开词级高亮 Diff、提交分支或唤醒 forkpty / ConPTY 真实终端。',
        chips: ['Git Worktree 隔离', '+N -N 词级 Diff', '真实 PTY 终端']
      },
      en: {
        tab: 'Workbench & Diff Review',
        crumb: 'kivio-desktop — feat/dpop-auth · File Tree / Inline Git Diff / Native PTY',
        caption: '<strong>Chat & diff review side by side:</strong> Post-turn file change cards open straight into the right Dock for word-level diffs, branch commits, and real forkpty / ConPTY terminals.',
        chips: ['Git Worktree Isolation', 'Word-Level Diff', 'Native PTY']
      }
    },
    {
      id: 'cli',
      img: 'assets/screenshots/cli-orchestration.png',
      badge: '10+ Local CLIs · MCP Bus',
      zh: {
        tab: '10+ 本地 CLI 编排',
        crumb: 'Kivio-server MCP — Codex CLI → Antigravity 跨代理独立代码审查',
        caption: '<strong>合一代理 · 模型 · 思考强度选择器：</strong>顶栏直连本机 10+ 编码 CLI，经 Kivio-server 跨 CLI 委派子对话并在父对话下自动归组回收。',
        chips: ['Claude / Codex / Antigravity', '原生会话续聊', '思考强度滑杆']
      },
      en: {
        tab: '10+ Local CLI Mesh',
        crumb: 'Kivio-server MCP — Codex CLI → Antigravity Cross-Agent Diff Review',
        caption: '<strong>Unified Agent · Model · Reasoning Picker:</strong> Switch across 10+ local CLIs and delegate cross-agent sub-threads grouped cleanly beneath the parent conversation.',
        chips: ['Claude / Codex / Antigravity', 'Native Session Resume', 'Reasoning Slider']
      }
    },
    {
      id: 'bots',
      img: 'assets/screenshots/real-workspace-board.png',
      badge: 'SOUL.md · 13 IM Channels',
      zh: {
        tab: 'Bot 数字员工与看板',
        crumb: 'Bots / release-sheriff — 独立家目录 · MEMORY.md · 交付事项看板',
        caption: '<strong>有长期身份与职责的数字员工：</strong>独立持有家目录文件、专属技能与事项看板，关联定时任务或自动化完结时自动唤醒 waiting 事项并推送到飞书/企微/微信。',
        chips: ['独立家目录隔离', 'Items 交付看板', '13 大免公网 IP 渠道']
      },
      en: {
        tab: 'Resident Bots & Board',
        crumb: 'Bots / release-sheriff — Isolated Home · MEMORY.md · Deliverable Board',
        caption: '<strong>Persistent digital coworkers:</strong> Isolated home directory, guarded memory, and deliverable items that auto-wake on schedule/DAG completion and push to 13 IM platforms.',
        chips: ['Home Dir Isolation', 'Deliverable Kanban', '13 Outbound IMs']
      }
    },
    {
      id: 'dag',
      img: 'assets/screenshots/automation-canvas.png',
      badge: 'DAG Canvas · Checkpoints',
      zh: {
        tab: 'DAG 画布自动化',
        crumb: 'Tasks / Automations — 多 Bot 串联接力 · 模块化 Agent 插槽 · 节点检查点',
        caption: '<strong>可视化节点工作流画布：</strong>将触发器、action.bot 数字员工、action.agent 插槽、HTTP 与条件分支连成 DAG，逐节点落盘运行记录与输入输出排错视图。',
        chips: ['action.bot 节点串联', 'IF / Switch 分支', '逐节点运行回放']
      },
      en: {
        tab: 'DAG Automation Canvas',
        crumb: 'Tasks / Automations — Multi-Bot Relay · Agent Slots · Node Checkpoints',
        caption: '<strong>Visual node workflow canvas:</strong> Connect triggers, action.bot coworkers, modular action.agent slots, HTTP, and conditional branches with per-node checkpoint inspection.',
        chips: ['Multi-Bot Chaining', 'IF / Switch Logic', 'Per-Node Checkpoints']
      }
    },
    {
      id: 'plugins',
      img: 'assets/screenshots/real-plugin-market.png',
      badge: 'Plugin v1 · ClawHub · MCP',
      zh: {
        tab: '插件生态与屏幕工具',
        crumb: 'Extensions — Kivio Plugin v1 · MCP Apps (SEP-1865) · Skills & Kivio Study',
        caption: '<strong>开放插件格式与屏幕级效率套件：</strong>兼容 .kivio-plugin / .codex-plugin / .claude-plugin 导入，支持沙箱 HTML 页面回复、MCP Apps 交互界面与全局热键翻译/Lens。',
        chips: ['Kivio Plugin v1', 'MCP Apps 沙箱视图', 'Kivio Study 扩展']
      },
      en: {
        tab: 'Plugins & Screen Tools',
        crumb: 'Extensions — Kivio Plugin v1 · MCP Apps (SEP-1865) · Skills & Kivio Study',
        caption: '<strong>Open plugin ecosystem & screen suite:</strong> Import .kivio-plugin / .codex-plugin / .claude-plugin packages alongside inline HTML views, MCP Apps, and hotkey Translate/Lens.',
        chips: ['Kivio Plugin v1', 'Sandboxed MCP Apps', 'Kivio Study']
      }
    }
  ];

  /* ---------------- 11 Agents Dock Data ---------------- */
  const AGENTS = [
    {
      id: 'kivio',
      name: 'Kivio Agent',
      icon: 'assets/logo-mark.png',
      invert: true,
      proto: 'Rust SDK · In-Process',
      zh: '纯 Rust 进程内内置运行时（kivio-agent-sdk），支持 32 路并发子代理、按需工具（read/write tool://）、换模型回答与清空上下文。',
      en: 'In-process pure Rust runtime (kivio-agent-sdk) with 32-way concurrent sub-agents, on-demand tools (read/write tool://), and multi-model re-answering.'
    },
    {
      id: 'claude',
      name: 'Claude Code',
      icon: 'assets/agents/claude.svg',
      invert: false,
      proto: 'Persistent CLI · MCP',
      zh: '一会话一常驻进程（次轮响应 ~0.1s），通过 alwaysLoad 挂载 Kivio-server MCP，支持内联工具审批、问用户卡片、Task 子代理与原生会话导入续聊。',
      en: 'Persistent per-session process (~0.1s subsequent turn overhead), alwaysLoad Kivio-server MCP injection, inline approvals, Ask-User cards, and native session resume.'
    },
    {
      id: 'codex',
      name: 'Codex CLI',
      icon: 'assets/agents/codex.svg',
      invert: false,
      proto: 'App-Server · Voice Bus',
      zh: '深度接入原生会话续聊、真实 RPC 上下文压缩与 ChatGPT 订阅实时语音编排通道，可直接经 delegate_task 跨 CLI 派发工作。',
      en: 'Native session binding, RPC context compaction, ChatGPT subscription real-time voice orchestration, and direct cross-CLI delegate_task dispatch.'
    },
    {
      id: 'antigravity',
      name: 'Antigravity',
      icon: 'assets/agents/antigravity.svg',
      invert: false,
      proto: 'ACP · Tool Search',
      zh: '复用本机 ACP 协议接入并自动注入当轮 MCP 配置，支持原生会话导入恢复、套餐额度读取、ACP Todo 追踪及按需 HTML 页面回复工具。',
      en: 'Local ACP integration with per-turn MCP injection, native session import/resume, quota inspection, ACP Todo lists, and on-demand HTML render tools.'
    },
    {
      id: 'gemini',
      name: 'Gemini CLI',
      icon: 'assets/agents/gemini.svg',
      invert: false,
      proto: 'ACP · kivio_ask_user',
      zh: '通过 ACP 桥接本机 Kivio-server，额外常驻提供 kivio_ask_user 结构化提问卡片与跨代理协作工具。',
      en: 'Bridged via ACP to Kivio-server with dedicated kivio_ask_user interactive question cards and cross-agent delegation tools.'
    },
    {
      id: 'opencode',
      name: 'OpenCode',
      icon: 'assets/agents/opencode.svg',
      invert: true,
      proto: 'ACP · opencode.jsonc',
      zh: '同时解析全局配置与项目级 opencode.jsonc 自定义服务商模型，支持原生会话导入、ACP Todo 列表与隔离环境变量覆盖。',
      en: 'Discovers both global and project-level opencode.jsonc custom models with native session import, ACP Todo tracking, and isolated env overrides.'
    },
    {
      id: 'pi',
      name: 'Pi CLI',
      icon: 'assets/agents/pi.svg',
      invert: false,
      proto: 'RPC · Dynamic Tools',
      zh: '常驻 RPC 会话通过进程环境安全注入临时扩展，支持 notifications/tools/list_changed 动态启用按需工具、轮内引导（steer）与轨迹分叉。',
      en: 'Persistent RPC session with ephemeral env-injected extension, dynamic tools/list_changed discovery, mid-turn steering, and trajectory branching.'
    },
    {
      id: 'dsh',
      name: 'DeepSeek Harness',
      icon: 'assets/agents/dsh.svg',
      invert: false,
      proto: 'JSON-RPC · 4 Modes',
      zh: '挂载官方 MCP 客户端（凭据仅走初始化请求，不写共享 profile），绑定项目 Host Workspace，支持四档模式、后台子代理与轮内即时引导。',
      en: 'Mounts official MCP client via init handshake without writing shared profiles; binds Host Workspace with 4 agent modes and mid-turn steering.'
    },
    {
      id: 'grok',
      name: 'Grok CLI',
      icon: 'assets/agents/grok.svg',
      invert: true,
      proto: 'ACP · 500k Context',
      zh: '支持 Grok 4.6/4.7 500k 上下文窗口、原生会话导入续聊、上游 503/429 重试状态透出与 ACP Todo 列表。',
      en: 'Supports Grok 4.6/4.7 500k context windows, native session import/resume, upstream retry telemetry, and ACP Todo lists.'
    },
    {
      id: 'kimi',
      name: 'Kimi CLI',
      icon: 'assets/agents/kimi.svg',
      invert: false,
      proto: 'ACP · Cache Metrics',
      zh: '走原生 ACP 会话续聊并精确统计高命中前缀缓存 Token，支持自定义供应商配置与跨代理委派。',
      en: 'Native ACP session continuity with accurate prefix-cache token accounting, custom provider profiles, and cross-agent delegation.'
    },
    {
      id: 'hermes',
      name: 'Hermes',
      icon: 'assets/agents/hermes.svg',
      invert: true,
      proto: 'Local CLI Adapter',
      zh: '按项目目录自动探测可执行环境与可用模型，纳入统一顶栏选择器与编排队列。',
      en: 'Per-project executable and model discovery integrated into the unified titlebar picker and persistent orchestration queue.'
    }
  ];

  /* ---------------- 3 Interactive CLI Scenarios ---------------- */
  const CLI_SCENARIOS = [
    {
      id: 'cross-review',
      tag: 'Kivio-server MCP · delegate_task',
      consoleTitle: '127.0.0.1:<random>/mcp · Bearer Scoped',
      zh: {
        title: '跨 CLI 编码与独立代码审查',
        desc: '在 Codex 对话中完成重构后，直接通过本机 Kivio-server 将独立审查委派给 Antigravity，子对话自动归组在父对话下并内联返回结构化结果。',
        lines: [
          { badge: 'USER', cls: 'tb-user', html: '在独立工作树完成 DPoP 令牌续期后，交由 Antigravity 审查并发竞态。' },
          { badge: 'CODEX', cls: 'tb-cli', html: '已完成 <code>src/environment-runtime/authorization.ts</code> 修改（+84 -19），正在调用本机 MCP...' },
          { badge: 'MCP', cls: 'tb-mcp', html: '<code>delegate_task({ agent: "antigravity", worktree: "feat/dpop", output_schema: "ReviewReport" })</code>' },
          { badge: 'AGY', cls: 'tb-cli', html: 'Antigravity 子对话已启动 · 自动继承工作区只读审查权限（零弹窗放行第一方 MCP）' },
          { badge: 'DONE', cls: 'tb-ok', html: '✓ 收到 16 KB 内联校验报告：0 阻塞项，确认 60s 预续期窗口锁隔离安全，父对话自动唤醒汇总。' }
        ]
      },
      en: {
        title: 'Cross-CLI Implementation & Independent Review',
        desc: 'Finish a refactor in Codex and delegate an independent diff review to Antigravity over loopback Kivio-server MCP — grouped beneath the parent thread.',
        lines: [
          { badge: 'USER', cls: 'tb-user', html: 'Refactor DPoP token renewal in a worktree, then have Antigravity audit race conditions.' },
          { badge: 'CODEX', cls: 'tb-cli', html: 'Updated <code>src/environment-runtime/authorization.ts</code> (+84 -19); invoking local MCP bus...' },
          { badge: 'MCP', cls: 'tb-mcp', html: '<code>delegate_task({ agent: "antigravity", worktree: "feat/dpop", output_schema: "ReviewReport" })</code>' },
          { badge: 'AGY', cls: 'tb-cli', html: 'Antigravity child thread spawned · inherited workspace grant (auto-approved first-party MCP)' },
          { badge: 'DONE', cls: 'tb-ok', html: '✓ Verified 16 KB structured output: 0 blockers, 60s pre-expiry mutex verified; parent turn resumed.' }
        ]
      }
    },
    {
      id: 'env-isolation',
      tag: 'Process-Scoped Env · cc-switch',
      consoleTitle: 'Isolated Child Env · Zero Config Pollution',
      zh: {
        title: '零侵入中转配置与原生会话绑定',
        desc: '支持一键从 cc-switch 导入或为每个 CLI 单独挂载第三方供应商与环境变量，仅对 Kivio 拉起的子进程生效，绝不改写 ~/.claude 或 ~/.codex。',
        lines: [
          { badge: 'IMPORT', cls: 'tb-mcp', html: '读取本机 <code>cc-switch</code> 预设列表 · 选择 Claude Code 专属聚合路由与模型覆盖' },
          { badge: 'SPAWN', cls: 'tb-cli', html: '仅向子进程注入受控环境变量 · 本机 <code>~/.claude/settings.json</code> 磁盘字节保持 0 改动' },
          { badge: 'RESUME', cls: 'tb-mcp', html: '绑定原工作目录恢复原生会话快照（ADR-0001：历史真身仍归原 CLI 维护）' },
          { badge: 'TOOLS', cls: 'tb-cli', html: '按需开放 <code>kivio_web_search</code> · <code>kivio_knowledge_search</code> · <code>html_render</code>' },
          { badge: 'DONE', cls: 'tb-ok', html: '✓ 外部 CLI 与原生终端随时双向无缝续聊，凭据随会话连接释放即时吊销。' }
        ]
      },
      en: {
        title: 'Non-Invasive Relay Overrides & Session Binding',
        desc: 'Import profiles from cc-switch or attach per-CLI relay endpoints and env vars scoped strictly to Kivio-spawned processes — ~/.claude and ~/.codex stay untouched.',
        lines: [
          { badge: 'IMPORT', cls: 'tb-mcp', html: 'Imported <code>cc-switch</code> relay profile · bound per-CLI custom endpoint & model override' },
          { badge: 'SPAWN', cls: 'tb-cli', html: 'Scoped env vars injected into child process only · 0 bytes modified in <code>~/.claude</code>' },
          { badge: 'RESUME', cls: 'tb-mcp', html: 'Bound native session ID to original working directory (ADR-0001 native ownership preserved)' },
          { badge: 'TOOLS', cls: 'tb-cli', html: 'Exposed on-demand <code>kivio_web_search</code> · <code>kivio_knowledge_search</code> · <code>html_render</code>' },
          { badge: 'DONE', cls: 'tb-ok', html: '✓ Continue seamlessly in either Kivio GUI or terminal CLI; scoped bearer revokes on exit.' }
        ]
      }
    },
    {
      id: 'worktree-dock',
      tag: 'Git Worktree · Right Review Dock',
      consoleTitle: 'git worktree · Inline Diff & ConPTY/forkpty',
      zh: {
        title: 'Git Worktree 并行改码与全向线程引导',
        desc: '多代理在各自独立 Git Worktree 并行施工互不踩踏；运行中支持全向消息引导（steer）与公开提问代答，完成后直通右侧 PR / Git 审查面板。',
        lines: [
          { badge: 'BRANCH', cls: 'tb-user', html: '新建对话勾选「首次发送创建独立工作树」 → 自动检出 <code>worktrees/refactor-im</code>' },
          { badge: 'STEER', cls: 'tb-mcp', html: '<code>kivio_thread_send(promote_to_steer=true)</code> 向活跃子对话实时注入补充约束' },
          { badge: 'DIFF', cls: 'tb-cli', html: '轮次完成产出变更卡片：<code>14 files changed, +312 -98</code> · 点击直达右侧 Git 页签' },
          { badge: 'PR', cls: 'tb-mcp', html: '右侧 Dock PR 面板读取 GitHub CLI CI 状态，一键推送分支并就地创建 Pull Request' },
          { badge: 'DONE', cls: 'tb-ok', html: '✓ 文件树监听、词级差异高亮、分支提交与原生 PTY 终端在同一窗口闭环。' }
        ]
      },
      en: {
        title: 'Parallel Git Worktrees & Live Thread Steering',
        desc: 'Isolate concurrent agents in dedicated Git worktrees, steer active turns via omnidirectional thread messaging, and ship PRs from the right Review Dock.',
        lines: [
          { badge: 'BRANCH', cls: 'tb-user', html: 'Enabled "Create isolated worktree on first send" → checked out <code>worktrees/refactor-im</code>' },
          { badge: 'STEER', cls: 'tb-mcp', html: '<code>kivio_thread_send(promote_to_steer=true)</code> steers active child turn at step boundary' },
          { badge: 'DIFF', cls: 'tb-cli', html: 'Post-turn file change card: <code>14 files changed, +312 -98</code> → opens inline Dock diff' },
          { badge: 'PR', cls: 'tb-mcp', html: 'Right Dock PR panel inspects GitHub CLI checks, pushes branch, and creates PR in place' },
          { badge: 'DONE', cls: 'tb-ok', html: '✓ Live FS watcher, word-level diffs, commits, and real PTY terminal in one window.' }
        ]
      }
    }
  ];

  /* ---------------- Rust Benchmark Explorer Data ---------------- */
  const BENCHMARKS = [
    {
      id: 'warm-latency',
      zh: {
        tab: '16 路热态并发延迟',
        headline: '16 路常驻会话并发执行（排除冷启动，各自原生热态常驻模式）',
        multiplier: '较热态 Pi 快 7.1× · 较 OpenCode 守护快 108×',
        rows: [
          { label: 'Kivio 内置引擎 (Rust · 进程内 Tokio 热态)', val: '3.25 ms', pct: 3.5, kivio: true },
          { label: 'Pi Agent v1.7.0 (Node.js v24 · 常驻 --mode rpc)', val: '23.1 ms (7.1×)', pct: 18, kivio: false },
          { label: 'OpenCode v1.18.34 (Bun · 单守护 serve HTTP /session)', val: '351 ms (108×)', pct: 100, kivio: false }
        ]
      },
      en: {
        tab: '16-Session Warm Latency',
        headline: '16 Concurrent Warm Sessions (Cold Start Excluded · Native Persistent Daemons)',
        multiplier: '7.1× faster than warm Pi · 108× faster than OpenCode daemon',
        rows: [
          { label: 'Kivio Built-In Engine (Rust · In-Process Tokio)', val: '3.25 ms', pct: 3.5, kivio: true },
          { label: 'Pi Agent v1.7.0 (Node.js v24 · Warm --mode rpc)', val: '23.1 ms (7.1×)', pct: 18, kivio: false },
          { label: 'OpenCode v1.18.34 (Bun · Single serve HTTP /session)', val: '351 ms (108×)', pct: 100, kivio: false }
        ]
      }
    },
    {
      id: 'warm-ram',
      zh: {
        tab: '16 路常驻物理内存',
        headline: '16 路并发热态会话总物理内存占用（macOS vmmap -summary 采集）',
        multiplier: '省 107× ~ 212× 物理内存',
        rows: [
          { label: 'Kivio 内置引擎 (16 路热态会话总计)', val: '8.8 MiB', pct: 2.8, kivio: true },
          { label: 'OpenCode v1.18.34 (单守护 serve 进程)', val: '950 MiB (107×)', pct: 51, kivio: false },
          { label: 'Pi Agent v1.7.0 (16 路常驻 RPC 进程)', val: '1.83 GiB (212×)', pct: 100, kivio: false }
        ]
      },
      en: {
        tab: '16-Session Physical RAM',
        headline: 'Total Resident Physical RAM Across 16 Warm Sessions (macOS vmmap -summary)',
        multiplier: '107× to 212× lower RAM footprint',
        rows: [
          { label: 'Kivio Built-In Engine (16 Warm Sessions Total)', val: '8.8 MiB', pct: 2.8, kivio: true },
          { label: 'OpenCode v1.18.34 (Single serve Daemon)', val: '950 MiB (107×)', pct: 51, kivio: false },
          { label: 'Pi Agent v1.7.0 (16 Warm RPC Workers)', val: '1.83 GiB (212×)', pct: 100, kivio: false }
        ]
      }
    },
    {
      id: 'cold-start',
      zh: {
        tab: '单次子进程冷启动',
        headline: '单次 CLI 子进程冷启动完整工具循环耗时（/usr/bin/time -l 采集）',
        multiplier: '7.15 ms / 4.9 MiB · 快 22× ~ 135×',
        rows: [
          { label: 'Kivio (kivio-agent-sdk 单次进程执行 · 4.9 MiB)', val: '7.15 ms', pct: 3.5, kivio: true },
          { label: 'Pi Agent v1.7.0 (pi -p 单次执行)', val: '157 ms (22×)', pct: 24, kivio: false },
          { label: 'OpenCode v1.18.34 (opencode run 单次执行)', val: '965 ms (135×)', pct: 100, kivio: false }
        ]
      },
      en: {
        tab: 'One-Shot Cold Start',
        headline: 'One-Shot Subprocess Cold-Start Tool Loop Execution (/usr/bin/time -l)',
        multiplier: '7.15 ms / 4.9 MiB · 22× to 135× faster',
        rows: [
          { label: 'Kivio (kivio-agent-sdk One-Shot · 4.9 MiB RAM)', val: '7.15 ms', pct: 3.5, kivio: true },
          { label: 'Pi Agent v1.7.0 (pi -p One-Shot)', val: '157 ms (22×)', pct: 24, kivio: false },
          { label: 'OpenCode v1.18.34 (opencode run One-Shot)', val: '965 ms (135×)', pct: 100, kivio: false }
        ]
      }
    },
    {
      id: 'footprint',
      zh: {
        tab: '安装包与运行时体积',
        headline: '含完整桌面 GUI + Rust 核心 + OCR 的安装包 vs 纯终端 CLI 体积',
        multiplier: '完整桌面应用仅为纯终端 CLI 的 1/4 ~ 1/8',
        rows: [
          { label: 'kivio-agent-sdk 独立纯 Rust 引擎二进制', val: '12.0 MiB', pct: 4.5, kivio: true },
          { label: 'Kivio Desktop 完整 macOS .dmg 安装包 (含 GUI + OCR)', val: '32.6 MiB', pct: 12, kivio: true },
          { label: 'OpenCode 终端单文件二进制 (无 GUI)', val: '138 MiB (4.2×)', pct: 50, kivio: false },
          { label: 'Pi Agent + Node.js 运行时总体积 (无 GUI)', val: '278 MiB (8.5×)', pct: 100, kivio: false }
        ]
      },
      en: {
        tab: 'Installer & Binary Size',
        headline: 'Complete Native GUI + Rust Core + OCR Installer vs. Terminal-Only CLIs',
        multiplier: '4.2× to 8.5× smaller than CLI-only runtimes',
        rows: [
          { label: 'kivio-agent-sdk Standalone Rust Binary', val: '12.0 MiB', pct: 4.5, kivio: true },
          { label: 'Kivio Desktop Full macOS .dmg (GUI + Rust + OCR)', val: '32.6 MiB', pct: 12, kivio: true },
          { label: 'OpenCode Terminal-Only Binary (No GUI)', val: '138 MiB (4.2×)', pct: 50, kivio: false },
          { label: 'Pi Agent + Node.js Runtime Footprint (No GUI)', val: '278 MiB (8.5×)', pct: 100, kivio: false }
        ]
      }
    }
  ];

  /* ---------------- Resident Bot Home Directory Files ---------------- */
  const BOT_FILES = [
    {
      id: 'soul',
      label: 'SOUL.md',
      zh: {
        code: `# Release Sheriff (常驻发版值班数字员工)
runtime: claude-code (pinned on Mac-Studio-Host)
knowledge_bases: ["kb_engineering_standards", "kb_release_checklist"]

## Role & Boundaries
- 负责每日主干构建巡检、跨 CLI 回归审查与发版检查单核验。
- 严格遵循「家目录 · 项目 · 临时工作空间」三方边界：
  长期模板保存在 ./references/，业务代码仅在获准登记项目中委派子代理操作。
- 严禁系统按任务自动更换驱动代理或执行机器；跨机协作走显式授权委托。`,
        foot: '切换底层大脑（内置 Rust / 任意本地 CLI）时，家目录、专属技能、知识库与事项看板 100% 保持不变。'
      },
      en: {
        code: `# Release Sheriff (Resident Digital Coworker)
runtime: claude-code (pinned on Mac-Studio-Host)
knowledge_bases: ["kb_engineering_standards", "kb_release_checklist"]

## Role & Boundaries
- Owns daily main-branch verification, cross-CLI diff audits, and release gates.
- Enforces the 3-way boundary (Bot Home · Registered Project · Scratch):
  reusable runbooks stay in ./references/; repo edits run via scoped delegations.
- Runtime and host bindings never auto-mutate silently across tasks.`,
        foot: 'Switching the underlying brain (Rust SDK or any local CLI) preserves 100% of home files, skills, RAG mounts, and Items.'
      }
    },
    {
      id: 'memory',
      label: 'MEMORY.md',
      zh: {
        code: `# Guarded Long-Term Memory (MEMORY.md + memory/*.md)
- [2026-12-10] 发版门禁约定：触发 v* tag 前必须在 Items 建立 NeedsYou 审批项，
  由维护者在飞书或桌面端确认是否制作重大更新导览弹窗。
- [2026-12-11] Windows 构建机 (Bot-Win-Builder) 私聊往来：
  已确认便携包 SHA-256 校验脚本输出在 artifacts/sha256sums.txt。
- [Inheritance] 默认仅只读继承全局 L1 个人偏好，绝不反向污染全局聊天记忆。`,
        foot: '同一用户的两个 Bot 可开启带原文引用的私聊协作往来，各自继续使用独立执行会话与工具权限。'
      },
      en: {
        code: `# Guarded Long-Term Memory (MEMORY.md + memory/*.md)
- [2026-12-10] Release rule: always open a NeedsYou Item before tagging v*
  so the maintainer confirms release-highlight modal requirements via Feishu/GUI.
- [2026-12-11] Peer DM thread with Bot-Win-Builder:
  portable zip SHA-256 manifest verified at artifacts/sha256sums.txt.
- [Inheritance] Read-only global L1 user preferences; never mutates global memory.`,
        foot: 'Two Bots owned by the user collaborate via cited peer DM threads while retaining separate execution sessions and permissions.'
      }
    },
    {
      id: 'items',
      label: 'Items 看板',
      zh: {
        code: `ID          STATUS      LINKED RESOURCE                 CHANNEL NOTIFY
----------------------------------------------------------------------
ITEM-104    running     delegation://antigravity-diff   Feishu #release
ITEM-105    waiting     schedule://nightly-cargo-test   Auto-wake on exit 0
ITEM-106    needs_you   approval://confirm-changelog    Slack BlockKit + Push
ITEM-107    done        automation://dag-smoke-verify   Archived · 3.1s`,
        foot: '事项支持关联 delegation / schedule / automation / url / file；定时任务或画布自动化完结时自动唤醒 waiting 事项。'
      },
      en: {
        code: `ID          STATUS      LINKED RESOURCE                 CHANNEL NOTIFY
----------------------------------------------------------------------
ITEM-104    running     delegation://antigravity-diff   Feishu #release
ITEM-105    waiting     schedule://nightly-cargo-test   Auto-wake on exit 0
ITEM-106    needs_you   approval://confirm-changelog    Slack BlockKit + Push
ITEM-107    done        automation://dag-smoke-verify   Archived · 3.1s`,
        foot: 'Items link to delegation, schedule, automation, url, or file — automatically waking waiting items when schedules or DAGs finish.'
      }
    },
    {
      id: 'skills',
      label: 'skills/ & RAG',
      zh: {
        code: `<appDataDir>/bots/release-sheriff/
├── SOUL.md
├── MEMORY.md
├── skills/
│   └── changelog-audit/SKILL.md   # 文件变更时自动热刷新会话目录与托管 AGENTS.md
├── references/
│   └── packaging-matrix.md        # 自包含参考资料，不依赖外部临时聊天目录
└── inbox/                         # 入站 IM 媒体与跨 Bot 投递附件安全落盘`,
        foot: '挂载本地知识库后，主对话、群聊子话题与画布无头 action.bot 节点自动解锁混合检索工具。'
      },
      en: {
        code: `<appDataDir>/bots/release-sheriff/
├── SOUL.md
├── MEMORY.md
├── skills/
│   └── changelog-audit/SKILL.md   # Hot-reloads skill snapshot & managed AGENTS.md
├── references/
│   └── packaging-matrix.md        # Self-contained references inside Bot home
└── inbox/                         # Inbound IM attachments & peer handoff files`,
        foot: 'Mounted local RAG knowledge bases automatically unlock hybrid retrieval across Home Chat, group topics, and headless DAG nodes.'
      }
    }
  ];

  /* ---------------- 13 IM Channels Data ---------------- */
  const IM_CHANNELS = [
    { zh: '飞书 / Lark', en: 'Feishu / Lark', proto: 'Protobuf WSS · 流式卡片' },
    { zh: '企业微信', en: 'WeCom', proto: 'Bot WSS · 原生流式' },
    { zh: '个人微信', en: 'WeChat', proto: 'iLink QR · AES-128-ECB' },
    { zh: 'QQ 官方机器人', en: 'QQ Official', proto: 'Bot v2 WSS · 私聊流式' },
    { zh: 'QQ 个人号', en: 'OneBot v11', proto: 'Forward WS · CQ Segments' },
    { zh: 'Telegram', en: 'Telegram', proto: 'Long Poll · Draft Stream' },
    { zh: '钉钉 DingTalk', en: 'DingTalk', proto: 'Stream WSS · OpenAPI' },
    { zh: 'Discord', en: 'Discord', proto: 'Gateway v10 WSS · Thread' },
    { zh: 'Slack', en: 'Slack', proto: 'Socket Mode · Block Kit' },
    { zh: 'KOOK', en: 'KOOK', proto: 'Gateway v3 · KMarkdown' },
    { zh: 'Mattermost', en: 'Mattermost', proto: 'WS v4 · root_id Thread' },
    { zh: 'Matrix', en: 'Matrix', proto: 'Client-Server v3 /sync' },
    { zh: 'macOS iMessage', en: 'macOS iMessage', proto: 'Read-only chat.db · Local' }
  ];

  /* ---------------- 3 Multi-Device Kivio Link Topologies ---------------- */
  const TOPOLOGIES = [
    {
      id: 'dpop-tunnel',
      step: 'MODE 01 · ZERO-TRUST RELAY',
      zh: {
        tab: 'Kivio Link 反向隧道与 DPoP',
        nodes: [
          { role: 'CLIENT', name: '随身笔记本 / 手机', sub: 'ES256 DPoP 私钥签名', hi: false },
          { arrow: 'HTTPS / WSS ⇄' },
          { role: 'KIVIO LINK', name: 'link.kivio-desktop.xyz', sub: 'Google / GitHub OAuth', hi: true },
          { arrow: '⇐ 纯出站二进制隧道' },
          { role: 'HOST OWNER', name: '家里工作站 · kivio up', sub: 'Ed25519 宿主身份核验', hi: false }
        ],
        packet: 'TunnelFrame Binary v1 · RFC 9449 DPoP (ath + htu 绑定) · 8 位设备短码核验',
        title: '免公网 IP 纯出站多路复用隧道，中继零明文凭据留存',
        desc: '宿主机主动向 link.kivio-desktop.xyz 建立单条多路复用反向 WebSocket 隧道。客户端使用不可导出的 P-256 WebCrypto 密钥逐请求签发 RFC 9449 DPoP 证明，由宿主机用本地 Ed25519 密钥直接核验并签发短期会话令牌。',
        bullets: [
          '原生 Google 与 GitHub OAuth Device Flow 登录，无需记忆或托管额外云端密码',
          '支持开启新设备 8 位短码（XXXX-XXXX）二次审批与单设备即时吊销',
          '内置 SOCKS5 / HTTP 远程端口预览隧道，在本地浏览器安全预览远端开发服务器'
        ]
      },
      en: {
        tab: 'Kivio Link Tunnel & DPoP',
        nodes: [
          { role: 'CLIENT', name: 'Laptop / Mobile PWA', sub: 'ES256 DPoP Proof Key', hi: false },
          { arrow: 'HTTPS / WSS ⇄' },
          { role: 'KIVIO LINK', name: 'link.kivio-desktop.xyz', sub: 'Google / GitHub OAuth', hi: true },
          { arrow: '⇐ Outbound Mux Tunnel' },
          { role: 'HOST OWNER', name: 'Workstation · kivio up', sub: 'Ed25519 Host Minting', hi: false }
        ],
        packet: 'TunnelFrame Binary v1 · RFC 9449 DPoP (ath + htu bound) · XXXX-XXXX Device Code',
        title: 'Outbound Multiplexed Reverse Tunnel with Hardware-Style Key Binding',
        desc: 'Your host dials an outbound binary v1 TunnelFrame connection to link.kivio-desktop.xyz. Clients sign per-request RFC 9449 ES256 DPoP proofs with non-extractable P-256 keys, verified end-to-end by your host’s Ed25519 identity.',
        bullets: [
          'Sign in via Google or GitHub OAuth Device Flow — zero self-hosted password database',
          'Optional 8-character (XXXX-XXXX) per-device approval gate and instant thumbprint revocation',
          'Built-in authenticated preview tunnel for inspecting remote localhost dev servers'
        ]
      }
    },
    {
      id: 'lan-hotswitch',
      step: 'MODE 02 · ~2 MS SILENT UPGRADE',
      zh: {
        tab: '局域网 / Tailscale 自动无感热切',
        nodes: [
          { role: 'CLIENT', name: 'MacBook (刚回到办公室)', sub: '500ms Head-Start 竞速', hi: true },
          { arrow: '⚡ ~1.2 ms 千兆直连 ⇄' },
          { role: 'DIRECT ROUTE', name: 'LAN / Tailscale IP', sub: '后台 60s 探针自动升级', hi: true },
          { arrow: '(热备回退)' },
          { role: 'STANDBY', name: 'Kivio Link 隧道', sub: '零断流平滑交接', hi: false }
        ],
        packet: '500ms LAN Head-Start Race · 60s Background Upgrade Probe · WS Ack Window Continuity',
        title: '在外走 Kivio Link 穿透，回家自动无感升级为千兆局域网直连',
        desc: 'EnvironmentSupervisor 同时维护学习到的局域网 / Tailnet 直连路由与 Kivio Link 路由：在外网超过 500ms 未命中直连即刻切入云端中继；回到同一局域网后后台探针自动完成新会话预热并平滑热切，正在生成的流式回复一字不丢。',
        bullets: [
          '支持一键 Pair Directly 将已发现的局域网地址持久化为直连信任凭据',
          '带序号与 revision 的聊天协议流（wsAckWindow）保证线路切换零重放、零断片',
          '时钟偏移自校准（clock_skew offset）防止跨时区或休眠唤醒误报鉴权失败'
        ]
      },
      en: {
        tab: 'Automatic LAN / Tailnet Hot-Switch',
        nodes: [
          { role: 'CLIENT', name: 'MacBook (Back on Wi-Fi)', sub: '500ms Head-Start Race', hi: true },
          { arrow: '⚡ ~1.2 ms Direct LAN ⇄' },
          { role: 'DIRECT ROUTE', name: 'LAN / Tailscale IP', sub: '60s Background Upgrade', hi: true },
          { arrow: '(Warm Standby)' },
          { role: 'STANDBY', name: 'Kivio Link Relay', sub: 'Zero-Drop Stream Handoff', hi: false }
        ],
        packet: '500ms LAN Head-Start Race · 60s Background Upgrade Probe · WS Ack Window Continuity',
        title: 'Relay Anywhere, Seamless ~2 ms Gigabit LAN Direct When Back Home',
        desc: 'EnvironmentSupervisor races learned LAN/Tailscale direct routes with a 500ms head start before dialing Kivio Link, and automatically hot-upgrades active sessions back to direct LAN on its 60s background check without dropping live token streams.',
        bullets: [
          'One-click "Pair directly" promotes relay-learned LAN endpoints into direct DPoP credentials',
          'Versioned chat-protocol sequence & revision ack windows guarantee zero lost deltas on switch',
          'Automatic server clock-skew offset calibration prevents false DPoP expiry after sleep/wake'
        ]
      }
    },
    {
      id: 'handoff-git',
      step: 'MODE 03 · HOST OWNERSHIP & HANDOFF',
      zh: {
        tab: '锁屏续航与脏工作区跨机接力',
        nodes: [
          { role: 'SOURCE HOST', name: '办公室台式机 (未提交修改)', sub: 'git bundle + 暂存区补丁', hi: false },
          { arrow: 'HandoffGit 迁移 ⇒' },
          { role: 'OWNERSHIP', name: 'server-owner.sqlite', sub: '单宿主唯一数据目录锁', hi: true },
          { arrow: '⇒ 原地续跑' },
          { role: 'TARGET HOST', name: '随身笔记本 / 云端主机', sub: '工作树 + 对话上下文完整落盘', hi: true }
        ],
        packet: 'server-owner.sqlite Exclusive Lease · Git Bundle + Staged/Unstaged Binary Diff Handoff',
        title: '手机锁屏后宿主继续执行；换机器时连同未提交脏工作区完整接力',
        desc: '对话的发送预留、工具循环与持久历史均归宿主所有：手机发完指令即可锁屏离线，Windows / Mac / Linux 宿主继续跑完编译与多代理委托。需要换机本地开发时，可将包含未提交工作区与暂存区的代码状态连同对话一键迁移至目标机器。',
        bullets: [
          'server-owner.sqlite 严格保证同一数据目录只由单一宿主写入，杜绝桌面与守护双写损坏',
          '跨宿主 Bot 指名委托：Windows 上的 Bot A 可授权委托 Mac 上的 Bot B 验证构建并异步回传',
          '桌面关闭窗口或最小化托盘时自动维持待命执行能力，无缝承接远端 RPC'
        ]
      },
      en: {
        tab: 'Lock-Screen Continuity & Dirty-Git Handoff',
        nodes: [
          { role: 'SOURCE HOST', name: 'Office Rig (Dirty Tree)', sub: 'git bundle + index patch', hi: false },
          { arrow: 'HandoffGit Relay ⇒' },
          { role: 'OWNERSHIP', name: 'server-owner.sqlite', sub: 'Exclusive Data-Dir Lease', hi: true },
          { arrow: '⇒ Resume Turn' },
          { role: 'TARGET HOST', name: 'Travel Laptop / Linux Host', sub: 'Worktree + Thread Restored', hi: true }
        ],
        packet: 'server-owner.sqlite Exclusive Lease · Git Bundle + Staged/Unstaged Binary Diff Handoff',
        title: 'Phone Locks, Host Keeps Running — Plus Dirty-Worktree Cross-Machine Handoff',
        desc: 'Turns, tool loops, and history belong to the owning host: dispatch a build from your phone, lock the screen, and the host finishes uninterrupted. Switching machines? Relay your conversation alongside uncommitted working-tree and staged Git changes.',
        bullets: [
          'server-owner.sqlite prevents split-brain writes between desktop GUI and headless kivio up',
          'Cross-host Bot delegation: Bot A on Windows can ask Bot B on macOS to verify a native build',
          'Preserves unsent local composer drafts safely across transient network switches'
        ]
      }
    }
  ];

  /* ---------------- State ---------------- */
  let state = {
    lang: document.documentElement.getAttribute('data-lang') === 'en' ? 'en' : 'zh',
    theme: document.documentElement.getAttribute('data-theme') === 'dark' ? 'dark' : 'light',
    stageIdx: 0,
    agentIdx: 0,
    scenarioIdx: 0,
    benchIdx: 0,
    botFileIdx: 0,
    topoIdx: 0
  };

  /* ---------------- OS Detection ---------------- */
  function detectVisitorOS() {
    const ua = (navigator.userAgent || '') + ' ' + (navigator.platform || '');
    if (/Win/i.test(ua)) return 'win';
    if (/Mac/i.test(ua) && !/iPhone|iPad/i.test(ua)) return 'mac';
    return 'other';
  }

  function updateOsAwareUI() {
    const os = detectVisitorOS();
    const dict = I18N[state.lang];
    const labelEl = document.getElementById('osDownloadLabel');
    const macCard = document.getElementById('dlCardMac');
    const winCard = document.getElementById('dlCardWin');
    if (labelEl) {
      labelEl.textContent = os === 'mac' ? dict['hero.dlMac'] : os === 'win' ? dict['hero.dlWin'] : dict['hero.dlDefault'];
    }
    if (macCard && winCard) {
      macCard.classList.toggle('recommended', os === 'mac');
      winCard.classList.toggle('recommended', os === 'win');
    }
  }

  /* ---------------- Renderers ---------------- */
  function renderStage() {
    const tabList = document.getElementById('stageTabList');
    if (!tabList) return;
    tabList.innerHTML = '';
    STAGE_TABS.forEach((item, idx) => {
      const copy = item[state.lang];
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'tab';
      btn.className = 'stage-tab' + (idx === state.stageIdx ? ' active' : '');
      btn.setAttribute('aria-selected', idx === state.stageIdx ? 'true' : 'false');
      btn.innerHTML = '<span class="tab-num">0' + (idx + 1) + '</span><span>' + copy.tab + '</span>';
      btn.addEventListener('click', () => {
        state.stageIdx = idx;
        renderStage();
      });
      tabList.appendChild(btn);
    });

    const active = STAGE_TABS[state.stageIdx];
    const copy = active[state.lang];
    const img = document.getElementById('stageImage');
    if (img && img.getAttribute('src') !== active.img) {
      img.setAttribute('src', active.img);
      img.setAttribute('alt', copy.tab);
    }
    document.getElementById('stageBreadcrumb').textContent = copy.crumb;
    document.getElementById('stageBadge').textContent = active.badge;
    document.getElementById('stageCaption').innerHTML = copy.caption;
    document.getElementById('stageChips').innerHTML = copy.chips
      .map(c => '<span class="chip">' + c + '</span>')
      .join('');
  }

  function renderAgentDock() {
    const grid = document.getElementById('agentDockGrid');
    const bar = document.getElementById('agentInspectorBar');
    if (!grid || !bar) return;

    grid.innerHTML = '';
    AGENTS.forEach((ag, idx) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'option';
      btn.setAttribute('aria-selected', idx === state.agentIdx ? 'true' : 'false');
      btn.className = 'agent-pill-btn' + (idx === state.agentIdx ? ' active' : '');
      btn.innerHTML =
        '<span class="agent-icon-box"><img src="' + ag.icon + '" alt="" class="' + (ag.invert ? 'icon-invert' : '') + '" loading="lazy" /></span>' +
        '<span class="agent-meta"><span class="name">' + ag.name + '</span><span class="proto">' + ag.proto + '</span></span>';
      btn.addEventListener('click', () => {
        state.agentIdx = idx;
        renderAgentDock();
      });
      grid.appendChild(btn);
    });

    const cur = AGENTS[state.agentIdx];
    bar.innerHTML =
      '<div class="detail"><strong>' + cur.name + '</strong> — ' + cur[state.lang] + '</div>' +
      '<span class="version-pill">' + cur.proto + '</span>';
  }

  function renderCliScenarios() {
    const list = document.getElementById('cliScenarioList');
    const body = document.getElementById('simConsoleBody');
    if (!list || !body) return;

    list.innerHTML = '';
    CLI_SCENARIOS.forEach((sc, idx) => {
      const copy = sc[state.lang];
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'tab';
      btn.setAttribute('aria-selected', idx === state.scenarioIdx ? 'true' : 'false');
      btn.className = 'scenario-card' + (idx === state.scenarioIdx ? ' active' : '');
      btn.innerHTML =
        '<div class="sc-head"><span class="sc-tag">' + sc.tag + '</span><span class="mono" style="font-size:11px;color:var(--ink-tertiary)">0' + (idx + 1) + '</span></div>' +
        '<h3>' + copy.title + '</h3>' +
        '<p>' + copy.desc + '</p>';
      btn.addEventListener('click', () => {
        state.scenarioIdx = idx;
        renderCliScenarios();
      });
      list.appendChild(btn);
    });

    const active = CLI_SCENARIOS[state.scenarioIdx];
    document.getElementById('simConsoleTitle').textContent = active.consoleTitle;
    body.innerHTML = active[state.lang].lines
      .map((line, i) =>
        '<div class="trace-line" style="animation-delay:' + (i * 55) + 'ms">' +
          '<span class="trace-badge ' + line.cls + '">' + line.badge + '</span>' +
          '<span class="trace-text">' + line.html + '</span>' +
        '</div>'
      )
      .join('');
  }

  function renderBenchmarks() {
    const tabs = document.getElementById('benchTabList');
    const bars = document.getElementById('benchBars');
    if (!tabs || !bars) return;

    tabs.innerHTML = '';
    BENCHMARKS.forEach((b, idx) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'tab';
      btn.setAttribute('aria-selected', idx === state.benchIdx ? 'true' : 'false');
      btn.className = 'seg-btn' + (idx === state.benchIdx ? ' active' : '');
      btn.textContent = b[state.lang].tab;
      btn.addEventListener('click', () => {
        state.benchIdx = idx;
        renderBenchmarks();
      });
      tabs.appendChild(btn);
    });

    const cur = BENCHMARKS[state.benchIdx][state.lang];
    document.getElementById('benchHeadline').textContent = cur.headline;
    document.getElementById('benchMultiplier').textContent = cur.multiplier;
    bars.innerHTML = cur.rows
      .map(r =>
        '<div class="bench-row' + (r.kivio ? ' is-kivio' : '') + '">' +
          '<div class="bench-row-top">' +
            '<span class="bench-label">' + r.label + '</span>' +
            '<span class="bench-val tabular">' + r.val + '</span>' +
          '</div>' +
          '<div class="bench-track"><div class="bench-fill" style="width:' + r.pct + '%"></div></div>' +
        '</div>'
      )
      .join('');
  }

  function renderBotsAndIm() {
    const tabs = document.getElementById('botFileTabs');
    const content = document.getElementById('botFileContent');
    const foot = document.getElementById('botFileFooter');
    const imGrid = document.getElementById('imGrid');
    if (!tabs || !content || !foot || !imGrid) return;

    tabs.innerHTML = '';
    BOT_FILES.forEach((f, idx) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'tab';
      btn.setAttribute('aria-selected', idx === state.botFileIdx ? 'true' : 'false');
      btn.className = 'bot-file-tab' + (idx === state.botFileIdx ? ' active' : '');
      btn.textContent = f.label;
      btn.addEventListener('click', () => {
        state.botFileIdx = idx;
        renderBotsAndIm();
      });
      tabs.appendChild(btn);
    });

    const active = BOT_FILES[state.botFileIdx][state.lang];
    content.textContent = active.code;
    foot.textContent = active.foot;

    imGrid.innerHTML = IM_CHANNELS
      .map(ch =>
        '<div class="im-badge">' +
          '<span class="im-name">' + ch[state.lang] + '</span>' +
          '<span class="im-proto">' + ch.proto + '</span>' +
        '</div>'
      )
      .join('');
  }

  function renderTopologies() {
    const tabs = document.getElementById('topoTabs');
    const nodes = document.getElementById('topoNodes');
    if (!tabs || !nodes) return;

    tabs.innerHTML = '';
    TOPOLOGIES.forEach((t, idx) => {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'tab';
      btn.setAttribute('aria-selected', idx === state.topoIdx ? 'true' : 'false');
      btn.className = 'topo-tab' + (idx === state.topoIdx ? ' active' : '');
      btn.innerHTML = '<span class="t-step">' + t.step + '</span><span class="t-title">' + t[state.lang].tab + '</span>';
      btn.addEventListener('click', () => {
        state.topoIdx = idx;
        renderTopologies();
      });
      tabs.appendChild(btn);
    });

    const cur = TOPOLOGIES[state.topoIdx][state.lang];
    nodes.innerHTML = cur.nodes
      .map(n => {
        if (n.arrow) return '<div class="topo-arrow">' + n.arrow + '</div>';
        return (
          '<div class="topo-node' + (n.hi ? ' highlight' : '') + '">' +
            '<div class="n-role">' + n.role + '</div>' +
            '<div class="n-name">' + n.name + '</div>' +
            '<div class="n-sub">' + n.sub + '</div>' +
          '</div>'
        );
      })
      .join('');

    document.getElementById('topoPacketBar').innerHTML =
      '<span>' + cur.packet + '</span><span style="color:var(--emerald)">● VERIFIED</span>';
    document.getElementById('topoDetailTitle').textContent = cur.title;
    document.getElementById('topoDetailDesc').textContent = cur.desc;
    document.getElementById('topoDetailList').innerHTML = cur.bullets
      .map(b => '<li><span>' + b + '</span></li>')
      .join('');
  }

  /* ---------------- Theme & Language Sync ---------------- */
  function applyTheme(nextTheme) {
    state.theme = nextTheme === 'dark' ? 'dark' : 'light';
    document.documentElement.classList.add('theme-switching');
    document.documentElement.setAttribute('data-theme', state.theme);
    const slot = document.getElementById('themeIconSlot');
    if (slot) slot.innerHTML = state.theme === 'dark' ? SUN_SVG : MOON_SVG;
    void document.documentElement.offsetHeight;
    document.documentElement.classList.remove('theme-switching');
  }

  function applyLang(nextLang) {
    state.lang = nextLang === 'en' ? 'en' : 'zh';
    const dict = I18N[state.lang];
    document.documentElement.setAttribute('data-lang', state.lang);
    document.documentElement.lang = state.lang === 'zh' ? 'zh-CN' : 'en';
    document.title = dict['meta.title'];

    document.querySelectorAll('[data-i18n]').forEach(el => {
      const key = el.getAttribute('data-i18n');
      if (dict[key] !== undefined) el.textContent = dict[key];
    });
    document.querySelectorAll('[data-i18n-html]').forEach(el => {
      const key = el.getAttribute('data-i18n-html');
      if (dict[key] !== undefined) el.innerHTML = dict[key];
    });

    const langBtn = document.getElementById('langToggleBtn');
    if (langBtn) langBtn.textContent = state.lang === 'zh' ? 'EN' : '中文';

    updateOsAwareUI();
    renderStage();
    renderAgentDock();
    renderCliScenarios();
    renderBenchmarks();
    renderBotsAndIm();
    renderTopologies();
  }

  /* ---------------- Copy & Modal Wiring ---------------- */
  function wireInteractions() {
    document.getElementById('themeToggleBtn')?.addEventListener('click', () => {
      const next = state.theme === 'dark' ? 'light' : 'dark';
      try { localStorage.setItem('kivio-theme', next); } catch (_) {}
      applyTheme(next);
    });

    document.getElementById('langToggleBtn')?.addEventListener('click', () => {
      const next = state.lang === 'zh' ? 'en' : 'zh';
      try { localStorage.setItem('kivio-lang', next); } catch (_) {}
      applyLang(next);
    });

    const menuBtn = document.getElementById('mobileMenuBtn');
    const drawer = document.getElementById('mobileDrawer');
    if (menuBtn && drawer) {
      menuBtn.addEventListener('click', () => {
        const open = drawer.classList.toggle('open');
        menuBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
      });
      drawer.querySelectorAll('a').forEach(a => {
        a.addEventListener('click', () => {
          drawer.classList.remove('open');
          menuBtn.setAttribute('aria-expanded', 'false');
        });
      });
    }

    document.querySelectorAll('[data-copy]').forEach(btn => {
      btn.addEventListener('click', async () => {
        const text = btn.getAttribute('data-copy') || '';
        try {
          await navigator.clipboard.writeText(text);
        } catch (_) {
          const ta = document.createElement('textarea');
          ta.value = text;
          document.body.appendChild(ta);
          ta.select();
          document.execCommand('copy');
          ta.remove();
        }
        const label = btn.hasAttribute('data-copy-label') ? btn : btn.querySelector('[data-copy-label]');
        const origKey = label?.getAttribute('data-i18n') || 'common.copy';
        btn.classList.add('copied');
        if (label) label.textContent = I18N[state.lang]['common.copied'];
        setTimeout(() => {
          btn.classList.remove('copied');
          if (label) label.textContent = I18N[state.lang][origKey];
        }, 1600);
      });
    });

    const qrBackdrop = document.getElementById('qrModalBackdrop');
    document.getElementById('openQrModalBtn')?.addEventListener('click', () => {
      qrBackdrop?.classList.add('open');
    });
    document.getElementById('closeQrModalBtn')?.addEventListener('click', () => {
      qrBackdrop?.classList.remove('open');
    });
    qrBackdrop?.addEventListener('click', ev => {
      if (ev.target === qrBackdrop) qrBackdrop.classList.remove('open');
    });
    document.addEventListener('keydown', ev => {
      if (ev.key === 'Escape' && qrBackdrop?.classList.contains('open')) {
        qrBackdrop.classList.remove('open');
      }
    });
  }

  /* ---------------- Boot ---------------- */
  STAGE_TABS.forEach(t => { const pre = new Image(); pre.src = t.img; });
  applyTheme(state.theme);
  applyLang(state.lang);
  wireInteractions();
})();
