import { createElement, type ReactNode } from 'react'
import type { Lang } from '../../components/i18n'
import type { SettingsTab } from '../../settings/public/tabs'
import {
  AutomationStageVisual,
  BotsPileVisual,
  EcosystemDualStageVisual,
  RealWindowStageVisual,
} from './PreviewVisuals'

export type LocalizedText = string | { zh: string; en: string }

export function pickLocalizedText(value: LocalizedText, lang: Lang): string {
  if (typeof value === 'string') return value
  return lang === 'zh' ? value.zh : value.en
}

export type ReleaseHighlightAction =
  | { kind: 'dismiss' }
  | { kind: 'route'; hash: string }
  | { kind: 'settings'; tab: SettingsTab }
  | { kind: 'external'; url: string }

export type ReleaseHighlightVisual =
  | {
      kind: 'image'
      src: string
      alt?: LocalizedText
    }
  | {
      kind: 'custom'
      render: (lang: Lang) => ReactNode
    }

export interface ReleaseHighlightFeatureItem {
  title: LocalizedText
  desc: LocalizedText
}

export interface ReleaseHighlightSlide {
  /** 顶部小分类标签 */
  eyebrow?: LocalizedText
  /** 主标题 */
  title: LocalizedText
  /** 一句话精炼简介 */
  paragraphs: LocalizedText[]
  /** 抓重点的结构化功能清单（短标题 + 一行直白说明） */
  features?: ReleaseHighlightFeatureItem[]
  /** 兼容纯文本要点 */
  bullets?: LocalizedText[]
  /** 左侧主视觉舞台 */
  visual: ReleaseHighlightVisual
  /** 主按钮文案与点击动作（多页时非末页若省略 action 则默认切到下一页） */
  primaryCta?: {
    label: LocalizedText
    action?: ReleaseHighlightAction
  }
  /** 可选次按钮文案（点击关闭弹窗并记为已读） */
  secondaryLabel?: LocalizedText
}

export interface ReleaseHighlightEntry {
  id: string
  version: string | readonly string[]
  slides: ReleaseHighlightSlide[]
}

const FLAGSHIP_POST_4_0_6_HIGHLIGHT: ReleaseHighlightEntry = {
  id: 'release-post-4.0.6-flagship',
  version: ['4.0.7', '4.0.8', '4.0.9', '4.1.'],
  slides: [
    {
      eyebrow: { zh: '数字员工 · Bots', en: 'Digital Teammates · Bots' },
      title: {
        zh: '你的专属 AI 数字员工',
        en: 'Your dedicated AI teammates',
      },
      paragraphs: [
        {
          zh: '独立家目录、长期记忆与事项看板，全天候替你盯进度、跑任务。',
          en: 'Isolated home folders, guarded memory, and item boards that keep work moving.',
        },
      ],
      features: [
        {
          title: { zh: '独立记忆与人设', en: 'Persistent Soul & Memory' },
          desc: { zh: '专属 SOUL.md 与记忆守卫，内置 20 款形象模板', en: 'Guarded MEMORY.md with 20 mascots and 7 starter templates' },
        },
        {
          title: { zh: '事项看板自动闭环', en: 'Self-Driving Item Board' },
          desc: { zh: '集中追踪待办事项，定时任务跑完自动唤醒跟进', en: 'Tracks tasks and auto-wakes when schedules finish' },
        },
        {
          title: { zh: '多员工私聊交接', en: 'Peer-to-Peer Handoffs' },
          desc: { zh: '员工间可直接私信委派，内置模型与本机 CLI 随时切换', en: 'Direct Bot DMs across built-in runtime or any local CLI' },
        },
      ],
      visual: {
        kind: 'custom',
        render: (lang) => createElement(BotsPileVisual, { lang }),
      },
      primaryCta: {
        label: { zh: '下一步', en: 'Next' },
      },
      secondaryLabel: { zh: '跳过', en: 'Skip' },
    },
    {
      eyebrow: { zh: '可视化编排 · Automations', en: 'Visual Workflows · Automations' },
      title: {
        zh: '自动化串联 Bot 与多类节点',
        en: 'Orchestrate Bots & nodes in visual flows',
      },
      paragraphs: [
        {
          zh: '把数字员工、AI Agent、条件分支与脚本请求连成全自动流水线，玩法上限拉满。',
          en: 'Chain Digital Teammates, AI Agents, branches, CLI scripts, and webhooks on one canvas.',
        },
      ],
      features: [
        {
          title: { zh: '数字员工直接入图', en: 'First-Class Bot Nodes' },
          desc: { zh: '支持 Bot 流程内接力执行或自动发起新话题移交跟进', en: 'Run Bots inline or hand off results into dedicated topics' },
        },
        {
          title: { zh: '插件式 Agent 能力槽', en: 'Modular Agent Slots' },
          desc: { zh: '按需挂载专属模型/Bot 运行时、上下文、工具与多项 Skill', en: 'Plug in custom runtimes, context, tools, and multiple Skills' },
        },
        {
          title: { zh: '多触发器与条件路由', en: 'Triggers & Smart Branching' },
          desc: { zh: '支持定时、快捷键与手动触发，配合条件判断连接 HTTP 与命令', en: 'Combine schedules or hotkeys with If/Switch, HTTP, and shell' },
        },
      ],
      visual: {
        kind: 'custom',
        render: (lang) => createElement(AutomationStageVisual, { lang }),
      },
      primaryCta: {
        label: { zh: '下一步', en: 'Next' },
      },
    },
    {
      eyebrow: { zh: '任务与工作区', en: 'Tasks & Workspace' },
      title: {
        zh: '多分支工作区全局看板',
        en: 'Unified Git worktree board',
      },
      paragraphs: [
        {
          zh: '自动扫描项目主目录与附加 Git 工作树，多条分支进度一眼看清。',
          en: 'Automatically discovers project roots and linked Git worktrees in one board.',
        },
      ],
      features: [
        {
          title: { zh: 'Git 状态实时感知', en: 'Live Git Telemetry' },
          desc: { zh: '自动汇总分支、未提交改动、冲突文件与远端同步状态', en: 'Displays branches, dirty files, conflicts, and upstream sync' },
        },
        {
          title: { zh: '状态分栏拖拽流转', en: 'Drag-and-Drop Lanes' },
          desc: { zh: '自由调整列宽、置顶关键工作区，配置跨重启持久保留', en: 'Resizable status columns and pinned dropzones persisted on disk' },
        },
        {
          title: { zh: '就地新建分支与对话', en: 'One-Click Worktrees' },
          desc: { zh: '在任意状态列直接切出独立工作树并拉起关联 Agent', en: 'Spin up a new worktree and Agent session inside any lane' },
        },
      ],
      visual: {
        kind: 'custom',
        render: (lang) =>
          createElement(RealWindowStageVisual, {
            lang,
            statKicker: { zh: '工作区', en: 'Workspaces' },
            statNumber: '4',
            statCaption: { zh: '状态分栏并行', en: 'Parallel status lanes' },
            screenshotSrc: '/release-highlights/real-workspace-board.png',
            altText: 'Kivio 工作区板',
            pillText: {
              zh: '自动发现 Git 工作树 · 拖拽流转 · 按列新建分支与对话',
              en: 'Git worktrees · Drag-and-drop lanes · Instant branch chats',
            },
          }),
      },
      primaryCta: {
        label: { zh: '下一步', en: 'Next' },
      },
    },
    {
      eyebrow: { zh: '生态与检索升级', en: 'Plugins & Search' },
      title: {
        zh: '官方插件库与全局多词秒搜',
        en: 'Official plugins, MCP Apps & instant search',
      },
      paragraphs: [
        {
          zh: '24 款官方插件即装即用，配合内嵌交互页面与重构级全文检索。',
          en: '24 turnkey official plugins, inline interactive MCP Apps, and multi-term search.',
        },
      ],
      features: [
        {
          title: { zh: '官方插件一键配齐', en: '24 Official Plugins' },
          desc: { zh: '飞书、企微、GitHub、Linear 等自动配齐 CLI 与 MCP', en: 'Auto-installs CLIs, Skills, MCP endpoints, and OAuth' },
        },
        {
          title: { zh: 'MCP Apps 与实时页面', en: 'Inline MCP Apps' },
          desc: { zh: '对话内直接操作交互应用、回传追问并实时预览页面', en: 'Interactive timeline apps with prompt callbacks and live HTML' },
        },
        {
          title: { zh: '多词全文秒搜与 /goal', en: 'Multi-Term Search & /goal' },
          desc: { zh: '空格多词高亮秒搜、@员工速筛，原生接入 Codex /goal', en: 'Highlighted multi-word search, @Bot filters, and Codex /goal' },
        },
      ],
      visual: {
        kind: 'custom',
        render: (lang) => createElement(EcosystemDualStageVisual, { lang }),
      },
      primaryCta: {
        label: { zh: '开始使用', en: 'Get Started' },
        action: { kind: 'dismiss' },
      },
    },
  ],
}

/**
 * 正式版「重大更新弹窗」配置清单。
 * 发版前须按 `AGENTS.md` 与 `docs/RELEASE_PACKAGING.md` 先向用户确认本次版本是否制作弹窗。
 */
export const RELEASE_HIGHLIGHTS: ReleaseHighlightEntry[] = [
  FLAGSHIP_POST_4_0_6_HIGHLIGHT,
]

export function matchesReleaseHighlightVersion(
  appVersion: string,
  pattern: string | readonly string[],
): boolean {
  if (Array.isArray(pattern)) {
    return pattern.some((item) => matchesSingleVersionPattern(appVersion, item))
  }
  return matchesSingleVersionPattern(appVersion, pattern as string)
}

function matchesSingleVersionPattern(appVersion: string, pattern: string): boolean {
  const normalizedApp = appVersion.trim().replace(/^v/i, '')
  const normalizedPattern = pattern.trim().replace(/^v/i, '')
  if (!normalizedApp || !normalizedPattern) return false
  if (normalizedPattern.endsWith('.x') || normalizedPattern.endsWith('.*')) {
    const prefix = normalizedPattern.slice(0, -1)
    return normalizedApp.startsWith(prefix)
  }
  if (normalizedPattern.endsWith('.')) {
    return normalizedApp.startsWith(normalizedPattern)
  }
  return normalizedApp === normalizedPattern
}

export function findReleaseHighlightForVersion(
  appVersion: string,
  entries: readonly ReleaseHighlightEntry[] = RELEASE_HIGHLIGHTS,
): ReleaseHighlightEntry | null {
  if (!appVersion.trim()) return null
  for (const entry of entries) {
    if (entry.slides.length > 0 && matchesReleaseHighlightVersion(appVersion, entry.version)) {
      return entry
    }
  }
  return null
}

export function findPendingReleaseHighlight(
  appVersion: string,
  seenIds: readonly string[] | undefined,
  entries: readonly ReleaseHighlightEntry[] = RELEASE_HIGHLIGHTS,
): ReleaseHighlightEntry | null {
  const seen = new Set((seenIds ?? []).map((id) => id.trim()).filter(Boolean))
  for (const entry of entries) {
    if (entry.slides.length === 0) continue
    if (seen.has(entry.id.trim())) continue
    if (matchesReleaseHighlightVersion(appVersion, entry.version)) {
      return entry
    }
  }
  return null
}

export const PREVIEW_RELEASE_HIGHLIGHT: ReleaseHighlightEntry = FLAGSHIP_POST_4_0_6_HIGHLIGHT
