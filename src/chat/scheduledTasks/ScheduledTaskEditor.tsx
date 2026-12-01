import { useEffect, useId, useRef, useState } from 'react'
import { ArrowUpRight, CalendarClock, Check, History, Info, MessageSquare, Plus, Trash2 } from 'lucide-react'
import { api } from '../../api/tauri'
import type { ScheduleRule as ScheduledTaskSchedule, ScheduledTask, ScheduledTaskRun, ScheduledTaskTarget } from '../../api/scheduledTaskContracts'
import { Button } from '../../components/Button'
import { confirmDialog } from '../../components/dialogQueue'
import { useLang, useT } from '../../components/i18n'
import { Input, SearchInput, Select, TextArea, Toggle } from '../../settings/public/controls'
import { chatApi } from '../api'
import { ScheduledRuntimeFields } from './ScheduledRuntimeFields'
import type { ChatProject, ConversationListItem, ConversationSearchHit } from '../types'
import { ScheduleDialog } from './ScheduleDialog'
import { clockTime, formatScheduleTime, friendlyScheduleTime, scheduledConversationCli, scheduleTimezone, weekdayLabels } from './scheduleSummary'

function defaultSchedule(kind: ScheduledTaskSchedule['kind']): ScheduledTaskSchedule {
  switch (kind) {
    case 'once': return { kind, at: Math.floor(Date.now() / 1000) + 3600 }
    case 'interval': return { kind, minutes: 30 }
    case 'daily': return { kind, hour: 9, minute: 0 }
    case 'weekly': return { kind, weekdays: [1], hour: 9, minute: 0 }
    case 'monthly': return { kind, days: [1], hour: 9, minute: 0 }
    case 'yearly': return { kind, month: 1, day: 1, hour: 9, minute: 0 }
    case 'cron': return { kind, expr: '0 9 * * 1-5' }
    case 'webhook': return { kind }
  }
}

function localDateTime(at: number): string {
  const date = new Date(at * 1000)
  if (!Number.isFinite(date.getTime())) return ''
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}T${clockTime(date.getHours(), date.getMinutes())}`
}

function parseClockTime(value: string): { hour: number; minute: number } | null {
  const match = /^(\d{2}):(\d{2})$/.exec(value.trim())
  if (!match) return null
  const hour = Number(match[1])
  const minute = Number(match[2])
  if (!Number.isInteger(hour) || !Number.isInteger(minute) || hour < 0 || hour > 23 || minute < 0 || minute > 59) {
    return null
  }
  return { hour, minute }
}

function parseIntervalMinutes(value: string, unit: string): number | null {
  if (!value.trim()) return null
  const parsed = Number(value)
  if (!Number.isFinite(parsed) || parsed <= 0) return null
  const minutes = Math.round(parsed * (unit === 'hours' ? 60 : 1))
  return Math.max(1, Math.min(525600, minutes))
}

type ConversationChoice = Pick<ConversationListItem, 'id' | 'title' | 'project_id' | 'projectId' | 'folder' | 'updated_at' | 'agent_runtime' | 'agentRuntime'>

export type RegisterTaskLeaveGuard = (guard: (() => Promise<boolean>) | null) => void

function TaskHistory({ taskId, onOpenConversation }: { taskId: string; onOpenConversation: (id: string) => void }) {
  const t = useT()
  const lang = useLang()
  const [runs, setRuns] = useState<ScheduledTaskRun[] | null>(null)
  const [error, setError] = useState('')
  const [page, setPage] = useState(0)
  const [deleting, setDeleting] = useState<string | null>(null)
  useEffect(() => {
    let disposed = false
    let generation = 0
    const reload = async () => {
      const current = ++generation
      try {
        const items = await api.scheduledTaskRuns(taskId)
        if (!disposed && current === generation) { setRuns(items); setError('') }
      } catch (err) { if (!disposed && current === generation) setError(String(err)) }
    }
    void reload()
    const listener = api.onScheduledTasksChanged(event => { if (event.taskId === taskId) void reload() })
    return () => { disposed = true; void listener.then(unlisten => unlisten()) }
  }, [taskId])
  const pages = Math.max(1, Math.ceil((runs?.length ?? 0) / 8))
  const currentPage = Math.min(page, pages - 1)
  const labels: Record<ScheduledTaskRun['status'], string> = {
    queued: t.chatSchedulesQueued, running: t.chatSchedulesRunning, succeeded: t.chatSchedulesSucceeded,
    failed: t.chatSchedulesFailed, skipped: t.chatSchedulesSkipped, interrupted: t.chatSchedulesInterrupted,
  }
  const pillTone: Record<ScheduledTaskRun['status'], string> = {
    queued: 'is-queued', running: 'is-running', succeeded: 'is-succeeded',
    failed: 'is-failed', skipped: 'is-muted', interrupted: 'is-muted',
  }
  const remove = async (run: ScheduledTaskRun) => {
    if (!await confirmDialog({ message: t.chatSchedulesRunDeleteConfirm, confirmLabel: t.dialogDelete, danger: true })) return
    setDeleting(run.id)
    try {
      await api.scheduledTaskRunDelete(taskId, run.id)
      setRuns(items => items?.filter(item => item.id !== run.id) ?? null)
    } catch (err) { setError(String(err)) }
    finally { setDeleting(null) }
  }
  return <div className="kv-task-dialog-body custom-scrollbar">
    {error && <p role="alert" className="mb-3 text-xs text-[var(--danger)]">{error}</p>}
    {!runs ? <p className="text-sm text-[var(--text-muted)]">{t.chatSchedulesLoading}</p>
      : runs.length === 0 ? (
        <div className="kv-task-history-empty">
          <span className="kv-tasks-empty-icon" aria-hidden="true"><History size={20} strokeWidth={1.6} /></span>
          <p className="m-0">{t.chatSchedulesHistoryEmpty}</p>
        </div>
      ) : (
        <>
          <div className="kv-task-history-list">
            {runs.slice(currentPage * 8, (currentPage + 1) * 8).map(run => {
              const duration = run.startedAt !== null && run.finishedAt !== null ? Math.max(0, run.finishedAt - run.startedAt) : null
              return (
                <article key={run.id} className="kv-task-history-card">
                  <div className="kv-task-history-head">
                    <div className="flex items-center gap-2">
                      <span className={`kv-task-pill ${pillTone[run.status]}`}>
                        <span className="kv-task-pill-dot" aria-hidden="true" />
                        {labels[run.status]}
                      </span>
                      <span className="kv-task-pill is-muted">
                        {run.trigger === 'webhook' ? 'Webhook' : run.trigger === 'manual' ? t.chatSchedulesTriggerManual : t.chatSchedulesTriggerSchedule}
                      </span>
                    </div>
                    <span className="text-xs tabular-nums text-[var(--text-muted)]" title={`${t.chatSchedulesScheduledAt}: ${formatScheduleTime(run.scheduledAt, lang)}`}>
                      {formatScheduleTime(run.startedAt ?? run.createdAt, lang)}
                      {duration !== null && <> · {duration}{t.chatSchedulesSeconds}</>}
                    </span>
                  </div>
                  {run.error && <p className="kv-task-history-error">{run.error}</p>}
                  <div className="kv-task-history-foot">
                    {run.conversationId ? (
                      <Button size="sm" variant="ghost" onClick={() => onOpenConversation(run.conversationId!)}>
                        {t.chatSchedulesOpenConversation}
                        <ArrowUpRight size={13} />
                      </Button>
                    ) : <span />}
                    {run.status !== 'queued' && run.status !== 'running' && (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={deleting !== null}
                        onClick={() => { void remove(run) }}
                        aria-label={`${t.dialogDelete} · ${formatScheduleTime(run.createdAt, lang)}`}
                      >
                        <Trash2 size={13} />
                        {t.dialogDelete}
                      </Button>
                    )}
                  </div>
                </article>
              )
            })}
          </div>
          {pages > 1 && (
            <nav className="mt-4 flex items-center justify-between gap-2" aria-label={t.chatSchedulesHistory}>
              <Button size="sm" disabled={currentPage === 0} onClick={() => setPage(currentPage - 1)}>{t.chatSchedulesPreviousPage}</Button>
              <span className="text-xs tabular-nums text-[var(--text-muted)]">
                {t.chatSchedulesPage.replace('{page}', String(currentPage + 1)).replace('{pages}', String(pages))}
              </span>
              <Button size="sm" disabled={currentPage + 1 >= pages} onClick={() => setPage(currentPage + 1)}>{t.chatSchedulesNextPage}</Button>
            </nav>
          )}
        </>
      )}
  </div>
}

export function ScheduledTaskEditor({ task, template, onClose, onSaved, initialTab = 'settings', onOpenConversation, registerLeaveGuard }: {
  task: ScheduledTask | null
  template?: { name: string; prompt: string; schedule: ScheduledTaskSchedule }
  onClose: () => void
  onSaved: () => void
  initialTab?: 'settings' | 'history'
  onOpenConversation?: (id: string) => void
  registerLeaveGuard?: RegisterTaskLeaveGuard
}) {
  const t = useT()
  const lang = useLang()
  const [name, setName] = useState(task?.name ?? template?.name ?? '')
  const [prompt, setPrompt] = useState(task?.prompt ?? template?.prompt ?? '')
  const [schedule, setSchedule] = useState<ScheduledTaskSchedule>(task?.schedule ?? template?.schedule ?? defaultSchedule('daily'))
  const [intervalUnit, setIntervalUnit] = useState(() => {
    const initial = task?.schedule ?? template?.schedule
    return initial?.kind === 'interval' && initial.minutes >= 60 && initial.minutes % 60 === 0 ? 'hours' : 'minutes'
  })
  const [targetKind, setTargetKind] = useState<ScheduledTaskTarget['kind']>(task ? 'conversation' : 'newConversation')
  const [newTarget, setNewTarget] = useState<Extract<ScheduledTaskTarget, { kind: 'newConversation' }>>({ kind: 'newConversation' })
  const [existingTarget, setExistingTarget] = useState<Extract<ScheduledTaskTarget, { kind: 'conversation' }>>(
    { kind: 'conversation', conversationId: task?.conversationId ?? '' },
  )
  const [enabled, setEnabled] = useState(task?.enabled ?? true)
  const [projects, setProjects] = useState<ChatProject[]>([])
  const [query, setQuery] = useState('')
  const [results, setResults] = useState<{ query: string; items: ConversationSearchHit[] } | null>(null)
  const [selectedConversation, setSelectedConversation] = useState<ConversationChoice | null>(null)
  const [choosingConversation, setChoosingConversation] = useState(false)
  const [searchError, setSearchError] = useState('')
  const [preview, setPreview] = useState<{ schedule: ScheduledTaskSchedule; times: number[]; error: string } | null>(null)
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const [tab, setTab] = useState(initialTab)
  const [submitted, setSubmitted] = useState(false)
  const fieldId = useId()
  const savedId = useRef(task?.id)
  const scheduleDrafts = useRef<Partial<Record<ScheduledTaskSchedule['kind'], ScheduledTaskSchedule>>>({})
  const target = targetKind === 'newConversation' ? newTarget : existingTarget
  const signature = JSON.stringify({ name, prompt, schedule, target, enabled })
  const baseline = useRef(signature)
  const confirmation = useRef<Promise<boolean> | null>(null)
  const allowLeave = async () => {
    if (saving) return false
    if (signature === baseline.current) return true
    if (!confirmation.current) confirmation.current = confirmDialog({ message: t.chatSchedulesDiscardConfirm, confirmLabel: t.chatSchedulesDiscard, danger: true })
    try {
      const approved = await confirmation.current
      if (approved) baseline.current = signature
      return approved
    } finally { confirmation.current = null }
  }
  const leaveRef = useRef(allowLeave)
  leaveRef.current = allowLeave
  useEffect(() => {
    registerLeaveGuard?.(() => leaveRef.current())
    return () => registerLeaveGuard?.(null)
  }, [registerLeaveGuard])
  const requestClose = async () => { if (await allowLeave()) onClose() }
  const openConversation = async (id: string) => { if (await allowLeave()) { onClose(); onOpenConversation?.(id) } }
  const switchSchedule = (kind: ScheduledTaskSchedule['kind']) => {
    if (kind === schedule.kind) return
    scheduleDrafts.current[schedule.kind] = schedule
    const next = scheduleDrafts.current[kind] ?? defaultSchedule(kind)
    setSchedule(next)
    if (next.kind === 'interval') setIntervalUnit(next.minutes >= 60 && next.minutes % 60 === 0 ? 'hours' : 'minutes')
  }
  const conversationId = existingTarget.conversationId
  const showConversationSearch = targetKind === 'conversation' && (!conversationId || choosingConversation)

  useEffect(() => {
    let cancelled = false
    void chatApi.getProjects().then(items => { if (!cancelled) setProjects(items) })
      .catch(err => { if (!cancelled) setError(String(err)) })
    return () => { cancelled = true }
  }, [])

  useEffect(() => {
    if (!conversationId) return
    let cancelled = false
    void chatApi.getConversationSummaries([conversationId])
      .then(([conversation]) => {
        if (!cancelled) setSelectedConversation(conversation ?? { id: conversationId, title: t.chatSchedulesDeletedConversation, updated_at: 0 })
      })
      .catch(err => { if (!cancelled) setError(String(err)) })
    return () => { cancelled = true }
  }, [conversationId, t.chatSchedulesDeletedConversation])

  useEffect(() => {
    let cancelled = false
    const timer = window.setTimeout(() => {
      void api.scheduledTaskPreview(schedule)
        .then(times => { if (!cancelled) setPreview({ schedule, times, error: '' }) })
        .catch(err => { if (!cancelled) setPreview({ schedule, times: [], error: String(err) }) })
    }, 300)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [schedule])

  useEffect(() => {
    if (!showConversationSearch) return
    let cancelled = false
    setResults(null)
    setSearchError('')
    const timer = window.setTimeout(() => {
      const search = query.trim()
        ? chatApi.searchConversations(query, 20)
        : chatApi.getConversations(0, 20)
      void search.then(items => { if (!cancelled) setResults({ query, items }) })
        .catch(err => { if (!cancelled) setSearchError(String(err)) })
    }, 300)
    return () => { cancelled = true; window.clearTimeout(timer) }
  }, [query, showConversationSearch])

  const previewReady = preview?.schedule === schedule
  const canSave = !saving && previewReady && !preview?.error
  const nameError = submitted && !name.trim() ? t.chatSchedulesNameRequired : ''
  const promptError = submitted && !prompt.trim() ? t.chatSchedulesPromptRequired : ''
  const targetError = submitted && target.kind === 'conversation' && !target.conversationId ? t.chatSchedulesConversationRequired : ''
  const save = async (run = false) => {
    if (!canSave) return
    setSubmitted(true)
    if (!name.trim() || !prompt.trim() || (target.kind === 'conversation' && !target.conversationId)) { setTab('settings'); return }
    setSaving(true)
    setError('')
    try {
      const saved = await api.scheduledTaskSave({ id: savedId.current, name, prompt, schedule, target, enabled })
      savedId.current = saved.id
      const boundTarget = { kind: 'conversation' as const, conversationId: saved.conversationId }
      setExistingTarget(boundTarget)
      setTargetKind('conversation')
      setChoosingConversation(false)
      baseline.current = JSON.stringify({ name, prompt, schedule, target: boundTarget, enabled })
      if (run) await api.scheduledTaskRunNow(saved.id)
      onSaved()
    } catch (err) { setError(String(err)) }
    finally { setSaving(false) }
  }
  const weekdayNames = weekdayLabels(t)
  const scheduleKinds: { kind: ScheduledTaskSchedule['kind']; label: string }[] = [
    { kind: 'once', label: t.chatSchedulesOnce }, { kind: 'daily', label: t.chatSchedulesDaily },
    { kind: 'weekly', label: t.chatSchedulesWeekly }, { kind: 'monthly', label: t.chatSchedulesMonthly },
    { kind: 'yearly', label: t.chatSchedulesYearly }, { kind: 'interval', label: t.chatSchedulesInterval },
    { kind: 'cron', label: t.chatSchedulesCron },
    ...(schedule.kind === 'webhook' ? [{ kind: 'webhook' as const, label: 'Webhook' }] : []),
  ]
  const conversationLocation = (conversation: ConversationChoice) => {
    const projectId = conversation.project_id ?? conversation.projectId
    const location = projects.find(project => project.id === projectId)?.name ?? conversation.folder ?? t.chatSchedulesNoProject
    return [location, scheduledConversationCli(conversation)].filter(Boolean).join(' · ')
  }
  const selected = selectedConversation?.id === conversationId ? selectedConversation : null
  const searchReady = results?.query === query

  const headerTabs = task ? (
    <div className="kv-seg shrink-0" role="tablist" aria-label={t.chatSchedulesEdit}>
      {(['settings', 'history'] as const).map(value => (
        <button
          key={value}
          type="button"
          role="tab"
          id={`${fieldId}-${value}`}
          aria-selected={tab === value}
          aria-controls={`${fieldId}-panel`}
          className={tab === value ? 'active' : ''}
          disabled={saving}
          onClick={() => setTab(value)}
        >
          {value === 'settings' ? t.chatSchedulesSettings : t.chatSchedulesHistory}
        </button>
      ))}
    </div>
  ) : undefined

  const projectField = (
    <div className="kv-task-field">
      <span className="kv-task-field-label">{t.chatSchedulesProject}</span>
      <Select
        value={newTarget.projectId ?? ''}
        ariaLabel={t.chatSchedulesProject}
        onChange={projectId => {
          if (projectId === (newTarget.projectId ?? '')) return
          const runtime = newTarget.agentRuntime
          setNewTarget({
            ...newTarget,
            projectId: projectId || null,
            agentRuntime: runtime?.kind === 'external'
              ? { ...runtime, externalModel: null, externalReasoning: null, externalServiceTier: null }
              : runtime,
          })
        }}
        options={[{ value: '', label: t.chatSchedulesNoProject }, ...projects.map(project => ({ value: project.id, label: project.name }))]}
      />
      {newTarget.agentRuntime?.kind === 'external' && (
        <span className="kv-task-field-hint">{t.chatSchedulesProjectCliDefaults}</span>
      )}
    </div>
  )

  return <ScheduleDialog title={task ? t.chatSchedulesEdit : t.chatSchedulesNew} headerExtra={headerTabs} onClose={() => { void requestClose() }} width={660}>
    {tab === 'history' && task ? (
      <div id={`${fieldId}-panel`} role="tabpanel" aria-labelledby={`${fieldId}-history`} className="flex min-h-0 flex-1 flex-col overflow-hidden">
        <TaskHistory taskId={task.id} onOpenConversation={id => { void openConversation(id) }} />
      </div>
    ) : (
      <form
        id={`${fieldId}-panel`}
        role={task ? 'tabpanel' : undefined}
        aria-labelledby={task ? `${fieldId}-settings` : undefined}
        className="flex min-h-0 flex-1 flex-col overflow-hidden"
        onSubmit={event => { event.preventDefault(); void save() }}
      >
        <div className="kv-task-dialog-body custom-scrollbar">
          <fieldset disabled={saving} className="kv-task-form-sections m-0 min-w-0 border-0 p-0">
            {/* Section 1: Name & Prompt */}
            <div className="kv-task-form-group">
              <div className="kv-task-field">
                <label className="kv-task-field-label" htmlFor={`${fieldId}-name`}>{t.chatSchedulesName}</label>
                <Input
                  id={`${fieldId}-name`}
                  autoFocus
                  value={name}
                  onChange={setName}
                  placeholder={t.chatSchedulesNamePlaceholder}
                  aria-invalid={Boolean(nameError)}
                  aria-describedby={nameError ? `${fieldId}-name-error` : undefined}
                />
                {nameError && <p id={`${fieldId}-name-error`} className="kv-task-field-error" role="alert">{nameError}</p>}
              </div>

              <div className="kv-task-field">
                <label className="kv-task-field-label" htmlFor={`${fieldId}-prompt`}>{t.chatSchedulesPrompt}</label>
                <TextArea
                  id={`${fieldId}-prompt`}
                  value={prompt}
                  onChange={setPrompt}
                  rows={3}
                  maxRows={7}
                  placeholder={t.chatSchedulesPromptPlaceholder}
                  aria-invalid={Boolean(promptError)}
                  aria-describedby={promptError ? `${fieldId}-prompt-error` : undefined}
                  onKeyDown={event => { if ((event.metaKey || event.ctrlKey) && event.key === 'Enter' && !event.nativeEvent.isComposing) { event.preventDefault(); void save() } }}
                />
                {promptError && <p id={`${fieldId}-prompt-error`} className="kv-task-field-error" role="alert">{promptError}</p>}
              </div>
            </div>

            {/* Section 2: Schedule */}
            <div className="kv-task-field">
              <span className="kv-task-field-label">{t.chatSchedulesSchedule}</span>
              <div className="kv-task-panel">
                <div className="kv-task-panel-body">
                  <div className="kv-seg w-fit flex-wrap" role="group" aria-label={t.chatSchedulesSchedule}>
                    {scheduleKinds.map(({ kind, label }) => (
                      <button
                        key={kind}
                        type="button"
                        aria-pressed={schedule.kind === kind}
                        onClick={() => switchSchedule(kind)}
                        className={schedule.kind === kind ? 'active' : ''}
                      >
                        {label}
                      </button>
                    ))}
                  </div>

                  {schedule.kind === 'once' && (
                    <div className="kv-task-field max-w-[260px]">
                      <label className="kv-task-field-label" htmlFor={`${fieldId}-once`}>{t.chatSchedulesDateTime}</label>
                      <Input
                        id={`${fieldId}-once`}
                        type="datetime-local"
                        value={localDateTime(schedule.at)}
                        aria-label={t.chatSchedulesDateTime}
                        onChange={value => setSchedule({ ...schedule, at: value ? Math.floor(new Date(value).getTime() / 1000) : 0 })}
                      />
                    </div>
                  )}

                  {schedule.kind === 'interval' && (
                    <div className="kv-task-field">
                      <span className="kv-task-field-label">{t.chatSchedulesInterval}</span>
                      <div className="kv-task-grid-2 max-w-[320px]">
                        <Input
                          type="number"
                          min={intervalUnit === 'hours' ? 1 / 60 : 1}
                          max={intervalUnit === 'hours' ? 8760 : 525600}
                          step={intervalUnit === 'hours' ? 'any' : 1}
                          value={String(intervalUnit === 'hours' ? schedule.minutes / 60 : schedule.minutes)}
                          aria-label={intervalUnit === 'hours' ? t.chatSchedulesHours : t.chatSchedulesMinutes}
                          onChange={value => {
                            const minutes = parseIntervalMinutes(value, intervalUnit)
                            if (minutes !== null) setSchedule({ ...schedule, minutes })
                          }}
                        />
                        <Select
                          value={intervalUnit}
                          onChange={setIntervalUnit}
                          ariaLabel={t.chatSchedulesInterval}
                          options={[{ value: 'minutes', label: t.chatSchedulesMinutes }, { value: 'hours', label: t.chatSchedulesHours }]}
                        />
                      </div>
                    </div>
                  )}

                  {schedule.kind === 'daily' && (
                    <div className="kv-task-field max-w-[168px]">
                      <label className="kv-task-field-label" htmlFor={`${fieldId}-time`}>{t.chatSchedulesTime}</label>
                      <Input
                        id={`${fieldId}-time`}
                        type="time"
                        value={clockTime(schedule.hour, schedule.minute)}
                        aria-label={t.chatSchedulesTime}
                        onChange={value => {
                          const parsed = parseClockTime(value)
                          if (parsed) setSchedule({ ...schedule, ...parsed })
                        }}
                      />
                    </div>
                  )}

                  {schedule.kind === 'weekly' && (
                    <>
                      <div className="kv-task-field">
                        <span className="kv-task-field-label">{t.chatSchedulesWeekdays}</span>
                        <div className="kv-task-weekdays" role="group" aria-label={t.chatSchedulesWeekdays}>
                          {[1, 2, 3, 4, 5, 6, 0].map(day => (
                            <button
                              key={day}
                              type="button"
                              aria-label={weekdayNames[day]}
                              aria-pressed={schedule.weekdays.includes(day)}
                              className="kv-task-day-pill"
                              onClick={() => setSchedule({
                                ...schedule,
                                weekdays: schedule.weekdays.includes(day)
                                  ? schedule.weekdays.filter(value => value !== day)
                                  : [...schedule.weekdays, day],
                              })}
                            >
                              {lang === 'zh' ? weekdayNames[day].replace('周', '') : weekdayNames[day].slice(0, 3)}
                            </button>
                          ))}
                        </div>
                      </div>
                      <div className="kv-task-field max-w-[168px]">
                        <label className="kv-task-field-label" htmlFor={`${fieldId}-time`}>{t.chatSchedulesTime}</label>
                        <Input
                          id={`${fieldId}-time`}
                          type="time"
                          value={clockTime(schedule.hour, schedule.minute)}
                          aria-label={t.chatSchedulesTime}
                          onChange={value => {
                          const parsed = parseClockTime(value)
                          if (parsed) setSchedule({ ...schedule, ...parsed })
                        }}
                        />
                      </div>
                    </>
                  )}

                  {schedule.kind === 'monthly' && (
                    <>
                      <div className="kv-task-field max-w-[168px]">
                        <label className="kv-task-field-label" htmlFor={`${fieldId}-time`}>{t.chatSchedulesTime}</label>
                        <Input
                          id={`${fieldId}-time`}
                          type="time"
                          value={clockTime(schedule.hour, schedule.minute)}
                          aria-label={t.chatSchedulesTime}
                          onChange={value => {
                          const parsed = parseClockTime(value)
                          if (parsed) setSchedule({ ...schedule, ...parsed })
                        }}
                        />
                      </div>
                      <div className="kv-task-field">
                        <span className="kv-task-field-label">{t.chatSchedulesMonthDays}</span>
                        <div className="kv-task-month-grid" role="group" aria-label={t.chatSchedulesMonthDays}>
                          {Array.from({ length: 31 }, (_, index) => index + 1).map(day => (
                            <button
                              key={day}
                              type="button"
                              className="kv-task-day-pill"
                              aria-pressed={schedule.days.includes(day)}
                              onClick={() => setSchedule({
                                ...schedule,
                                days: schedule.days.includes(day)
                                  ? schedule.days.filter(value => value !== day)
                                  : [...schedule.days, day],
                              })}
                            >
                              {day}
                            </button>
                          ))}
                        </div>
                      </div>
                    </>
                  )}

                  {schedule.kind === 'yearly' && (
                    <div className="kv-task-grid-3">
                      <div className="kv-task-field">
                        <span className="kv-task-field-label">{t.chatSchedulesMonth}</span>
                        <Select
                          value={String(schedule.month)}
                          ariaLabel={t.chatSchedulesMonth}
                          onChange={value => setSchedule({ ...schedule, month: Number(value) })}
                          options={Array.from({ length: 12 }, (_, index) => ({
                            value: String(index + 1),
                            label: t.chatSchedulesMonthOption.replace('{month}', String(index + 1)),
                          }))}
                        />
                      </div>
                      <div className="kv-task-field">
                        <span className="kv-task-field-label">{t.chatSchedulesDay}</span>
                        <Select
                          value={String(schedule.day)}
                          ariaLabel={t.chatSchedulesDay}
                          onChange={value => setSchedule({ ...schedule, day: Number(value) })}
                          options={Array.from({ length: 31 }, (_, index) => ({
                            value: String(index + 1),
                            label: t.chatSchedulesDayOption.replace('{day}', String(index + 1)),
                          }))}
                        />
                      </div>
                      <div className="kv-task-field">
                        <label className="kv-task-field-label" htmlFor={`${fieldId}-time`}>{t.chatSchedulesTime}</label>
                        <Input
                          id={`${fieldId}-time`}
                          type="time"
                          value={clockTime(schedule.hour, schedule.minute)}
                          aria-label={t.chatSchedulesTime}
                          onChange={value => {
                          const parsed = parseClockTime(value)
                          if (parsed) setSchedule({ ...schedule, ...parsed })
                        }}
                        />
                      </div>
                    </div>
                  )}

                  {schedule.kind === 'cron' && (
                    <div className="kv-task-field">
                      <label className="kv-task-field-label" htmlFor={`${fieldId}-cron`}>{t.chatSchedulesCron}</label>
                      <Input
                        id={`${fieldId}-cron`}
                        mono
                        value={schedule.expr}
                        onChange={expr => setSchedule({ ...schedule, expr })}
                        aria-label={t.chatSchedulesCron}
                      />
                      <p className="kv-task-field-hint font-mono">{t.chatSchedulesCronHint}</p>
                    </div>
                  )}
                </div>

                <div className="kv-task-panel-foot" aria-live="polite" aria-busy={!previewReady}>
                  <div className="kv-task-preview-line">
                    <CalendarClock size={14} strokeWidth={1.75} className="mt-0.5 shrink-0" aria-hidden="true" />
                    {!previewReady ? <p>{t.chatSchedulesPreviewPending}</p>
                      : preview.error ? <p role="alert" className="break-words whitespace-pre-wrap text-[var(--danger)]">{preview.error}</p>
                      : preview.times.length === 0 ? <p>{t.chatSchedulesPreviewEmpty}</p>
                      : <p>{t.chatSchedulesPreview}{lang === 'zh' ? '：' : ': '}{preview.times.slice(0, 3)
                        .map(time => friendlyScheduleTime(time, t, lang)).join(lang === 'zh' ? '、' : ', ')}{preview.times.length > 3 && '…'}</p>}
                  </div>
                  {schedule.kind !== 'interval' && (
                    <span className="kv-task-tz-badge">{t.chatSchedulesLocalTimezone} {scheduleTimezone(previewReady ? preview.times[0] ?? null : null)}</span>
                  )}
                </div>
              </div>
            </div>

            {/* Section 3: Target & Runtime */}
            <div className="kv-task-field">
              <span className="kv-task-field-label">{t.chatSchedulesTarget}</span>
              {!task && (
                <div className="kv-task-target-cards" role="group" aria-label={t.chatSchedulesTarget}>
                  {[
                    { kind: 'newConversation' as const, label: t.chatSchedulesNewConversation, hint: t.chatSchedulesNewConversationHint, Icon: Plus },
                    { kind: 'conversation' as const, label: t.chatSchedulesExistingConversation, hint: t.chatSchedulesExistingConversationHint, Icon: MessageSquare },
                  ].map(({ kind, label, hint, Icon }) => (
                    <button
                      key={kind}
                      type="button"
                      aria-pressed={targetKind === kind}
                      onClick={() => setTargetKind(kind)}
                      className="kv-task-target-card"
                    >
                      <span className="kv-task-target-card-head">
                        <Icon size={15} strokeWidth={1.75} className="kv-task-target-card-icon shrink-0" aria-hidden="true" />
                        <span className="flex-1">{label}</span>
                        {targetKind === kind && <Check size={14} strokeWidth={2.2} className="shrink-0 text-[var(--accent)]" aria-hidden="true" />}
                      </span>
                      <span className="kv-task-target-card-hint">{hint}</span>
                    </button>
                  ))}
                </div>
              )}

              <div className="kv-task-panel mt-1">
                <div className="kv-task-panel-body">
                  {targetKind === 'newConversation' ? (
                    <ScheduledRuntimeFields target={newTarget} onChange={setNewTarget} projectField={projectField} />
                  ) : (
                    <div className="kv-task-field">
                      <span className="kv-task-field-label">{t.chatSchedulesChooseConversation}</span>
                      {conversationId && (
                        <div className="kv-task-conv-selected">
                          <MessageSquare size={15} strokeWidth={1.75} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
                          <div className="min-w-0 flex-1">
                            <p className="m-0 truncate text-[13px] font-medium text-[var(--text)]">{selected?.title || conversationId}</p>
                            {selected && <p className="m-0 mt-0.5 truncate text-[11.5px] text-[var(--text-muted)]">{conversationLocation(selected)}</p>}
                          </div>
                          {onOpenConversation && (
                            <Button size="sm" variant="ghost" onClick={() => { void openConversation(conversationId) }}>
                              {t.chatSchedulesOpenConversation}
                            </Button>
                          )}
                          <Button size="sm" variant="ghost" onClick={() => setChoosingConversation(true)}>
                            {t.chatSchedulesChangeConversation}
                          </Button>
                        </div>
                      )}
                      {showConversationSearch && (
                        <>
                          <SearchInput
                            value={query}
                            onChange={setQuery}
                            clearLabel={lang === 'zh' ? '清除搜索' : 'Clear search'}
                            placeholder={t.chatSchedulesSearchConversation}
                            aria-label={t.chatSchedulesSearchConversation}
                            aria-invalid={Boolean(targetError)}
                            aria-describedby={targetError ? `${fieldId}-target-error` : undefined}
                          />
                          <div className="kv-task-conv-list custom-scrollbar" aria-busy={!searchReady && !searchError}>
                            {searchReady && results.items.map(conversation => (
                              <button
                                key={conversation.id}
                                type="button"
                                aria-pressed={conversationId === conversation.id}
                                className="kv-task-conv-option"
                                onClick={() => {
                                  setSelectedConversation(conversation)
                                  setExistingTarget({ kind: 'conversation', conversationId: conversation.id })
                                  setChoosingConversation(false)
                                }}
                              >
                                <MessageSquare size={14} strokeWidth={1.75} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
                                <span className="min-w-0 flex-1">
                                  <span className="block truncate text-[13px] font-medium text-[var(--text)]">{conversation.title}</span>
                                  <span className="block truncate text-[11.5px] text-[var(--text-muted)]">
                                    {conversationLocation(conversation)} · {friendlyScheduleTime(conversation.updated_at, t, lang)}
                                  </span>
                                </span>
                                {conversationId === conversation.id && (
                                  <Check size={14} strokeWidth={2.2} className="shrink-0 text-[var(--accent)]" aria-hidden="true" />
                                )}
                              </button>
                            ))}
                            {!searchError && (
                              !searchReady ? (
                                <p className="px-2.5 py-2 text-xs text-[var(--text-muted)]">{t.chatSchedulesLoading}</p>
                              ) : results.items.length === 0 && (
                                <p className="px-2.5 py-2 text-xs text-[var(--text-muted)]">{t.chatSchedulesNoConversations}</p>
                              )
                            )}
                          </div>
                          {searchError && <p className="kv-task-field-error break-words whitespace-pre-wrap" role="alert">{searchError}</p>}
                        </>
                      )}
                      {targetError && <p id={`${fieldId}-target-error`} className="kv-task-field-error" role="alert">{targetError}</p>}
                    </div>
                  )}
                </div>
              </div>

              <p className="kv-task-note mt-1">
                <Info size={13} strokeWidth={1.75} aria-hidden="true" />
                <span>{t.chatSchedulesApprovalNote}</span>
              </p>
            </div>
          </fieldset>
        </div>

        <footer className="kv-task-dialog-footer">
          {error && <p className="mb-2.5 break-words whitespace-pre-wrap text-xs text-[var(--danger)]" role="alert">{error}</p>}
          <div className="kv-task-dialog-footer-bar">
            <div className="kv-task-enable-label">
              <Toggle checked={enabled} onChange={setEnabled} disabled={saving} ariaLabel={t.chatSchedulesEnabled} />
              <span>{t.chatSchedulesEnabled}</span>
            </div>
            <div className="flex items-center gap-2">
              <Button variant="ghost" onClick={() => { void requestClose() }} disabled={saving}>{t.cancel}</Button>
              <Button disabled={!canSave} onClick={() => { void save(true) }}>{t.chatSchedulesSaveAndRun}</Button>
              <Button type="submit" variant="primary" disabled={!canSave}>{t.save}</Button>
            </div>
          </div>
        </footer>
      </form>
    )}
  </ScheduleDialog>
}
