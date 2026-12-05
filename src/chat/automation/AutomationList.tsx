import { useMemo, useState } from 'react'
import { ArrowUpRight, Bot, Clock, Keyboard, MessageSquarePlus, Play, Plus, Trash2, Workflow } from 'lucide-react'
import { ErrorNotice } from '../../components/AppNotice'
import { Button, IconButton } from '../../components/Button'
import { SearchInput, Toggle } from '../../settings/public/controls'
import { formatHotkey, getPlatform } from '../../settings/public/hotkeys'
import { useLang, useT } from '../../components/i18n'
import type { BotSummary } from '../../api/botContracts'
import { BotAvatar } from '../bots/BotAvatar'
import { resolveBotByRef, useBotsSnapshot } from '../bots/botsStore'
import { catalogEntry } from './nodeCatalog'
import { FLOW_NODE_GAP_X, FLOW_NODE_WIDTH, FLOW_ORIGIN, connectNodes, createBlankAutomation, createFlowNode } from './graph'
import { connectSlotEdge, slotAttachPosition } from './agentModel'
import type { Automation, AutomationMeta } from '../../api/automationContracts'

function triggerLabel(meta: AutomationMeta, t: ReturnType<typeof useT>): string {
  if (!meta.triggerType) return t.chatAutomationNoTrigger
  const base = catalogEntry(meta.triggerType)?.label(t) ?? meta.triggerType
  const detail = meta.triggerDetail?.trim()
  if (!detail) return base
  if (meta.triggerType === 'trigger.schedule') {
    if (detail.startsWith('interval:')) {
      const mins = detail.slice('interval:'.length)
      return `${t.chatAutomationScheduleInterval} ${mins} ${t.chatAutomationMinutes}`
    }
    if (detail.startsWith('weekdays:')) {
      return `${t.chatAutomationScheduleWeekdays} ${detail.slice('weekdays:'.length)}`
    }
    if (detail.startsWith('daily:')) {
      return `${t.chatAutomationScheduleDaily} ${detail.slice('daily:'.length)}`
    }
  }
  if (meta.triggerType === 'trigger.hotkey') {
    const formatted = formatHotkey(detail, getPlatform()).join(' + ')
    return `${base} · ${formatted || detail}`
  }
  return base
}

function formatUpdatedAt(iso: string, english: boolean): string {
  if (!iso) return ''
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return ''
  const diffMin = Math.floor((Date.now() - date.getTime()) / 60_000)
  if (diffMin < 1) return english ? 'Just now' : '刚刚'
  if (diffMin < 60) return english ? `${diffMin}m ago` : `${diffMin} 分钟前`
  const diffHour = Math.floor(diffMin / 60)
  if (diffHour < 24) return english ? `${diffHour}h ago` : `${diffHour} 小时前`
  return date.toLocaleDateString(undefined, { month: '2-digit', day: '2-digit' })
}

function lastRunBadge(
  status: AutomationMeta['lastRunStatus'],
  t: ReturnType<typeof useT>,
): { label: string; tone: string } | null {
  switch (status) {
    case 'success':
    case 'succeeded':
      return { label: t.chatAutomationLastRunOk, tone: 'is-succeeded' }
    case 'error':
    case 'failed':
      return { label: t.chatAutomationLastRunErr, tone: 'is-failed' }
    case 'running':
      return { label: t.chatAutomationLastRunRunning, tone: 'is-running' }
    case 'cancelled':
      return { label: t.chatSchedulesCancelledSkipped, tone: 'is-muted' }
    default:
      return null
  }
}

function buildStarterTemplates(
  t: ReturnType<typeof useT>,
  english: boolean,
  bots: readonly BotSummary[],
) {
  const stepX = (col: number) => FLOW_ORIGIN.x + col * (FLOW_NODE_WIDTH + FLOW_NODE_GAP_X + 24)
  const firstBot = bots[0] ?? null
  const secondBot = bots[1] ?? bots[0] ?? null
  return [
    {
      id: 'bot-relay',
      badge: english ? 'Bot 1 → Bot 2' : '数字员工 · 串联接力',
      Icon: Bot,
      title: english ? 'Multi-Bot relay pipeline' : '多数字员工接力流水线',
      desc: english
        ? 'Bot 1 analyzes the task inline, then hands its conclusion over to Bot 2 for follow-up.'
        : '第一位数字员工在流程内分析整理，完成后自动把结论交接给第二位数字员工继续跟进。',
      build: (): Automation => {
        const auto = createBlankAutomation()
        auto.name = english ? 'Multi-Bot relay' : '多数字员工接力流程'
        const trigger = createFlowNode('trigger.manual', {
          label: t.chatAutomationTriggerManual,
        }, { x: stepX(0), y: FLOW_ORIGIN.y })
        const bot1 = createFlowNode('action.bot', {
          label: firstBot?.name ?? (english ? 'Bot 1 (Analyze)' : '第一位数字员工'),
          bot: {
            botId: firstBot?.id ?? '',
            mode: 'inline',
            prompt: english
              ? 'Analyze the current situation, collect key facts, and output a structured handoff summary.'
              : '请先梳理重点信息、完成初步分析，并输出一份结构化的交接摘要。',
            subject: '',
            newTopic: false,
          },
        }, { x: stepX(1), y: FLOW_ORIGIN.y })
        const bot2 = createFlowNode('action.bot', {
          label: secondBot && secondBot.id !== firstBot?.id
            ? secondBot.name
            : (english ? 'Bot 2 (Follow-up)' : '第二位数字员工'),
          bot: {
            botId: secondBot && secondBot.id !== firstBot?.id ? secondBot.id : '',
            mode: 'handoff',
            prompt: english
              ? 'Take over based on the upstream Bot summary and track next actions:\n\n{{output}}'
              : '请基于上一位数字员工整理的结果接手跟进并落实后续动作：\n\n{{output}}',
            subject: english ? 'Upstream Bot handoff' : '上游数字员工交接',
            newTopic: false,
          },
        }, { x: stepX(2), y: FLOW_ORIGIN.y })
        const notify = createFlowNode('action.notify', {
          label: t.chatAutomationActionNotify,
          notify: { body: '{{output}}' },
        }, { x: stepX(3), y: FLOW_ORIGIN.y })
        auto.nodes = [trigger, bot1, bot2, notify]
        auto.edges = [
          connectNodes(trigger.id, bot1.id),
          connectNodes(bot1.id, bot2.id),
          connectNodes(bot2.id, notify.id),
        ]
        return auto
      },
    },
    {
      id: 'daily-brief',
      badge: english ? 'Schedule · 09:00' : '定时 · 每天 09:00',
      Icon: Clock,
      title: english ? 'Daily AI briefing' : '每日定时 AI 摘要',
      desc: english
        ? 'Run an Agent every morning and send the summary as a desktop notification.'
        : '每天早上定时调用 Agent 汇总重点信息，并发送桌面通知。',
      build: (): Automation => {
        const auto = createBlankAutomation()
        auto.name = english ? 'Daily AI briefing' : '每日定时 AI 摘要'
        const trigger = createFlowNode('trigger.schedule', {
          label: t.chatAutomationTriggerSchedule,
          schedule: { kind: 'daily', hour: 9, minute: 0, intervalMinutes: 60 },
        }, { x: stepX(0), y: FLOW_ORIGIN.y })
        const agentPos = { x: stepX(1), y: FLOW_ORIGIN.y }
        const agent = createFlowNode('action.agent', { label: t.chatAutomationActionAgent }, agentPos)
        const runtime = createFlowNode('agent.runtime', {
          label: t.chatAutomationKivioAgent,
          agent: { prompt: '', runtimeKind: 'builtin', toolIds: [], skillIds: [] },
        }, slotAttachPosition(agentPos, 'runtime'))
        const context = createFlowNode('agent.context', {
          label: t.chatAutomationAgentSlotContext,
          agent: {
            prompt: english
              ? 'Summarize today’s top priorities in 3 concise bullet points.'
              : '用 3 条简洁要点整理今天的待办与关注重点。',
          },
        }, slotAttachPosition(agentPos, 'context'))
        const notify = createFlowNode('action.notify', {
          label: t.chatAutomationActionNotify,
          notify: { body: '{{output}}' },
        }, { x: agentPos.x + 280 + FLOW_NODE_GAP_X + 24, y: FLOW_ORIGIN.y })
        auto.nodes = [trigger, agent, runtime, context, notify]
        auto.edges = [
          connectNodes(trigger.id, agent.id),
          connectSlotEdge(runtime.id, agent.id, 'runtime'),
          connectSlotEdge(context.id, agent.id, 'context'),
          connectNodes(agent.id, notify.id),
        ]
        return auto
      },
    },
    {
      id: 'hotkey-clipboard',
      badge: english ? 'Hotkey · Clipboard' : '热键 · 剪贴板',
      Icon: Keyboard,
      title: english ? 'Clipboard polish hotkey' : '热键一键整理剪贴板',
      desc: english
        ? 'Read clipboard on hotkey, clean up the text with AI, and copy the result back.'
        : '按下热键读取剪贴板，交给 AI 润色整理后自动写回剪贴板。',
      build: (): Automation => {
        const auto = createBlankAutomation()
        auto.name = english ? 'Clipboard polish hotkey' : '热键一键整理剪贴板'
        const trigger = createFlowNode('trigger.hotkey', {
          label: t.chatAutomationTriggerHotkey,
          hotkey: { accelerator: 'Control+Shift+K' },
        }, { x: stepX(0), y: FLOW_ORIGIN.y })
        const readClip = createFlowNode('action.clipboard', {
          label: english ? 'Read clipboard' : '读取剪贴板',
          clipboard: { op: 'read', text: '' },
        }, { x: stepX(1), y: FLOW_ORIGIN.y })
        const notify = createFlowNode('action.notify', {
          label: t.chatAutomationActionNotify,
          notify: { body: '{{output}}' },
        }, { x: stepX(2), y: FLOW_ORIGIN.y })
        auto.nodes = [trigger, readClip, notify]
        auto.edges = [
          connectNodes(trigger.id, readClip.id),
          connectNodes(readClip.id, notify.id),
        ]
        return auto
      },
    },
  ]
}

export function AutomationList({
  items,
  loading,
  error,
  runningId = null,
  onCreate,
  onCreateTemplate,
  onCreateByChat,
  onOpen,
  onRunNow,
  onToggle,
  onDelete,
}: {
  items: AutomationMeta[]
  loading: boolean
  error: string
  runningId?: string | null
  onCreate: () => void
  onCreateTemplate?: (draft: Automation) => void
  onCreateByChat: () => void
  onOpen: (id: string) => void
  onRunNow?: (id: string) => void
  onToggle: (id: string, enabled: boolean) => void
  onDelete: (id: string) => void
}) {
  const t = useT()
  const english = useLang() === 'en'
  const { bots } = useBotsSnapshot()
  const templates = buildStarterTemplates(t, english, bots)
  const [search, setSearch] = useState('')
  const [statusFilter, setStatusFilter] = useState<'all' | 'enabled' | 'paused'>('all')

  const visibleItems = useMemo(() => {
    const q = search.trim().toLowerCase()
    return items.filter((item) => {
      if (statusFilter === 'enabled' && !item.enabled) return false
      if (statusFilter === 'paused' && item.enabled) return false
      if (!q) return true
      const name = (item.name.trim() || t.chatAutomationUntitled).toLowerCase()
      const trigger = triggerLabel(item, t).toLowerCase()
      const botNames = (item.botIds ?? [])
        .map((id) => resolveBotByRef(bots, { id, name: id })?.name ?? '')
        .join(' ')
        .toLowerCase()
      return name.includes(q) || trigger.includes(q) || botNames.includes(q)
    })
  }, [bots, items, search, statusFilter, t])

  return (
    <div className="kv-tasks-scroll custom-scrollbar">
      <div className="kv-tasks-body-inner">
        {error && <ErrorNotice message={error} />}
        {loading && items.length === 0 ? (
          <p className="text-[13px] text-[var(--text-muted)]">{t.chatLoading}</p>
        ) : items.length === 0 ? (
          <div className="kv-tasks-empty-wrap chat-motion-fade-up">
            <div className="kv-tasks-empty">
              <span className="kv-tasks-empty-icon" aria-hidden="true">
                <Workflow size={22} strokeWidth={1.6} />
              </span>
              <h2>{t.chatAutomationEmpty}</h2>
              <p>{t.chatAutomationEmptyHint}</p>
              <div className="kv-tasks-empty-actions" data-tauri-drag-region="false">
                <Button variant="primary" onClick={onCreateByChat}>
                  <MessageSquarePlus size={14} strokeWidth={1.75} />
                  {t.chatTasksCreateByChat}
                </Button>
                <Button onClick={onCreate}>
                  <Plus size={14} strokeWidth={1.75} />
                  {t.chatTasksCreateManually}
                </Button>
              </div>
            </div>
            {onCreateTemplate ? (
              <section aria-label={english ? 'Quick-start workflows' : '快速开始模板'}>
                <div className="kv-tasks-templates-head">
                  <h3>{english ? 'Quick-start workflows' : '快速开始模板'}</h3>
                </div>
                <div className="kv-tasks-templates">
                  {templates.map((template) => {
                    const TemplateIcon = template.Icon
                    return (
                      <button
                        key={template.id}
                        type="button"
                        className="kv-tasks-template-card"
                        onClick={() => onCreateTemplate(template.build())}
                      >
                        <span className="kv-tasks-template-top">
                          <span className="kv-tasks-template-badge" title={template.badge}>
                            <TemplateIcon size={11} strokeWidth={1.8} aria-hidden="true" />
                            <span className="kv-tasks-template-badge-text">{template.badge}</span>
                          </span>
                          <ArrowUpRight size={14} strokeWidth={1.75} className="kv-tasks-template-arrow" aria-hidden="true" />
                        </span>
                        <span className="kv-tasks-template-title">{template.title}</span>
                        <p className="kv-tasks-template-prompt">{template.desc}</p>
                      </button>
                    )
                  })}
                </div>
              </section>
            ) : null}
          </div>
        ) : (
          <>
            <div className="kv-tasks-toolbar">
              <div className="kv-tasks-toolbar-left">
                <div className="kv-tasks-filter-chips" role="group" aria-label={t.chatSchedulesFilterStatus}>
                  {([
                    ['all', t.chatSchedulesFilterAll],
                    ['enabled', t.chatSchedulesFilterEnabled],
                    ['paused', t.chatSchedulesFilterPaused],
                  ] as const).map(([value, label]) => (
                    <button
                      key={value}
                      type="button"
                      className="kv-tasks-chip"
                      aria-pressed={statusFilter === value}
                      onClick={() => setStatusFilter(value)}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>
              <div className="kv-tasks-toolbar-right">
                <div className="kv-tasks-search-wrap">
                  <SearchInput
                    value={search}
                    onChange={setSearch}
                    clearLabel={t.chatSchedulesClearSearch}
                    placeholder={t.chatAutomationSearchPlaceholder}
                    aria-label={t.chatAutomationSearchPlaceholder}
                  />
                </div>
              </div>
            </div>

            {visibleItems.length === 0 ? (
              <div className="kv-tasks-empty">
                <span className="kv-tasks-empty-icon" aria-hidden="true">
                  <Workflow size={20} strokeWidth={1.6} />
                </span>
                <h2>{t.chatAutomationNoMatches}</h2>
                <Button size="sm" onClick={() => { setSearch(''); setStatusFilter('all') }}>
                  {t.chatSchedulesFilterClear}
                </Button>
              </div>
            ) : (
              <ul className="kv-task-list">
                {visibleItems.map((item) => {
                  const Icon = catalogEntry(item.triggerType ?? '')?.icon ?? Workflow
                  const updated = formatUpdatedAt(item.updatedAt, english)
                  const lastRun = lastRunBadge(item.lastRunStatus, t)
                  const lastRunTime = item.lastRunAt ? formatUpdatedAt(item.lastRunAt, english) : ''
                  const isRunning = runningId === item.id || item.lastRunStatus === 'running'
                  return (
                    <li key={item.id} className={`kv-task-card${!item.enabled ? ' is-paused' : ''}`}>
                      <button
                        type="button"
                        className="kv-task-card-main"
                        onClick={() => onOpen(item.id)}
                      >
                        <span className={`kv-task-card-icon${item.enabled ? ' is-active' : ''}`}>
                          <Icon size={17} strokeWidth={1.75} />
                        </span>
                        <span className="kv-task-card-copy">
                          <span className="kv-task-card-title-row">
                            <span className="kv-task-card-title">
                              {item.name.trim() || t.chatAutomationUntitled}
                            </span>
                            <span className={`kv-task-pill ${item.enabled ? 'is-succeeded' : 'is-muted'}`}>
                              <span className="kv-task-pill-dot" aria-hidden="true" />
                              {item.enabled ? t.chatAutomationEnabled : t.chatAutomationDisabled}
                            </span>
                            {lastRun && (
                              <span
                                className={`kv-task-pill ${lastRun.tone}`}
                                title={lastRunTime ? `${lastRun.label} · ${lastRunTime}` : lastRun.label}
                              >
                                <span className="kv-task-pill-dot" aria-hidden="true" />
                                {lastRun.label}
                              </span>
                            )}
                          </span>
                          <span className="kv-task-card-meta">
                            <span>{triggerLabel(item, t)}</span>
                            {(item.botIds?.length ?? 0) > 0 && (
                              <>
                                <span aria-hidden="true">·</span>
                                <span className="inline-flex items-center gap-1.5">
                                  {(item.botIds ?? []).slice(0, 3).map((botId) => {
                                    const bot = resolveBotByRef(bots, { id: botId, name: botId })
                                    return bot ? (
                                      <span key={bot.id} className="inline-flex items-center gap-1 text-[var(--text)]">
                                        <BotAvatar avatar={bot.avatar} color={bot.color} size={14} paused={bot.paused} />
                                        <span>{bot.name}</span>
                                      </span>
                                    ) : null
                                  })}
                                  {(item.botIds?.length ?? 0) > 3 ? (
                                    <span>+{(item.botIds?.length ?? 0) - 3}</span>
                                  ) : null}
                                </span>
                              </>
                            )}
                            {lastRunTime ? (
                              <>
                                <span aria-hidden="true">·</span>
                                <span>{t.chatSchedulesLastRun} {lastRunTime}</span>
                              </>
                            ) : updated ? (
                              <>
                                <span aria-hidden="true">·</span>
                                <span>{updated}</span>
                              </>
                            ) : null}
                          </span>
                        </span>
                      </button>
                      <div className="kv-task-card-side">
                        {onRunNow && (
                          <IconButton
                            size="sm"
                            variant="ghost"
                            disabled={isRunning}
                            label={t.chatAutomationRunNow}
                            onClick={() => onRunNow(item.id)}
                          >
                            <Play size={14} strokeWidth={1.75} />
                          </IconButton>
                        )}
                        <Toggle
                          checked={item.enabled}
                          onChange={(enabled) => onToggle(item.id, enabled)}
                          ariaLabel={t.chatAutomationEnabled}
                        />
                        <IconButton
                          size="sm"
                          variant="ghost"
                          className="kv-task-card-reveal"
                          label={t.chatAutomationDelete}
                          onClick={() => onDelete(item.id)}
                        >
                          <Trash2 size={14} strokeWidth={1.75} />
                        </IconButton>
                      </div>
                    </li>
                  )
                })}
              </ul>
            )}
          </>
        )}
      </div>
    </div>
  )
}
