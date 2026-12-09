import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import {
  AlertCircle,
  ArrowUpRight,
  CalendarCheck,
  Clock,
  Copy,
  Eye,
  Filter,
  FolderSearch,
  History,
  Link2,
  MessageSquarePlus,
  MoreHorizontal,
  Play,
  Plus,
  Square,
  SquarePen,
  Terminal,
  Trash2,
  X,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type { ScheduledTask } from '../../api/scheduledTaskContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { notifyError } from '../../components/appNoticeStore'
import { Button, IconButton } from '../../components/Button'
import { confirmDialog } from '../../components/dialogQueue'
import { useLang, useT } from '../../components/i18n'
import { SearchInput, Select, Toggle } from '../../settings/public/controls'
import { BotAvatar } from '../bots/BotAvatar'
import { findBotById, useBotsSnapshot } from '../bots/botsStore'
import { chatApi, normalizeAgentRuntime } from '../api'
import {
  conversationHash,
  getScheduleRoute,
  scheduleHash,
  setHash,
  type ScheduleRoute,
} from '../chatRoutes'
import { conversationBotId } from '../conversationFields'
import type { ChatProject } from '../types'
import { useClampedMenuPosition } from '../useClampedMenuPosition'
import { usePopoverMenu } from '../usePopoverMenu'
import { ScheduledRunsDashboard } from './ScheduledRunsDashboard'
import { ScheduledTaskDetail, type TaskDestinationSummary } from './ScheduledTaskDetail'
import { ScheduledTaskEditor, type RegisterTaskLeaveGuard } from './ScheduledTaskEditor'
import {
  buildScheduledTaskTemplates,
  formatCountdownUntil,
  formatScheduleTime,
  friendlyScheduleTime,
  getRememberedWebhookUrl,
  isEventDrivenSchedule,
  runStatusLabel,
  runStatusTone,
  scheduleSummary,
  scheduledConversationCli,
  scheduleTimezone,
  type ScheduledTaskTemplate,
} from './scheduleSummary'
import { useScheduledTasks } from './useScheduledTasks'

type StatusFilter = 'all' | 'enabled' | 'paused'
type OutcomeFilter = 'all' | 'succeeded' | 'failed' | 'skipped' | 'never'
type SortMode = 'created' | 'nextRun' | 'lastRun' | 'name'

interface TaskListFilter {
  status: StatusFilter
  outcome: OutcomeFilter
  projectId: string
  agentKey: string
}

const EMPTY_FILTER: TaskListFilter = { status: 'all', outcome: 'all', projectId: '', agentKey: '' }

type MenuAction = 'details' | 'run' | 'cancel' | 'edit' | 'history' | 'copyWebhook' | 'conversation' | 'delete'

function TaskMenu({
  anchor,
  busy,
  hasLiveRun,
  hasWebhookUrl,
  onAction,
  onClose,
}: {
  anchor: { left: number; top: number }
  busy: boolean
  hasLiveRun: boolean
  hasWebhookUrl: boolean
  onAction: (action: MenuAction) => void
  onClose: () => void
}) {
  const t = useT()
  const ref = useRef<HTMLDivElement>(null)
  usePopoverMenu(true, onClose, ref)
  const position = useClampedMenuPosition(ref, anchor)
  useEffect(() => {
    const closeOutside = (event: PointerEvent) => { if (!ref.current?.contains(event.target as Node)) onClose() }
    window.addEventListener('pointerdown', closeOutside)
    return () => window.removeEventListener('pointerdown', closeOutside)
  }, [onClose])
  const items: { action: MenuAction; label: string; Icon: typeof Play }[] = [
    { action: 'details', label: t.chatSchedulesViewDetails, Icon: Eye },
    hasLiveRun
      ? { action: 'cancel', label: t.chatSchedulesCancelRun, Icon: Square }
      : { action: 'run', label: t.chatSchedulesRunNow, Icon: Play },
    { action: 'edit', label: t.chatSchedulesEdit, Icon: SquarePen },
    { action: 'history', label: t.chatSchedulesHistory, Icon: History },
    ...(hasWebhookUrl ? [{ action: 'copyWebhook' as const, label: t.chatSchedulesWebhookCopy, Icon: Copy }] : []),
    { action: 'conversation', label: t.chatSchedulesOpenConversation, Icon: ArrowUpRight },
    { action: 'delete', label: t.dialogDelete, Icon: Trash2 },
  ]
  return createPortal(
    <div ref={ref} role="menu" className="kv-menu chat-motion-popover fixed z-[200] min-w-[184px]" style={position}>
      {items.map(({ action, label, Icon }) => (
        <button
          key={action}
          type="button"
          role="menuitem"
          disabled={busy && (action === 'run' || action === 'cancel' || action === 'delete')}
          className={`kv-menu-item ${action === 'delete' ? 'kv-menu-item--danger border-t border-[var(--theme-surface-border)]' : ''}`}
          onClick={() => { onClose(); onAction(action) }}
        >
          <Icon strokeWidth={1.75} />
          {label}
        </button>
      ))}
    </div>,
    document.body,
  )
}

function FilterPopover({
  anchor,
  filter,
  projects,
  agents,
  onChange,
  onClose,
}: {
  anchor: { left: number; top: number }
  filter: TaskListFilter
  projects: ChatProject[]
  agents: { key: string; label: string }[]
  onChange: (next: TaskListFilter) => void
  onClose: () => void
}) {
  const t = useT()
  const ref = useRef<HTMLDivElement>(null)
  usePopoverMenu(true, onClose, ref)
  const position = useClampedMenuPosition(ref, anchor)
  useEffect(() => {
    const closeOutside = (event: PointerEvent) => { if (!ref.current?.contains(event.target as Node)) onClose() }
    window.addEventListener('pointerdown', closeOutside)
    return () => window.removeEventListener('pointerdown', closeOutside)
  }, [onClose])
  const hasActive = filter.status !== 'all' || filter.outcome !== 'all' || Boolean(filter.projectId) || Boolean(filter.agentKey)
  return createPortal(
    <div ref={ref} role="dialog" aria-label={t.chatSchedulesFilterButton} className="kv-menu chat-motion-popover fixed z-[200]" style={position}>
      <div className="kv-tasks-filter-popover">
        <div className="kv-tasks-filter-group">
          <span className="kv-tasks-filter-group-label">{t.chatSchedulesFilterStatus}</span>
          <div className="kv-tasks-filter-chips">
            {([
              ['all', t.chatSchedulesFilterAll],
              ['enabled', t.chatSchedulesFilterEnabled],
              ['paused', t.chatSchedulesFilterPaused],
            ] as const).map(([value, label]) => (
              <button
                key={value}
                type="button"
                className="kv-tasks-chip"
                aria-pressed={filter.status === value}
                onClick={() => onChange({ ...filter, status: value })}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        <div className="kv-tasks-filter-group">
          <span className="kv-tasks-filter-group-label">{t.chatSchedulesFilterOutcome}</span>
          <div className="kv-tasks-filter-chips">
            {([
              ['all', t.chatSchedulesFilterAll],
              ['succeeded', t.chatSchedulesSucceeded],
              ['failed', t.chatSchedulesFailed],
              ['skipped', t.chatSchedulesSkipped],
              ['never', t.chatSchedulesFilterNeverRan],
            ] as const).map(([value, label]) => (
              <button
                key={value}
                type="button"
                className="kv-tasks-chip"
                aria-pressed={filter.outcome === value}
                onClick={() => onChange({ ...filter, outcome: value })}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {projects.length > 0 && (
          <div className="kv-tasks-filter-group">
            <span className="kv-tasks-filter-group-label">{t.chatSchedulesFilterProject}</span>
            <Select
              value={filter.projectId}
              ariaLabel={t.chatSchedulesFilterProject}
              onChange={projectId => onChange({ ...filter, projectId })}
              options={[{ value: '', label: t.chatSchedulesFilterAll }, ...projects.map(p => ({ value: p.id, label: p.name }))]}
            />
          </div>
        )}

        {agents.length > 1 && (
          <div className="kv-tasks-filter-group">
            <span className="kv-tasks-filter-group-label">{t.chatSchedulesFilterAgent}</span>
            <Select
              value={filter.agentKey}
              ariaLabel={t.chatSchedulesFilterAgent}
              onChange={agentKey => onChange({ ...filter, agentKey })}
              options={[{ value: '', label: t.chatSchedulesFilterAll }, ...agents.map(a => ({ value: a.key, label: a.label }))]}
            />
          </div>
        )}

        {hasActive && (
          <Button size="sm" variant="ghost" fullWidth onClick={() => { onChange(EMPTY_FILTER); onClose() }}>
            {t.chatSchedulesFilterClear}
          </Button>
        )}
      </div>
    </div>,
    document.body,
  )
}

export function ScheduledTasksCenter({ onOpenConversation, onCreateByChat, renderList, registerLeaveGuard }: {
  onOpenConversation: (id: string) => void
  onCreateByChat: () => void
  renderList: (body: ReactNode, onCreate: () => void) => ReactNode
  registerLeaveGuard?: RegisterTaskLeaveGuard
}) {
  const t = useT()
  const lang = useLang()
  const { tasks, liveRuns, revision, error: loadError } = useScheduledTasks()
  const { bots } = useBotsSnapshot()
  const [nowMs, setNowMs] = useState(() => Date.now())
  const [route, setRoute] = useState<ScheduleRoute>(() => getScheduleRoute())
  const [pendingRunId, setPendingRunId] = useState<string | null>(null)
  const [editor, setEditor] = useState<{ task: ScheduledTask | null; template?: ScheduledTaskTemplate; initialTab?: 'settings' | 'history' } | null>(null)
  const [menu, setMenu] = useState<{ task: ScheduledTask; left: number; top: number } | null>(null)
  const [filterAnchor, setFilterAnchor] = useState<{ left: number; top: number } | null>(null)
  const [projects, setProjects] = useState<ChatProject[]>([])
  const [destinations, setDestinations] = useState<Record<string, TaskDestinationSummary | null>>({})
  const [destinationError, setDestinationError] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState('')
  const [searchQuery, setSearchQuery] = useState('')
  const [filter, setFilter] = useState<TaskListFilter>(EMPTY_FILTER)
  const [sortMode, setSortMode] = useState<SortMode>('created')
  const [selectedId, setSelectedId] = useState<string | null>(null)

  useEffect(() => {
    const sync = () => {
      const next = getScheduleRoute()
      setRoute(next)
      if (next.view !== 'detail') setPendingRunId(null)
    }
    window.addEventListener('hashchange', sync)
    return () => window.removeEventListener('hashchange', sync)
  }, [])

  useEffect(() => {
    const timer = window.setInterval(() => setNowMs(Date.now()), 30_000)
    return () => window.clearInterval(timer)
  }, [])

  useEffect(() => {
    let cancelled = false
    if (typeof chatApi.getProjects !== 'function') return
    void chatApi.getProjects().then(items => {
      if (!cancelled) setProjects(items)
    }).catch(() => {})
    return () => { cancelled = true }
  }, [])

  const projectNames = useMemo(() => new Map(projects.map(project => [project.id, project.name])), [projects])

  useEffect(() => {
    if (!tasks) return
    let cancelled = false
    const ids = [...new Set(tasks.map(task => task.conversationId))]
    if (ids.length === 0) {
      setDestinations({})
      return
    }
    void chatApi.getConversationSummaries(ids).then(items => {
      if (cancelled) return
      const next: Record<string, TaskDestinationSummary | null> = Object.fromEntries(ids.map(id => [id, null]))
      for (const item of items) {
        const projectId = item.project_id ?? item.projectId ?? null
        const botId = conversationBotId(item)
        const runtime = normalizeAgentRuntime(item)
        const cli = scheduledConversationCli(item)
        const agentKey = runtime.kind === 'external' ? (runtime.externalAgentId || 'external') : runtime.kind
        next[item.id] = {
          title: item.title,
          cli,
          model: item.model?.trim() || undefined,
          botId,
          projectId,
          projectName: projectId ? projectNames.get(projectId) : undefined,
          agentKey,
        }
      }
      setDestinations(next)
      setDestinationError('')
    }).catch(err => { if (!cancelled) setDestinationError(String(err)) })
    return () => { cancelled = true }
  }, [tasks, projectNames])

  const mutate = useCallback(async (id: string, action: () => Promise<unknown>) => {
    setBusy(id)
    setError('')
    try { await action() }
    catch (err) {
      const msg = String(err)
      setError(msg)
      notifyError(msg)
    }
    finally { setBusy(null) }
  }, [])

  const remove = useCallback(async (task: ScheduledTask) => {
    if (!await confirmDialog({ message: t.chatSchedulesDeleteConfirm.replace('{name}', task.name), confirmLabel: t.dialogDelete, danger: true })) return
    await mutate(task.id, () => api.scheduledTaskDelete(task.id))
    if (route.view === 'detail' && route.taskId === task.id) {
      setHash('#chat/schedules')
    }
  }, [mutate, route, t.chatSchedulesDeleteConfirm, t.dialogDelete])

  const cancelRun = useCallback(async (taskId: string, runId: string) => {
    await mutate(taskId, () => api.scheduledTaskCancelRun(taskId, runId))
  }, [mutate])

  const agentOptions = useMemo(() => {
    const map = new Map<string, string>()
    for (const dest of Object.values(destinations)) {
      if (!dest?.agentKey) continue
      const label = dest.agentKey === 'builtin'
        ? t.chatAutomationKivioAgent
        : dest.agentKey === 'chat'
          ? t.chatAutomationKivioChat
          : dest.agentKey
      map.set(dest.agentKey, label)
    }
    return [...map.entries()].map(([key, label]) => ({ key, label }))
  }, [destinations, t.chatAutomationKivioAgent, t.chatAutomationKivioChat])

  const visibleTasks = useMemo(() => {
    const list = tasks ?? []
    const needle = searchQuery.trim().toLowerCase()
    const filtered = list.filter(task => {
      if (filter.status === 'enabled' && !task.enabled) return false
      if (filter.status === 'paused' && task.enabled) return false
      const outcome = task.lastRunStatus ?? (task.lastError ? 'failed' : task.runCount > 0 ? 'succeeded' : null)
      if (filter.outcome === 'never' && outcome !== null) return false
      if (filter.outcome === 'succeeded' && outcome !== 'succeeded') return false
      if (filter.outcome === 'failed' && outcome !== 'failed') return false
      if (filter.outcome === 'skipped' && outcome !== 'skipped' && outcome !== 'interrupted') return false
      const dest = destinations[task.conversationId]
      const bot = dest?.botId
        ? findBotById(bots, dest.botId)
        : bots.find(item => item.homeConversationId === task.conversationId)
      if (filter.projectId && dest?.projectId !== filter.projectId) return false
      if (filter.agentKey && dest?.agentKey !== filter.agentKey) return false
      if (!needle) return true
      return (
        task.name.toLowerCase().includes(needle)
        || task.prompt.toLowerCase().includes(needle)
        || (bot?.name.toLowerCase().includes(needle) ?? false)
        || (dest?.title.toLowerCase().includes(needle) ?? false)
        || (dest?.projectName?.toLowerCase().includes(needle) ?? false)
        || (dest?.cli.toLowerCase().includes(needle) ?? false)
      )
    })
    const sorted = [...filtered]
    sorted.sort((a, b) => {
      if (sortMode === 'name') return a.name.localeCompare(b.name, lang === 'zh' ? 'zh-CN' : 'en')
      if (sortMode === 'lastRun') return (b.lastRunAt ?? -1) - (a.lastRunAt ?? -1) || b.createdAt - a.createdAt
      if (sortMode === 'nextRun') {
        const an = a.enabled && a.nextRunAt !== null ? a.nextRunAt : Number.MAX_SAFE_INTEGER
        const bn = b.enabled && b.nextRunAt !== null ? b.nextRunAt : Number.MAX_SAFE_INTEGER
        return an - bn || b.createdAt - a.createdAt
      }
      return b.createdAt - a.createdAt
    })
    return sorted
  }, [tasks, searchQuery, filter, destinations, bots, sortMode, lang])

  const activeFilterCount = (filter.status !== 'all' ? 1 : 0)
    + (filter.outcome !== 'all' ? 1 : 0)
    + (filter.projectId ? 1 : 0)
    + (filter.agentKey ? 1 : 0)

  const openTaskDetail = useCallback((taskId: string, runId: string | null = null) => {
    setPendingRunId(runId)
    setHash(scheduleHash(taskId))
  }, [])

  const handleSearchKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing || event.metaKey || event.ctrlKey || event.altKey) return
    if (visibleTasks.length === 0) return
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      const idx = selectedId ? visibleTasks.findIndex(item => item.id === selectedId) : -1
      const nextIdx = event.key === 'ArrowDown'
        ? (idx < 0 || idx + 1 >= visibleTasks.length ? 0 : idx + 1)
        : (idx <= 0 ? visibleTasks.length - 1 : idx - 1)
      setSelectedId(visibleTasks[nextIdx].id)
    } else if (event.key === 'Enter' && selectedId && visibleTasks.some(item => item.id === selectedId)) {
      event.preventDefault()
      openTaskDetail(selectedId)
    }
  }

  const templates = useMemo(() => buildScheduledTaskTemplates(t, lang).slice(0, 3), [t, lang])
  const detailTask = route.view === 'detail' ? tasks?.find(item => item.id === route.taskId) ?? null : null

  const modals = (
    <>
      {editor && (
        <ScheduledTaskEditor
          task={editor.task}
          template={editor.template}
          initialTab={editor.initialTab}
          registerLeaveGuard={registerLeaveGuard}
          onOpenConversation={onOpenConversation}
          onClose={() => setEditor(null)}
          onSaved={() => setEditor(null)}
        />
      )}
      {menu && (
        <TaskMenu
          anchor={menu}
          busy={busy !== null}
          hasLiveRun={Boolean(liveRuns.get(menu.task.id))}
          hasWebhookUrl={Boolean(getRememberedWebhookUrl(menu.task.id, menu.task.revision))}
          onClose={() => setMenu(null)}
          onAction={action => {
            const task = menu.task
            const live = liveRuns.get(task.id)
            if (action === 'details') openTaskDetail(task.id)
            else if (action === 'run') void mutate(task.id, () => api.scheduledTaskRunNow(task.id))
            else if (action === 'cancel' && live) void cancelRun(task.id, live.id)
            else if (action === 'edit') setEditor({ task })
            else if (action === 'history') setEditor({ task, initialTab: 'history' })
            else if (action === 'copyWebhook') {
              const url = getRememberedWebhookUrl(task.id, task.revision)
              if (url) void navigator.clipboard.writeText(url).catch(err => notifyError(String(err)))
            }
            else if (action === 'delete') void remove(task)
            else onOpenConversation(task.conversationId)
          }}
        />
      )}
      {filterAnchor && (
        <FilterPopover
          anchor={filterAnchor}
          filter={filter}
          projects={projects}
          agents={agentOptions}
          onChange={setFilter}
          onClose={() => setFilterAnchor(null)}
        />
      )}
    </>
  )

  if (route.view === 'detail' && detailTask) {
    return renderList(
      <>
        <ScheduledTaskDetail
          task={detailTask}
          liveRun={liveRuns.get(detailTask.id)}
          destination={destinations[detailTask.conversationId]}
          initialRunId={pendingRunId}
          busy={busy !== null}
          onBack={() => setHash('#chat/schedules')}
          onEdit={() => setEditor({ task: detailTask })}
          onOpenConversation={onOpenConversation}
          onRunNow={() => { void mutate(detailTask.id, () => api.scheduledTaskRunNow(detailTask.id)) }}
          onCancelRun={runId => { void cancelRun(detailTask.id, runId) }}
          onToggleEnabled={enabled => { void mutate(detailTask.id, () => api.scheduledTaskSetEnabled(detailTask.id, enabled)) }}
          onDelete={() => { void remove(detailTask) }}
        />
        {modals}
      </>,
      () => setEditor({ task: null }),
    )
  }

  if (route.view === 'runs') {
    return renderList(
      <>
        <ScheduledRunsDashboard
          revision={revision}
          onOpenRun={(taskId, runId) => openTaskDetail(taskId, runId)}
        />
        {modals}
      </>,
      () => setEditor({ task: null }),
    )
  }

  const body = (
    <>
      <div className="kv-tasks-scroll custom-scrollbar">
        <div className="kv-tasks-body-inner">
          {(error || loadError || destinationError) && <ErrorNotice message={error || loadError || destinationError} />}
          {!tasks ? (
            <p className="text-[13px] text-[var(--text-muted)]">{t.chatSchedulesLoading}</p>
          ) : tasks.length === 0 ? (
            <div className="kv-tasks-empty-wrap chat-motion-fade-up">
              <div className="kv-tasks-empty">
                <span className="kv-tasks-empty-icon" aria-hidden="true">
                  <Clock size={22} strokeWidth={1.6} />
                </span>
                <h2>{t.chatSchedulesEmpty}</h2>
                <p>{t.chatSchedulesEmptyHint}</p>
                <div className="kv-tasks-empty-actions" data-tauri-drag-region="false">
                  <Button variant="primary" onClick={onCreateByChat}>
                    <MessageSquarePlus size={14} strokeWidth={1.75} />
                    {t.chatTasksCreateByChat}
                  </Button>
                  <Button onClick={() => setEditor({ task: null })}>
                    <Plus size={14} strokeWidth={1.75} />
                    {t.chatTasksCreateManually}
                  </Button>
                </div>
              </div>
              <section aria-label={t.chatSchedulesTemplatesTitle}>
                <div className="kv-tasks-templates-head">
                  <h3>{t.chatSchedulesTemplatesTitle}</h3>
                </div>
                <div className="kv-tasks-templates">
                  {templates.map(template => (
                    <button
                      key={template.id}
                      type="button"
                      className="kv-tasks-template-card"
                      onClick={() => setEditor({ task: null, template })}
                    >
                      <span className="kv-tasks-template-top">
                        <span className="kv-tasks-template-badge" title={template.badge}>
                          <Clock size={11} strokeWidth={1.8} aria-hidden="true" />
                          <span className="kv-tasks-template-badge-text">{template.badge}</span>
                        </span>
                        <ArrowUpRight size={14} strokeWidth={1.75} className="kv-tasks-template-arrow" aria-hidden="true" />
                      </span>
                      <span className="kv-tasks-template-title">{template.name}</span>
                      <p className="kv-tasks-template-prompt">{template.prompt}</p>
                    </button>
                  ))}
                </div>
              </section>
            </div>
          ) : (
            <>
              <div className="kv-tasks-toolbar">
                <div className="kv-tasks-search-wrap">
                  <SearchInput
                    value={searchQuery}
                    onChange={value => { setSearchQuery(value); setSelectedId(null) }}
                    onKeyDown={handleSearchKeyDown}
                    placeholder={t.chatSchedulesSearchPlaceholder}
                    clearLabel={t.chatSchedulesClearSearch}
                    aria-label={t.chatSchedulesSearchPlaceholder}
                  />
                </div>
                <div className="kv-tasks-toolbar-right">
                  <Button
                    size="sm"
                    variant={activeFilterCount > 0 ? 'primary' : 'default'}
                    onClick={event => {
                      const rect = event.currentTarget.getBoundingClientRect()
                      setFilterAnchor(prev => prev ? null : { left: rect.right - 260, top: rect.bottom + 4 })
                    }}
                  >
                    <Filter size={13} strokeWidth={1.75} />
                    {t.chatSchedulesFilterButton}
                    {activeFilterCount > 0 && ` (${activeFilterCount})`}
                  </Button>
                  <div className="kv-tasks-sort-wrap">
                    <Select
                      value={sortMode}
                      ariaLabel={t.chatSchedulesSortLastRun}
                      onChange={value => setSortMode(value as SortMode)}
                      options={[
                        { value: 'created', label: t.chatSchedulesSortCreated },
                        { value: 'nextRun', label: t.chatSchedulesSortNextRun },
                        { value: 'lastRun', label: t.chatSchedulesSortLastRun },
                        { value: 'name', label: t.chatSchedulesSortName },
                      ]}
                    />
                  </div>
                </div>
              </div>

              {activeFilterCount > 0 && (
                <div className="kv-tasks-filter-pills">
                  {filter.status !== 'all' && (
                    <span className="kv-tasks-filter-pill">
                      {t.chatSchedulesFilterStatus}: <strong>{filter.status === 'enabled' ? t.chatSchedulesFilterEnabled : t.chatSchedulesFilterPaused}</strong>
                      <button type="button" className="kv-tasks-filter-pill-remove" aria-label={t.chatSchedulesFilterClear} onClick={() => setFilter({ ...filter, status: 'all' })}><X size={11} /></button>
                    </span>
                  )}
                  {filter.outcome !== 'all' && (
                    <span className="kv-tasks-filter-pill">
                      {t.chatSchedulesFilterOutcome}: <strong>
                        {filter.outcome === 'succeeded' ? t.chatSchedulesSucceeded
                          : filter.outcome === 'failed' ? t.chatSchedulesFailed
                            : filter.outcome === 'skipped' ? t.chatSchedulesSkipped
                              : t.chatSchedulesFilterNeverRan}
                      </strong>
                      <button type="button" className="kv-tasks-filter-pill-remove" aria-label={t.chatSchedulesFilterClear} onClick={() => setFilter({ ...filter, outcome: 'all' })}><X size={11} /></button>
                    </span>
                  )}
                  {filter.projectId && (
                    <span className="kv-tasks-filter-pill">
                      {t.chatSchedulesFilterProject}: <strong>{projectNames.get(filter.projectId) ?? filter.projectId}</strong>
                      <button type="button" className="kv-tasks-filter-pill-remove" aria-label={t.chatSchedulesFilterClear} onClick={() => setFilter({ ...filter, projectId: '' })}><X size={11} /></button>
                    </span>
                  )}
                  {filter.agentKey && (
                    <span className="kv-tasks-filter-pill">
                      {t.chatSchedulesFilterAgent}: <strong>{agentOptions.find(a => a.key === filter.agentKey)?.label ?? filter.agentKey}</strong>
                      <button type="button" className="kv-tasks-filter-pill-remove" aria-label={t.chatSchedulesFilterClear} onClick={() => setFilter({ ...filter, agentKey: '' })}><X size={11} /></button>
                    </span>
                  )}
                  <Button size="sm" variant="ghost" onClick={() => setFilter(EMPTY_FILTER)}>{t.chatSchedulesFilterClear}</Button>
                </div>
              )}

              {visibleTasks.length === 0 ? (
                <div className="kv-task-history-empty">
                  <p className="m-0">{t.chatSchedulesNoMatches}</p>
                  <Button size="sm" variant="ghost" onClick={() => { setSearchQuery(''); setFilter(EMPTY_FILTER) }}>
                    {t.chatSchedulesFilterClear}
                  </Button>
                </div>
              ) : (
                <ul className="kv-task-list">
                  {visibleTasks.map(task => {
                    const Icon = task.status === 'completed'
                      ? CalendarCheck
                      : task.schedule.kind === 'webhook'
                        ? Link2
                        : task.schedule.kind === 'fileWatch'
                          ? FolderSearch
                          : Clock
                    const live = liveRuns.get(task.id)
                    const running = live?.status === 'running' || live?.status === 'queued' ? live : null
                    const destination = destinations[task.conversationId]
                    const bot = destination?.botId
                      ? findBotById(bots, destination.botId)
                      : bots.find(item => item.homeConversationId === task.conversationId)
                    const rule = scheduleSummary(task.schedule, t, lang)
                    const hasClockTime = task.schedule.kind !== 'interval' && !isEventDrivenSchedule(task.schedule)
                    const tz = hasClockTime ? scheduleTimezone(task.schedule.kind === 'once' ? task.schedule.at : task.nextRunAt) : ''
                    const nowSec = Math.floor(nowMs / 1000)
                    const nowDate = new Date(nowMs)
                    const isScheduledActive = task.enabled && task.status !== 'completed'
                    const countdown = isScheduledActive ? formatCountdownUntil(task.nextRunAt, lang, nowSec) : null
                    const nextClock = isScheduledActive && task.nextRunAt !== null
                      ? friendlyScheduleTime(task.nextRunAt, t, lang, nowDate)
                      : null
                    const nextLabel = task.status === 'completed'
                      ? t.chatSchedulesCompleted
                      : !task.enabled
                        ? t.chatSchedulesDisabled
                        : countdown && nextClock
                          ? `${countdown} · ${nextClock}`
                          : nextClock
                    const nextTone = task.status === 'completed'
                      ? 'is-completed'
                      : !task.enabled
                        ? 'is-muted'
                        : 'is-active'
                    const targetName = bot?.name || destination?.title || ''
                    const targetTitle = bot && destination?.title && destination.title !== bot.name
                      ? `${bot.name} · ${destination.title}`
                      : (targetName || t.chatSchedulesOpenConversation)
                    const agentLabel = destination
                      ? destination.cli || (
                        destination.agentKey === 'chat'
                          ? (destination.model ? `${t.chatAutomationKivioChat} · ${destination.model}` : t.chatAutomationKivioChat)
                          : destination.agentKey === 'builtin'
                            ? (destination.model ? `${t.chatAutomationKivioAgent} · ${destination.model}` : t.chatAutomationKivioAgent)
                            : destination.agentKey || ''
                      )
                      : ''
                    const iconTone = task.status === 'completed' ? 'is-completed' : task.enabled ? 'is-active' : ''
                    const lastStatus = task.lastRunStatus ?? (task.lastError ? 'failed' : null)
                    return (
                      <li
                        key={task.id}
                        className={`kv-task-card${!task.enabled ? ' is-paused' : ''}${selectedId === task.id ? ' is-selected' : ''}`}
                        onContextMenu={event => {
                          event.preventDefault()
                          setMenu({ task, left: event.clientX, top: event.clientY })
                        }}
                      >
                        <div className={`kv-task-card-icon ${iconTone}`} aria-hidden="true">
                          <Icon size={17} strokeWidth={1.75} />
                        </div>
                        <div className="kv-task-card-copy">
                          <button
                            type="button"
                            className="kv-task-card-main kv-schedule-edit"
                            aria-label={`${t.chatSchedulesViewDetails} · ${task.name}`}
                            onClick={() => openTaskDetail(task.id)}
                          >
                            <span className="kv-task-card-title-row">
                              <span className="kv-task-card-title">{task.name}</span>
                              {running ? (
                                <span className={`kv-task-pill ${running.status === 'queued' ? 'is-queued' : 'is-running'}`}>
                                  <span className="kv-task-pill-dot" aria-hidden="true" />
                                  {running.status === 'queued' ? t.chatSchedulesQueued : t.chatSchedulesRunning}
                                </span>
                              ) : task.lastError ? (
                                <span title={task.lastError} className="kv-task-pill is-failed">
                                  <AlertCircle size={11} strokeWidth={2} aria-hidden="true" />
                                  {t.chatSchedulesFailed}
                                </span>
                              ) : lastStatus ? (
                                <span
                                  title={task.lastRunAt !== null ? `${t.chatSchedulesLastRun} ${formatScheduleTime(task.lastRunAt, lang)}` : undefined}
                                  className={`kv-task-pill ${runStatusTone(lastStatus)}`}
                                >
                                  <span className="kv-task-pill-dot" aria-hidden="true" />
                                  {runStatusLabel(lastStatus, null, t)}
                                </span>
                              ) : null}
                              {task.precheck && (
                                <span className="kv-task-pill is-muted" title={task.precheck.command}>
                                  <Terminal size={10} strokeWidth={2} aria-hidden="true" />
                                  {t.chatSchedulesPrecheckBadge}
                                </span>
                              )}
                            </span>
                          </button>
                          <div className="kv-schedule-facts">
                            <span className="kv-schedule-fact-rule" title={tz ? `${rule} ${tz}` : rule}>{rule}</span>
                            {nextLabel && (
                              <span
                                className={`kv-schedule-fact-next ${nextTone}`}
                                title={task.nextRunAt !== null ? `${t.chatSchedulesNextRun} ${formatScheduleTime(task.nextRunAt, lang)}` : undefined}
                              >
                                {nextLabel}
                              </span>
                            )}
                            {destination !== null ? (
                              <a
                                href={conversationHash(task.conversationId)}
                                className={`kv-schedule-fact-target${bot ? ' has-avatar' : ''}`}
                                title={targetTitle}
                                aria-label={targetName ? `${t.chatSchedulesOpenConversation} · ${targetName}` : t.chatSchedulesOpenConversation}
                                onClick={event => {
                                  event.preventDefault()
                                  event.stopPropagation()
                                  onOpenConversation(task.conversationId)
                                }}
                              >
                                {bot && (
                                  <BotAvatar avatar={bot.avatar} color={bot.color} size={16} paused={bot.paused} roundedFull />
                                )}
                                <span className="truncate">{targetName || t.chatSchedulesOpenConversation}</span>
                              </a>
                            ) : (
                              <span className="kv-schedule-fact-muted">{t.chatSchedulesDeletedConversation}</span>
                            )}
                            {agentLabel && (
                              <span className="kv-schedule-fact-agent" title={agentLabel}>{agentLabel}</span>
                            )}
                            {destination?.projectName && (
                              <span className="kv-schedule-fact-muted" title={destination.projectName}>{destination.projectName}</span>
                            )}
                          </div>
                          {task.prompt && (
                            <p
                              className="kv-schedule-prompt kv-schedule-prompt-compact"
                              onClick={() => openTaskDetail(task.id)}
                            >
                              {task.prompt}
                            </p>
                          )}
                        </div>
                        <div className="kv-task-card-side">
                          {running ? (
                            <IconButton
                              size="sm"
                              variant="ghost"
                              disabled={busy !== null}
                              label={`${t.chatSchedulesCancelRun} · ${task.name}`}
                              onClick={() => { void cancelRun(task.id, running.id) }}
                            >
                              <Square size={13} strokeWidth={1.8} />
                            </IconButton>
                          ) : (
                            <IconButton
                              size="sm"
                              variant="ghost"
                              className="kv-task-card-reveal"
                              disabled={busy !== null}
                              label={`${t.chatSchedulesRunNow} · ${task.name}`}
                              onClick={() => { void mutate(task.id, () => api.scheduledTaskRunNow(task.id)) }}
                            >
                              <Play size={14} strokeWidth={1.75} />
                            </IconButton>
                          )}
                          <Toggle
                            checked={task.enabled}
                            disabled={busy !== null}
                            ariaLabel={`${t.chatSchedulesEnabled} · ${task.name}`}
                            onChange={enabled => { void mutate(task.id, () => api.scheduledTaskSetEnabled(task.id, enabled)) }}
                          />
                          <IconButton
                            size="sm"
                            variant="ghost"
                            label={`${t.chatTasksMore} · ${task.name}`}
                            onClick={event => { const rect = event.currentTarget.getBoundingClientRect(); setMenu({ task, left: rect.right - 184, top: rect.bottom + 4 }) }}
                          >
                            <MoreHorizontal size={16} strokeWidth={1.75} />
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
      {modals}
    </>
  )
  return renderList(body, () => setEditor({ task: null }))
}
