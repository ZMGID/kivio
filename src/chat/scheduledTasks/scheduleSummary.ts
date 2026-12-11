import type {
  ScheduleRule,
  ScheduledTaskPrecheck,
  ScheduledTaskRun,
  ScheduledTaskRunStatus,
  ScheduledTaskSkipKind,
} from '../../api/scheduledTaskContracts'
import { concreteCliModelId } from '../../api/cliModelId'
import type { I18n, Lang } from '../../components/i18n'
import { normalizeAgentRuntime } from '../api'
import type { Conversation } from '../types'

export interface ScheduledTaskTemplate {
  id: string
  category: string
  name: string
  prompt: string
  badge: string
  schedule: ScheduleRule
  missedRunGraceMinutes?: number
  precheck?: ScheduledTaskPrecheck | null
}

/** In-memory cache of webhook URLs issued during this window session (cleared on revoke/revision change). */
const issuedWebhookUrls = new Map<string, { revision: number | undefined; url: string }>()

export function rememberWebhookUrl(taskId: string, revision: number | undefined, url: string) {
  issuedWebhookUrls.set(taskId, { revision, url })
}

export function getRememberedWebhookUrl(taskId: string, revision: number | undefined): string | null {
  const entry = issuedWebhookUrls.get(taskId)
  if (!entry || entry.revision !== revision) return null
  return entry.url
}

export function clearRememberedWebhookUrl(taskId: string) {
  issuedWebhookUrls.delete(taskId)
}

export const GRACE_MINUTE_OPTIONS = [0, 5, 30, 60, 180, 720, 1440, 2880] as const
export const PRECHECK_TIMEOUT_OPTIONS = [30, 60, 120, 300, 600] as const
export const FILE_WATCH_DEBOUNCE_OPTIONS = [2, 3, 5, 10, 30, 60] as const

export function isEventDrivenSchedule(schedule: ScheduleRule): boolean {
  return schedule.kind === 'webhook' || schedule.kind === 'fileWatch'
}

export function runTriggerLabel(
  trigger: ScheduledTaskRun['trigger'],
  t: I18n,
): string {
  switch (trigger) {
    case 'webhook': return 'Webhook'
    case 'fileWatch': return t.chatSchedulesTriggerFileWatch
    case 'manual': return t.chatSchedulesTriggerManual
    case 'schedule': return t.chatSchedulesTriggerSchedule
  }
}

export function formatGraceMinutes(minutes: number | undefined, t: I18n, lang: Lang): string {
  const value = minutes ?? 5
  if (value <= 0) return t.chatSchedulesGraceNone
  if (value < 60) return lang === 'zh' ? `${value} 分钟` : `${value} min`
  const hours = value / 60
  if (Number.isInteger(hours)) {
    return lang === 'zh' ? `${hours} 小时` : `${hours} ${hours === 1 ? 'hour' : 'hours'}`
  }
  return lang === 'zh' ? `${value} 分钟` : `${value} min`
}

export function formatPrecheckTimeout(seconds: number, lang: Lang): string {
  if (seconds < 60) return lang === 'zh' ? `${seconds} 秒` : `${seconds} sec`
  const minutes = Math.round(seconds / 60)
  return lang === 'zh' ? `${minutes} 分钟` : `${minutes} min`
}

export function formatCountdownUntil(
  nextRunAt: number | null | undefined,
  lang: Lang,
  nowSec = Math.floor(Date.now() / 1000),
): string | null {
  if (nextRunAt === null || nextRunAt === undefined) return null
  const diff = nextRunAt - nowSec
  if (diff < 60) return lang === 'zh' ? '即将触发' : '<1m'
  const totalMins = Math.floor(diff / 60)
  if (totalMins < 60) {
    return lang === 'zh' ? `${totalMins} 分钟后` : `in ${totalMins}m`
  }
  if (totalMins < 1440) {
    const hours = Math.floor(totalMins / 60)
    const mins = totalMins % 60
    if (mins === 0) return lang === 'zh' ? `${hours} 小时后` : `in ${hours}h`
    return lang === 'zh' ? `${hours} 小时 ${mins} 分后` : `in ${hours}h ${mins}m`
  }
  const days = Math.floor(totalMins / 1440)
  const remHours = Math.floor((totalMins % 1440) / 60)
  if (remHours === 0) return lang === 'zh' ? `${days} 天后` : `in ${days}d`
  return lang === 'zh' ? `${days} 天 ${remHours} 小时后` : `in ${days}d ${remHours}h`
}

export function formatRelativeScheduleTime(at: number | null | undefined, lang: Lang, nowSec = Math.floor(Date.now() / 1000)): string {
  if (at === null || at === undefined) return '—'
  const diff = at - nowSec
  const abs = Math.abs(diff)
  const past = diff <= 0
  if (abs < 45) return lang === 'zh' ? (past ? '刚刚' : '即将执行') : (past ? 'Just now' : 'In <1m')
  const mins = Math.round(abs / 60)
  if (mins < 60) return lang === 'zh' ? (past ? `${mins} 分钟前` : `${mins} 分钟后`) : (past ? `${mins}m ago` : `in ${mins}m`)
  const hours = Math.round(abs / 3600)
  if (hours < 48) return lang === 'zh' ? (past ? `${hours} 小时前` : `${hours} 小时后`) : (past ? `${hours}h ago` : `in ${hours}h`)
  const days = Math.round(abs / 86400)
  return lang === 'zh' ? (past ? `${days} 天前` : `${days} 天后`) : (past ? `${days}d ago` : `in ${days}d`)
}

export function runListedAt(run: ScheduledTaskRun): number {
  const base = run.startedAt ?? run.scheduledAt ?? run.createdAt
  if ((run.occurrenceCount ?? 1) > 1 && run.lastOccurrenceAt && run.lastOccurrenceAt > base) {
    return run.lastOccurrenceAt
  }
  return base
}

export function runStatusLabel(
  status: ScheduledTaskRunStatus,
  skipKind: ScheduledTaskSkipKind | null | undefined,
  t: I18n,
): string {
  if (status === 'skipped') {
    if (skipKind === 'precheck') return t.chatSchedulesPrecheckSkipped
    if (skipKind === 'filter') return t.chatSchedulesFilterSkipped
    if (skipKind === 'noChange') return t.chatSchedulesNoChangeSkipped
    if (skipKind === 'missed') return t.chatSchedulesMissedSkipped
    if (skipKind === 'cancelled') return t.chatSchedulesCancelledSkipped
    return t.chatSchedulesSkipped
  }
  const map: Record<ScheduledTaskRunStatus, string> = {
    queued: t.chatSchedulesQueued,
    running: t.chatSchedulesRunning,
    succeeded: t.chatSchedulesSucceeded,
    failed: t.chatSchedulesFailed,
    skipped: t.chatSchedulesSkipped,
    interrupted: t.chatSchedulesInterrupted,
  }
  return map[status]
}

export function runStatusTone(status: ScheduledTaskRunStatus): string {
  switch (status) {
    case 'queued': return 'is-queued'
    case 'running': return 'is-running'
    case 'succeeded': return 'is-succeeded'
    case 'failed': return 'is-failed'
    case 'skipped':
    case 'interrupted':
      return 'is-muted'
  }
}

export function formatTokensCompact(tokens: number | null | undefined): string {
  if (tokens === null || tokens === undefined || !Number.isFinite(tokens)) return '—'
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(2)}M`
  if (tokens >= 10_000) return `${(tokens / 1_000).toFixed(1)}K`
  return tokens.toLocaleString()
}

export function formatCostUsd(cost: number | null | undefined): string {
  if (cost === null || cost === undefined || !Number.isFinite(cost)) return '—'
  if (cost === 0) return '$0.00'
  if (cost < 0.001) return '<$0.001'
  if (cost < 0.1) return `$${cost.toFixed(4)}`
  return `$${cost.toFixed(2)}`
}

export function buildScheduledTaskTemplates(t: I18n, lang: Lang): ScheduledTaskTemplate[] {
  const zh = lang === 'zh'
  return [
    {
      id: 'news-daily',
      category: zh ? '资讯' : 'Briefing',
      name: t.chatSchedulesTemplateNewsName,
      prompt: t.chatSchedulesTemplateNews,
      badge: scheduleSummary({ kind: 'daily', hour: 9, minute: 0 }, t, lang),
      schedule: { kind: 'daily', hour: 9, minute: 0 },
      missedRunGraceMinutes: 180,
    },
    {
      id: 'repo-health-weekday',
      category: zh ? '研发巡检' : 'Repo health',
      name: zh ? '工作日仓库健康巡检' : 'Weekday repo audit',
      prompt: zh
        ? '检查当前项目仓库的健康状态：查看未提交改动、依赖更新、失败的测试或类型检查，以及潜在风险改动，按优先级给出简短结论和下一步建议。'
        : 'Review repository health: check failing tests, lint/typecheck status, dependency alerts, and risky open changes. Summarize actionable findings concisely.',
      badge: zh ? '工作日 09:00' : 'Weekdays 09:00',
      schedule: { kind: 'weekly', weekdays: [1, 2, 3, 4, 5], hour: 9, minute: 0 },
      missedRunGraceMinutes: 720,
    },
    {
      id: 'workday-report',
      category: zh ? '汇报' : 'Report',
      name: t.chatSchedulesTemplateReportName,
      prompt: t.chatSchedulesTemplateReport,
      badge: zh ? '工作日 18:00' : 'Weekdays 18:00',
      schedule: { kind: 'weekly', weekdays: [1, 2, 3, 4, 5], hour: 18, minute: 0 },
      missedRunGraceMinutes: 180,
    },
    {
      id: 'weekly-todos',
      category: zh ? '效率' : 'Planning',
      name: t.chatSchedulesTemplateWeekName,
      prompt: t.chatSchedulesTemplateWeek,
      badge: scheduleSummary({ kind: 'weekly', weekdays: [1], hour: 9, minute: 0 }, t, lang),
      schedule: { kind: 'weekly', weekdays: [1], hour: 9, minute: 0 },
      missedRunGraceMinutes: 720,
    },
    {
      id: 'release-prep-weekly',
      category: zh ? '发布准备' : 'Release prep',
      name: zh ? '每周发布风险检查' : 'Weekly release readiness',
      prompt: zh
        ? '整理本周项目的发布准备摘要：列出阻塞项、未验证的改动、缺失测试与文档缺口，最后给出是否建议发布的简短结论。'
        : 'Prepare a release readiness summary: list blockers, unmerged risky changes, validation gaps, and docs updates. End with a go/no-go recommendation.',
      badge: zh ? '每周四 14:00' : 'Thu 14:00',
      schedule: { kind: 'weekly', weekdays: [4], hour: 14, minute: 0 },
      missedRunGraceMinutes: 1440,
    },
    {
      id: 'inbox-file-watch',
      category: zh ? '事件直唤' : 'Event trigger',
      name: zh ? '收件箱新文件即时处理' : 'Inbox file arrival wakeup',
      prompt: zh
        ? '检测到监听目录有新文件或变更：{{files}}。请读取这些文件，提炼重点摘要或完成结构化整理后向我汇报。'
        : 'New or updated files detected: {{files}}. Inspect them and deliver a structured summary or processed output.',
      badge: zh ? '文件变更 · 零轮询' : 'File change · Zero polling',
      schedule: { kind: 'fileWatch', path: 'inbox', patterns: ['*.pdf', '*.csv', '*.xlsx', '*.md'], debounceSeconds: 3, recursive: true },
    },
    {
      id: 'filtered-webhook-wakeup',
      category: zh ? '事件直唤' : 'Event trigger',
      name: zh ? 'Webhook 事件过滤直唤' : 'Filtered webhook wakeup',
      prompt: zh
        ? '收到外部事件通知（动作：{{body.action}}）：\n{{body}}\n请分析本次变更的关键影响并给出处理建议。'
        : 'Received external event (action: {{body.action}}):\n{{body}}\nAnalyze the impact and suggest next actions.',
      badge: zh ? 'Webhook · 前置过滤' : 'Webhook · Filtered',
      schedule: {
        kind: 'webhook',
        filters: [{ source: 'body.action', op: 'equals', value: 'opened' }],
      },
    },
    {
      id: 'hourly-git-watch',
      category: zh ? '带预检巡检' : 'Gated check',
      name: zh ? '有改动时自动代码审查' : 'Change-gated code review',
      prompt: zh
        ? '审查当前工作区尚未提交的改动，重点指出正确性风险、边界遗漏和缺少测试的地方，给出简短可执行的修复建议。'
        : 'Review uncommitted changes in the workspace. Focus on correctness risks, edge cases, and missing tests with concise fixes.',
      badge: zh ? '每 60 分钟 · 预检' : 'Every 60m · Precheck',
      schedule: { kind: 'interval', minutes: 60 },
      missedRunGraceMinutes: 30,
      precheck: { command: 'test -n "$(git status --porcelain)"', timeoutSeconds: 30 },
    },
  ]
}

export function scheduledConversationCli(conversation: Pick<Conversation, 'agent_runtime' | 'agentRuntime'>): string {
  const runtime = normalizeAgentRuntime(conversation)
  if (runtime.kind !== 'external' || !runtime.externalAgentId) return ''
  const model = concreteCliModelId(runtime.externalModel)
  return model ? `${runtime.externalAgentId} · ${model}` : runtime.externalAgentId
}

export function weekdayLabels(t: I18n): string[] {
  return [t.chatSchedulesSunday, t.chatSchedulesMonday, t.chatSchedulesTuesday, t.chatSchedulesWednesday,
    t.chatSchedulesThursday, t.chatSchedulesFriday, t.chatSchedulesSaturday]
}

export function formatScheduleTime(at: number | null, lang: Lang): string {
  if (at === null) return '—'
  return new Date(at * 1000).toLocaleString(lang === 'zh' ? 'zh-CN' : 'en-US', {
    year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', hour12: false,
  })
}

export function scheduleTimezone(at: number | null = null): string {
  const date = at === null ? new Date() : new Date(at * 1000)
  const offset = -date.getTimezoneOffset()
  const minutes = Math.abs(offset) % 60
  return `GMT${offset < 0 ? '-' : '+'}${Math.floor(Math.abs(offset) / 60)}${minutes ? `:${String(minutes).padStart(2, '0')}` : ''}`
}

export function scheduleSummary(schedule: ScheduleRule, t: I18n, lang: Lang): string {
  switch (schedule.kind) {
    case 'once': return t.chatSchedulesSummaryOnce.replace('{time}', formatScheduleTime(schedule.at, lang))
    case 'interval': return t.chatSchedulesSummaryInterval.replace('{minutes}', String(schedule.minutes))
    case 'cron': return t.chatSchedulesSummaryCron.replace('{expr}', schedule.expr)
    case 'webhook': {
      const count = schedule.filters?.length ?? 0
      if (count <= 0) return 'Webhook'
      return lang === 'zh' ? `Webhook · ${count} 条过滤` : `Webhook · ${count} ${count === 1 ? 'filter' : 'filters'}`
    }
    case 'fileWatch': {
      const target = schedule.path.trim() || '.'
      const patterns = schedule.patterns?.filter(Boolean) ?? []
      const suffix = patterns.length > 0
        ? ` (${patterns.slice(0, 2).join(', ')}${patterns.length > 2 ? ', …' : ''})`
        : ''
      return `${t.chatSchedulesFileWatch} · ${target}${suffix}`
    }
    case 'daily': return t.chatSchedulesSummaryDaily.replace('{time}', clockTime(schedule.hour, schedule.minute))
    case 'monthly': return t.chatSchedulesSummaryMonthly
      .replace('{days}', [...schedule.days].sort((a, b) => a - b).join(t.chatSchedulesWeekdaySeparator))
      .replace('{time}', clockTime(schedule.hour, schedule.minute))
    case 'yearly': return t.chatSchedulesSummaryYearly
      .replace('{month}', String(schedule.month)).replace('{day}', String(schedule.day))
      .replace('{time}', clockTime(schedule.hour, schedule.minute))
    case 'weekly': return t.chatSchedulesSummaryWeekly
      .replace('{days}', [...schedule.weekdays].sort((a, b) => ((a + 6) % 7) - ((b + 6) % 7))
        .map(day => weekdayLabels(t)[day]).join(t.chatSchedulesWeekdaySeparator))
      .replace('{time}', clockTime(schedule.hour, schedule.minute))
  }
}

export function clockTime(hour: number, minute: number): string {
  return `${String(hour).padStart(2, '0')}:${String(minute).padStart(2, '0')}`
}

export function friendlyScheduleTime(at: number | null, t: I18n, lang: Lang, now = new Date()): string {
  if (at === null) return '—'
  const date = new Date(at * 1000)
  const time = clockTime(date.getHours(), date.getMinutes())
  const start = new Date(now.getFullYear(), now.getMonth(), now.getDate())
  const day = new Date(date.getFullYear(), date.getMonth(), date.getDate())
  const tomorrow = new Date(start)
  tomorrow.setDate(tomorrow.getDate() + 1)
  const nextWeek = new Date(start)
  nextWeek.setDate(nextWeek.getDate() + 7)
  if (+day === +start) return `${t.chatSchedulesToday} ${time}`
  if (+day === +tomorrow) return `${t.chatSchedulesTomorrow} ${time}`
  if (day > start && day < nextWeek) return `${weekdayLabels(t)[date.getDay()]} ${time}`
  const dateLabel = lang === 'zh'
    ? `${date.getFullYear() !== now.getFullYear() ? `${date.getFullYear()}年` : ''}${date.getMonth() + 1}月${date.getDate()}日`
    : date.toLocaleDateString('en-US', {
      ...(date.getFullYear() !== now.getFullYear() ? { year: 'numeric' as const } : {}),
      month: 'short', day: 'numeric',
    })
  return `${dateLabel} ${time}`
}
