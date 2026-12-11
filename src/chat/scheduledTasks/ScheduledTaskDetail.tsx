import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  AlertCircle,
  AlertTriangle,
  ArrowLeft,
  ArrowUpRight,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  History,
  Link2,
  Play,
  RefreshCw,
  Square,
  SquarePen,
  Terminal,
  Trash2,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type {
  ScheduledTask,
  ScheduledTaskRun,
  ScheduledTaskWebhookStatus,
} from '../../api/scheduledTaskContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { notifyError } from '../../components/appNoticeStore'
import { Button, IconButton } from '../../components/Button'
import { confirmDialog } from '../../components/dialogQueue'
import { useLang, useT } from '../../components/i18n'
import { Toggle } from '../../settings/public/controls'
import { ChatMarkdown } from '../ChatMarkdown'
import { conversationHash } from '../chatRoutes'
import {
  clearRememberedWebhookUrl,
  formatCostUsd,
  formatGraceMinutes,
  formatPrecheckTimeout,
  formatRelativeScheduleTime,
  formatScheduleTime,
  formatTokensCompact,
  friendlyScheduleTime,
  getRememberedWebhookUrl,
  isEventDrivenSchedule,
  rememberWebhookUrl,
  runListedAt,
  runStatusLabel,
  runStatusTone,
  runTriggerLabel,
  scheduleSummary,
  scheduleTimezone,
} from './scheduleSummary'

export interface TaskDestinationSummary {
  title: string
  cli: string
  model?: string
  botId?: string | null
  projectId?: string | null
  projectName?: string
  agentKey?: string
}

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false
  const tag = target.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable
}

export function ScheduledTaskDetail({
  task,
  liveRun,
  destination,
  initialRunId = null,
  busy,
  onBack,
  onEdit,
  onOpenConversation,
  onRunNow,
  onCancelRun,
  onToggleEnabled,
  onDelete,
}: {
  task: ScheduledTask
  liveRun?: ScheduledTaskRun
  destination?: TaskDestinationSummary | null
  initialRunId?: string | null
  busy: boolean
  onBack: () => void
  onEdit: () => void
  onOpenConversation: (id: string) => void
  onRunNow: () => void
  onCancelRun: (runId: string) => void
  onToggleEnabled: (enabled: boolean) => void
  onDelete: () => void
}) {
  const t = useT()
  const lang = useLang()
  const [runs, setRuns] = useState<ScheduledTaskRun[] | null>(null)
  const [runsError, setRunsError] = useState('')
  const [selectedRunId, setSelectedRunId] = useState<string | null>(initialRunId)
  const [showAllRuns, setShowAllRuns] = useState(false)
  const [promptExpanded, setPromptExpanded] = useState(false)
  const [deletingRunId, setDeletingRunId] = useState<string | null>(null)

  const [webhookStatus, setWebhookStatus] = useState<ScheduledTaskWebhookStatus | null>(null)
  const [webhookUrl, setWebhookUrl] = useState<string | null>(() => getRememberedWebhookUrl(task.id, task.revision))
  const [webhookBusy, setWebhookBusy] = useState(false)
  const [copiedUrl, setCopiedUrl] = useState(false)

  useEffect(() => {
    setSelectedRunId(initialRunId)
  }, [initialRunId, task.id])

  useEffect(() => {
    setWebhookUrl(getRememberedWebhookUrl(task.id, task.revision))
  }, [task.id, task.revision])

  const loadRuns = useCallback(async () => {
    try {
      const items = await api.scheduledTaskRuns(task.id)
      setRuns(items)
      setRunsError('')
    } catch (err) {
      setRunsError(String(err))
    }
  }, [task.id])

  useEffect(() => {
    let disposed = false
    const reload = async () => {
      try {
        const items = await api.scheduledTaskRuns(task.id)
        if (!disposed) {
          setRuns(items)
          setRunsError('')
        }
      } catch (err) {
        if (!disposed) setRunsError(String(err))
      }
    }
    void reload()
    const listener = api.onScheduledTasksChanged(event => {
      if (event.taskId === task.id) void reload()
    })
    return () => {
      disposed = true
      void listener.then(unlisten => unlisten())
    }
  }, [task.id])

  const refreshWebhookStatus = useCallback(async () => {
    if (typeof api.scheduledTaskWebhookStatus !== 'function') return
    try {
      const status = await api.scheduledTaskWebhookStatus(task.id)
      setWebhookStatus(status)
      if (!status.active) {
        clearRememberedWebhookUrl(task.id)
        setWebhookUrl(null)
      }
    } catch {
      // Non-fatal: webhook status check is advisory.
    }
  }, [task.id])

  useEffect(() => {
    if (task.schedule.kind === 'webhook') {
      void refreshWebhookStatus()
    } else {
      setWebhookStatus(null)
    }
  }, [task.schedule.kind, task.revision, task.enabled, refreshWebhookStatus])

  const mergedRuns = useMemo(() => {
    const list = runs ? [...runs] : []
    if (liveRun && !list.some(item => item.id === liveRun.id)) {
      list.unshift(liveRun)
    } else if (liveRun) {
      const index = list.findIndex(item => item.id === liveRun.id)
      if (index >= 0) list[index] = liveRun
    }
    return list
  }, [runs, liveRun])

  const selectedRunIndex = selectedRunId ? mergedRuns.findIndex(run => run.id === selectedRunId) : -1
  const selectedRun = selectedRunIndex >= 0 ? mergedRuns[selectedRunIndex] : null
  const newerRun = selectedRunIndex > 0 ? mergedRuns[selectedRunIndex - 1] : null
  const olderRun = selectedRunIndex >= 0 && selectedRunIndex + 1 < mergedRuns.length ? mergedRuns[selectedRunIndex + 1] : null

  useEffect(() => {
    if (!selectedRun) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.metaKey || event.ctrlKey || event.altKey || isEditableTarget(event.target)) return
      if (document.querySelector('dialog[open]')) return
      if (event.key === 'j' || event.key === 'J') {
        if (olderRun) {
          event.preventDefault()
          setSelectedRunId(olderRun.id)
        }
      } else if (event.key === 'k' || event.key === 'K') {
        if (newerRun) {
          event.preventDefault()
          setSelectedRunId(newerRun.id)
        }
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [selectedRun, olderRun, newerRun])

  const handleIssueWebhook = async () => {
    setWebhookBusy(true)
    try {
      const result = await api.scheduledTaskWebhookIssue(task.id)
      setWebhookStatus(result)
      if (result.url) {
        rememberWebhookUrl(task.id, task.revision, result.url)
        setWebhookUrl(result.url)
      }
    } catch (err) {
      notifyError(String(err))
    } finally {
      setWebhookBusy(false)
    }
  }

  const handleRevokeWebhook = async () => {
    setWebhookBusy(true)
    try {
      await api.scheduledTaskWebhookRevoke(task.id)
      clearRememberedWebhookUrl(task.id)
      setWebhookUrl(null)
      setWebhookStatus({ active: false, url: null, method: 'POST' })
    } catch (err) {
      notifyError(String(err))
    } finally {
      setWebhookBusy(false)
    }
  }

  const handleCopyWebhookUrl = async () => {
    if (!webhookUrl) return
    try {
      await navigator.clipboard.writeText(webhookUrl)
      setCopiedUrl(true)
      window.setTimeout(() => setCopiedUrl(false), 1800)
    } catch (err) {
      notifyError(String(err))
    }
  }

  const handleDeleteRun = async (run: ScheduledTaskRun) => {
    if (!await confirmDialog({ message: t.chatSchedulesRunDeleteConfirm, confirmLabel: t.dialogDelete, danger: true })) return
    setDeletingRunId(run.id)
    try {
      await api.scheduledTaskRunDelete(task.id, run.id)
      if (selectedRunId === run.id) setSelectedRunId(null)
      await loadRuns()
    } catch (err) {
      notifyError(String(err))
    } finally {
      setDeletingRunId(null)
    }
  }

  const runningLive = liveRun && (liveRun.status === 'queued' || liveRun.status === 'running') ? liveRun : null
  const latestRun = mergedRuns[0]
  const lastStatus = latestRun?.status ?? task.lastRunStatus ?? null
  const lastAt = latestRun ? runListedAt(latestRun) : task.lastRunAt
  const usage = task.usageSummary
  const hasUsage = Boolean(usage && (usage.knownRuns > 0 || usage.totalTokens > 0 || usage.pricedRuns > 0))
  const usagePrimary = !hasUsage
    ? t.chatSchedulesNoUsageYet
    : usage!.pricedRuns > 0
      ? formatCostUsd(usage!.costUsd)
      : `${formatTokensCompact(usage!.totalTokens)} tokens`
  const usageDetail = !hasUsage
    ? null
    : `${formatTokensCompact(usage!.totalTokens)} tokens · ${usage!.knownRuns}/${Math.max(task.runCount, mergedRuns.length)} ${lang === 'zh' ? '次有记录' : 'runs'}`

  const ruleText = scheduleSummary(task.schedule, t, lang)
  const hasClockTime = task.schedule.kind !== 'interval' && !isEventDrivenSchedule(task.schedule)
  const tzText = hasClockTime ? scheduleTimezone(task.schedule.kind === 'once' ? task.schedule.at : task.nextRunAt) : ''

  const nextPrimary = task.status === 'completed'
    ? t.chatSchedulesCompleted
    : !task.enabled
      ? t.chatSchedulesDisabled
      : task.schedule.kind === 'webhook'
        ? 'Webhook'
        : task.schedule.kind === 'fileWatch'
          ? t.chatSchedulesFileWatch
          : formatRelativeScheduleTime(task.nextRunAt, lang)
  const nextDetail = task.enabled && task.status === 'active' && task.nextRunAt !== null
    ? `${friendlyScheduleTime(task.nextRunAt, t, lang)} · ${formatScheduleTime(task.nextRunAt, lang)}`
    : null

  if (selectedRun) {
    const duration = selectedRun.startedAt !== null && selectedRun.finishedAt !== null
      ? Math.max(0, selectedRun.finishedAt - selectedRun.startedAt)
      : null
    const triggerLabel = runTriggerLabel(selectedRun.trigger, t)
    const runIsLive = selectedRun.status === 'queued' || selectedRun.status === 'running'
    const runUsage = selectedRun.usage
    const runTokens = runUsage?.totalTokens ?? (runUsage?.inputTokens != null && runUsage?.outputTokens != null ? runUsage.inputTokens + runUsage.outputTokens : null)

    return (
      <div className="kv-tasks-scroll custom-scrollbar">
        <div className="kv-tasks-body-inner kv-task-detail-wrap">
          <nav className="kv-task-breadcrumb" aria-label={t.chatSchedulesHistory}>
            <button type="button" className="kv-task-breadcrumb-btn" onClick={onBack}>
              <ArrowLeft size={13} strokeWidth={1.75} aria-hidden="true" />
              {t.chatSchedulesBackToList}
            </button>
            <span aria-hidden="true">/</span>
            <button type="button" className="kv-task-breadcrumb-btn" onClick={() => setSelectedRunId(null)}>
              {task.name}
            </button>
            <span aria-hidden="true">/</span>
            <span className="truncate text-[var(--text)]">{formatScheduleTime(runListedAt(selectedRun), lang)}</span>
          </nav>

          <header className="kv-task-detail-head">
            <div className="kv-task-detail-title-col">
              <div className="kv-task-detail-title-row">
                <h2>{task.name}</h2>
                <span className={`kv-task-pill ${runStatusTone(selectedRun.status)}`}>
                  <span className="kv-task-pill-dot" aria-hidden="true" />
                  {runStatusLabel(selectedRun.status, selectedRun.skipKind, t)}
                </span>
                <span className="kv-task-pill is-muted">{triggerLabel}</span>
                {(selectedRun.occurrenceCount ?? 1) > 1 && (
                  <span className="kv-task-pill is-muted">
                    {t.chatSchedulesFoldedCount.replace('{count}', String(selectedRun.occurrenceCount))}
                  </span>
                )}
              </div>
              <p className="kv-task-detail-subtitle">
                {selectedRun.scheduledAt !== null && `${t.chatSchedulesScheduledAt}: ${formatScheduleTime(selectedRun.scheduledAt, lang)} · `}
                {t.chatSchedulesStartedAt}: {formatScheduleTime(selectedRun.startedAt ?? selectedRun.createdAt, lang)}
                {duration !== null && ` · ${duration}${t.chatSchedulesSeconds}`}
                {runTokens !== null && ` · ${formatTokensCompact(runTokens)} tokens`}
                {runUsage?.costUsd != null && ` · ${formatCostUsd(runUsage.costUsd)}`}
              </p>
            </div>
            <div className="kv-task-detail-actions">
              {runIsLive ? (
                <Button size="sm" variant="danger" disabled={busy} onClick={() => onCancelRun(selectedRun.id)}>
                  <Square size={13} strokeWidth={1.8} />
                  {t.chatSchedulesCancelRun}
                </Button>
              ) : (
                <Button size="sm" disabled={busy} onClick={onRunNow}>
                  <RefreshCw size={13} strokeWidth={1.75} />
                  {t.chatSchedulesRerun}
                </Button>
              )}
              {selectedRun.conversationId && destination !== null && (
                <Button size="sm" variant="ghost" onClick={() => onOpenConversation(selectedRun.conversationId!)}>
                  {t.chatSchedulesOpenConversation}
                  <ArrowUpRight size={13} strokeWidth={1.75} />
                </Button>
              )}
              <IconButton
                size="sm"
                variant="ghost"
                disabled={!olderRun}
                label={t.chatSchedulesOlderRun}
                onClick={() => olderRun && setSelectedRunId(olderRun.id)}
              >
                <ChevronLeft size={15} strokeWidth={1.75} />
              </IconButton>
              <IconButton
                size="sm"
                variant="ghost"
                disabled={!newerRun}
                label={t.chatSchedulesNewerRun}
                onClick={() => newerRun && setSelectedRunId(newerRun.id)}
              >
                <ChevronRight size={15} strokeWidth={1.75} />
              </IconButton>
            </div>
          </header>

          {selectedRun.error && (
            <p className="kv-task-history-error" role="alert">{selectedRun.error}</p>
          )}

          {selectedRun.precheckResult && (
            <section className="kv-task-card-section">
              <div className="kv-task-card-section-head">
                <span className="inline-flex items-center gap-1.5">
                  <Terminal size={13} strokeWidth={1.75} aria-hidden="true" />
                  {t.chatSchedulesPrecheckOutput}
                </span>
                <span className="tabular-nums font-normal">
                  {selectedRun.precheckResult.timedOut
                    ? (lang === 'zh' ? '超时' : 'Timed out')
                    : selectedRun.precheckResult.exitCode !== null
                      ? `exit ${selectedRun.precheckResult.exitCode}`
                      : 'error'}
                  {` · ${selectedRun.precheckResult.durationMs}ms`}
                </span>
              </div>
              <div className="kv-task-card-section-body flex flex-col gap-2">
                <code className="text-xs text-[var(--text-muted)]">{selectedRun.precheckResult.command}</code>
                {selectedRun.precheckResult.stdout && (
                  <pre className="kv-task-pre-output custom-scrollbar">{selectedRun.precheckResult.stdout}</pre>
                )}
                {selectedRun.precheckResult.stderr && (
                  <pre className="kv-task-pre-output custom-scrollbar text-[var(--danger)]">{selectedRun.precheckResult.stderr}</pre>
                )}
                {selectedRun.precheckResult.error && !selectedRun.precheckResult.stderr && (
                  <p className="m-0 text-xs text-[var(--danger)]">{selectedRun.precheckResult.error}</p>
                )}
              </div>
            </section>
          )}

          <section className="kv-task-card-section">
            <div className="kv-task-card-section-head">
              <span>{t.chatSchedulesOutputTitle}</span>
              {selectedRun.outputTruncated && (
                <span className="font-normal text-[var(--text-faint)]">{t.chatSchedulesOutputTruncated}</span>
              )}
            </div>
            <div className="kv-task-card-section-body">
              {selectedRun.outputSnapshot ? (
                <ChatMarkdown
                  content={selectedRun.outputSnapshot}
                  conversationId={selectedRun.conversationId ?? undefined}
                />
              ) : (
                <p className="m-0 text-[13px] text-[var(--text-muted)]">{t.chatSchedulesOutputEmpty}</p>
              )}
            </div>
          </section>

          {!runIsLive && (
            <div className="flex justify-end">
              <Button
                size="sm"
                variant="ghost"
                disabled={deletingRunId !== null}
                onClick={() => { void handleDeleteRun(selectedRun) }}
              >
                <Trash2 size={13} strokeWidth={1.75} />
                {t.dialogDelete}
              </Button>
            </div>
          )}
        </div>
      </div>
    )
  }

  const visibleRuns = showAllRuns ? mergedRuns : mergedRuns.slice(0, 8)
  const promptLong = task.prompt.length > 260 || task.prompt.split('\n').length > 5

  return (
    <div className="kv-tasks-scroll custom-scrollbar">
      <div className="kv-tasks-body-inner kv-task-detail-wrap">
        <nav className="kv-task-breadcrumb" aria-label={t.chatNavSchedules}>
          <button type="button" className="kv-task-breadcrumb-btn" onClick={onBack}>
            <ArrowLeft size={13} strokeWidth={1.75} aria-hidden="true" />
            {t.chatSchedulesBackToList}
          </button>
          <span aria-hidden="true">/</span>
          <span className="truncate text-[var(--text)]">{task.name}</span>
        </nav>

        <header className="kv-task-detail-head">
          <div className="kv-task-detail-title-col">
            <div className="kv-task-detail-title-row">
              <h2>{task.name}</h2>
              {runningLive ? (
                <span className={`kv-task-pill ${runningLive.status === 'queued' ? 'is-queued' : 'is-running'}`}>
                  <span className="kv-task-pill-dot" aria-hidden="true" />
                  {runningLive.status === 'queued' ? t.chatSchedulesQueued : t.chatSchedulesRunning}
                </span>
              ) : (
                <span className={`kv-task-pill ${task.status === 'completed' ? 'is-succeeded' : task.enabled ? 'is-succeeded' : 'is-muted'}`}>
                  <span className="kv-task-pill-dot" aria-hidden="true" />
                  {task.status === 'completed' ? t.chatSchedulesCompleted : task.enabled ? t.chatSchedulesFilterEnabled : t.chatSchedulesDisabled}
                </span>
              )}
              {task.precheck && (
                <span className="kv-task-pill is-muted" title={task.precheck.command}>
                  <Terminal size={11} strokeWidth={1.8} aria-hidden="true" />
                  {t.chatSchedulesPrecheckBadge}
                </span>
              )}
              {(task.modelOverride || task.thinkingLevelOverride) && (
                <span className="kv-task-pill is-muted font-mono">
                  {[task.modelOverride, task.thinkingLevelOverride ? `effort:${task.thinkingLevelOverride}` : null]
                    .filter(Boolean)
                    .join(' · ')}
                </span>
              )}
              {task.silentOnNoChange && (
                <span className="kv-task-pill is-muted">
                  {lang === 'zh' ? 'NO_CHANGE 静默' : 'Quiet on NO_CHANGE'}
                </span>
              )}
            </div>
            <p className="kv-task-detail-subtitle">
              {ruleText}{tzText ? ` ${tzText}` : ''}
              {destination?.projectName ? ` · ${destination.projectName}` : ''}
              {destination?.cli ? ` · ${destination.cli}` : ''}
            </p>
          </div>
          <div className="kv-task-detail-actions">
            {runningLive ? (
              <Button size="sm" variant="danger" disabled={busy} onClick={() => onCancelRun(runningLive.id)}>
                <Square size={13} strokeWidth={1.8} />
                {t.chatSchedulesCancelRun}
              </Button>
            ) : (
              <Button size="sm" variant="primary" disabled={busy || destination === null} onClick={onRunNow}>
                <Play size={13} strokeWidth={1.75} />
                {t.chatSchedulesRunNow}
              </Button>
            )}
            <Button size="sm" disabled={busy} onClick={onEdit}>
              <SquarePen size={13} strokeWidth={1.75} />
              {t.chatSchedulesEdit}
            </Button>
            <Toggle
              checked={task.enabled}
              disabled={busy}
              ariaLabel={`${t.chatSchedulesEnabled} · ${task.name}`}
              onChange={onToggleEnabled}
            />
            <IconButton size="sm" variant="ghost" disabled={busy} label={t.dialogDelete} onClick={onDelete}>
              <Trash2 size={14} strokeWidth={1.75} />
            </IconButton>
          </div>
        </header>

        {destination === null && (
          <div className="kv-task-banner-warning" role="alert">
            <span className="inline-flex items-center gap-2">
              <AlertTriangle size={15} strokeWidth={1.75} className="shrink-0 text-[var(--warning)]" aria-hidden="true" />
              {t.chatSchedulesWarningDeletedConv}
            </span>
            <Button size="sm" onClick={onEdit}>{t.chatSchedulesEdit}</Button>
          </div>
        )}

        {task.schedule.kind === 'webhook' && task.enabled && webhookStatus && !webhookStatus.active && (
          <div className="kv-task-banner-warning">
            <span className="inline-flex items-center gap-2">
              <Link2 size={15} strokeWidth={1.75} className="shrink-0 text-[var(--warning)]" aria-hidden="true" />
              {t.chatSchedulesWarningWebhookInactive}
            </span>
            <Button size="sm" disabled={webhookBusy} onClick={() => { void handleIssueWebhook() }}>
              {t.chatSchedulesWebhookIssue}
            </Button>
          </div>
        )}

        {task.lastError && (
          <div className="kv-task-history-error flex items-start gap-2" role="alert">
            <AlertCircle size={15} strokeWidth={1.8} className="mt-0.5 shrink-0" aria-hidden="true" />
            <span>{task.lastError}</span>
          </div>
        )}

        {runsError && <ErrorNotice message={runsError} />}

        <div className="kv-task-health-grid">
          {latestRun ? (
            <button type="button" className="kv-task-health-cell" onClick={() => setSelectedRunId(latestRun.id)}>
              <span className="kv-task-health-label">{t.chatSchedulesLastRun}</span>
              <span className="kv-task-health-value">
                <span className={`kv-task-pill ${runStatusTone(latestRun.status)}`}>
                  <span className="kv-task-pill-dot" aria-hidden="true" />
                  {runStatusLabel(latestRun.status, latestRun.skipKind, t)}
                </span>
              </span>
              <span className="kv-task-health-detail">
                {formatRelativeScheduleTime(lastAt, lang)} · {formatScheduleTime(lastAt, lang)}
              </span>
            </button>
          ) : (
            <div className="kv-task-health-cell">
              <span className="kv-task-health-label">{t.chatSchedulesLastRun}</span>
              <span className="kv-task-health-value">
                {lastStatus ? runStatusLabel(lastStatus, null, t) : t.chatSchedulesNotRunYet}
              </span>
              {lastAt && <span className="kv-task-health-detail">{formatScheduleTime(lastAt, lang)}</span>}
            </div>
          )}

          <div className="kv-task-health-cell">
            <span className="kv-task-health-label">{t.chatSchedulesNextRun}</span>
            <span className="kv-task-health-value">{nextPrimary}</span>
            {nextDetail && <span className="kv-task-health-detail">{nextDetail}</span>}
          </div>

          <div className="kv-task-health-cell">
            <span className="kv-task-health-label">{t.chatSchedulesHealthSpend}</span>
            <span className="kv-task-health-value">{usagePrimary}</span>
            {usageDetail && <span className="kv-task-health-detail">{usageDetail}</span>}
          </div>
        </div>

        <div className="kv-task-detail-layout">
          <div className="kv-task-detail-main">
            <section className="kv-task-card-section">
              <div className="kv-task-card-section-head">
                <span>{t.chatSchedulesPromptTitle}</span>
                {promptLong && (
                  <Button size="sm" variant="ghost" onClick={() => setPromptExpanded(v => !v)}>
                    {promptExpanded ? t.chatSchedulesPromptCollapse : t.chatSchedulesPromptExpand}
                  </Button>
                )}
              </div>
              <div className="kv-task-card-section-body">
                <p className={`kv-task-prompt-box${promptLong && !promptExpanded ? ' is-clamped' : ''}`}>
                  {task.prompt}
                </p>
              </div>
            </section>

            <div className="kv-task-grid-2">
              <section className="kv-task-card-section">
                <div className="kv-task-card-section-head">{t.chatSchedulesSectionSchedule}</div>
                <div className="kv-task-card-section-body">
                  <dl className="kv-task-dl">
                    <dt>{t.chatSchedulesSchedule}</dt>
                    <dd>{ruleText}{tzText ? ` ${tzText}` : ''}</dd>
                    {task.schedule.kind === 'fileWatch' && (
                      <>
                        <dt>{t.chatSchedulesFileWatchDebounce}</dt>
                        <dd>
                          {formatPrecheckTimeout(task.schedule.debounceSeconds ?? 3, lang)}
                          {(task.schedule.recursive ?? true) ? ` · ${t.chatSchedulesFileWatchRecursive}` : ''}
                        </dd>
                      </>
                    )}
                    {task.schedule.kind === 'webhook' && (task.schedule.filters?.length ?? 0) > 0 && (
                      <>
                        <dt>{t.chatSchedulesWebhookFiltersLabel}</dt>
                        <dd>
                          <span className="flex flex-col gap-1">
                            {(task.schedule.filters ?? []).map((flt, idx) => (
                              <code key={idx} className="text-xs">
                                {flt.source} {flt.op}{flt.op !== 'exists' ? ` "${flt.value ?? ''}"` : ''}
                              </code>
                            ))}
                          </span>
                        </dd>
                      </>
                    )}
                    {!isEventDrivenSchedule(task.schedule) && (
                      <>
                        <dt>{t.chatSchedulesGraceLabel}</dt>
                        <dd>{formatGraceMinutes(task.missedRunGraceMinutes, t, lang)}</dd>
                      </>
                    )}
                    <dt>{t.chatSchedulesPrecheckBadge}</dt>
                    <dd>
                      {task.precheck ? (
                        <span className="flex flex-col gap-1">
                          <code className="text-xs">{task.precheck.command}</code>
                          <span className="text-xs text-[var(--text-muted)]">
                            {t.chatSchedulesPrecheckTimeout}: {formatPrecheckTimeout(task.precheck.timeoutSeconds, lang)}
                          </span>
                        </span>
                      ) : (lang === 'zh' ? '无' : 'None')}
                    </dd>
                  </dl>
                </div>
              </section>

              <section className="kv-task-card-section">
                <div className="kv-task-card-section-head">{t.chatSchedulesSectionExecution}</div>
                <div className="kv-task-card-section-body">
                  <dl className="kv-task-dl">
                    <dt>{t.chatSchedulesTarget}</dt>
                    <dd>
                      {destination !== null ? (
                        <a
                          href={conversationHash(task.conversationId)}
                          className="underline underline-offset-2"
                          onClick={event => {
                            event.preventDefault()
                            onOpenConversation(task.conversationId)
                          }}
                        >
                          {destination?.title || t.chatSchedulesOpenConversation}
                        </a>
                      ) : (
                        <span className="text-[var(--danger)]">{t.chatSchedulesDeletedConversation}</span>
                      )}
                    </dd>
                    {destination?.projectName && (
                      <>
                        <dt>{t.chatSchedulesFilterProject}</dt>
                        <dd>{destination.projectName}</dd>
                      </>
                    )}
                    {destination?.cli && (
                      <>
                        <dt>{t.chatSchedulesFilterAgent}</dt>
                        <dd>{destination.cli}</dd>
                      </>
                    )}
                    <dt>{t.chatSchedulesCreatedAt}</dt>
                    <dd>{formatScheduleTime(task.createdAt, lang)} · {t.chatSchedulesRunCount.replace('{count}', String(task.runCount))}</dd>
                  </dl>
                </div>
              </section>
            </div>

            {(task.schedule.kind === 'webhook' || webhookStatus?.active) && (
              <section className="kv-task-card-section">
                <div className="kv-task-card-section-head">
                  <span className="inline-flex items-center gap-1.5">
                    <Link2 size={13} strokeWidth={1.75} aria-hidden="true" />
                    {t.chatSchedulesWebhookSection}
                  </span>
                  <span className={`kv-task-pill ${webhookStatus?.active ? 'is-succeeded' : 'is-muted'}`}>
                    <span className="kv-task-pill-dot" aria-hidden="true" />
                    {webhookStatus?.active ? t.chatSchedulesWebhookActive : t.chatSchedulesWebhookInactive}
                  </span>
                </div>
                <div className="kv-task-card-section-body flex flex-col gap-3">
                  {webhookUrl && (
                    <div className="kv-task-webhook-url">
                      <span className="min-w-0 flex-1 select-all">{webhookUrl}</span>
                      <Button size="sm" variant="ghost" onClick={() => { void handleCopyWebhookUrl() }}>
                        {copiedUrl ? <Check size={13} strokeWidth={2} /> : <Copy size={13} strokeWidth={1.75} />}
                        {copiedUrl ? t.chatSchedulesWebhookCopied : t.chatSchedulesWebhookCopy}
                      </Button>
                    </div>
                  )}
                  <p className="kv-task-field-hint">{t.chatSchedulesWebhookOnceNote}</p>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      size="sm"
                      variant={webhookStatus?.active ? 'default' : 'primary'}
                      disabled={webhookBusy || !task.enabled || destination === null}
                      onClick={() => { void handleIssueWebhook() }}
                    >
                      {webhookStatus?.active ? t.chatSchedulesWebhookRotate : t.chatSchedulesWebhookIssue}
                    </Button>
                    {webhookStatus?.active && (
                      <Button size="sm" variant="ghost" disabled={webhookBusy} onClick={() => { void handleRevokeWebhook() }}>
                        {t.chatSchedulesWebhookRevoke}
                      </Button>
                    )}
                  </div>
                </div>
              </section>
            )}
          </div>

          <aside className="kv-task-card-section">
            <div className="kv-task-card-section-head">
              <span className="inline-flex items-center gap-1.5">
                <History size={13} strokeWidth={1.75} aria-hidden="true" />
                {t.chatSchedulesRecentRuns}
              </span>
              <span className="tabular-nums font-normal">{mergedRuns.length}</span>
            </div>
            {runs === null ? (
              <p className="m-0 px-3.5 py-4 text-xs text-[var(--text-muted)]">{t.chatSchedulesLoading}</p>
            ) : mergedRuns.length === 0 ? (
              <p className="m-0 px-3.5 py-4 text-xs text-[var(--text-muted)]">{t.chatSchedulesHistoryEmpty}</p>
            ) : (
              <>
                <ul className="kv-task-rail-list">
                  {visibleRuns.map(run => (
                    <li key={run.id} className="kv-task-rail-item">
                      <button type="button" className="kv-task-rail-btn" onClick={() => setSelectedRunId(run.id)}>
                        <span className={`kv-task-pill ${runStatusTone(run.status)}`}>
                          <span className="kv-task-pill-dot" aria-hidden="true" />
                          {runStatusLabel(run.status, run.skipKind, t)}
                        </span>
                        {(run.occurrenceCount ?? 1) > 1 && (
                          <span className="text-[11px] tabular-nums text-[var(--text-muted)]">
                            ×{run.occurrenceCount}
                          </span>
                        )}
                        <span className="ml-auto shrink-0 text-[11.5px] tabular-nums text-[var(--text-muted)]">
                          {formatRelativeScheduleTime(runListedAt(run), lang)}
                        </span>
                      </button>
                    </li>
                  ))}
                </ul>
                {mergedRuns.length > 8 && (
                  <div className="border-t border-[var(--theme-surface-border)] p-2">
                    <Button size="sm" variant="ghost" fullWidth onClick={() => setShowAllRuns(v => !v)}>
                      {showAllRuns
                        ? (lang === 'zh' ? '收起列表' : 'Show fewer')
                        : t.chatSchedulesAllRuns.replace('{count}', String(mergedRuns.length))}
                    </Button>
                  </div>
                )}
              </>
            )}
          </aside>
        </div>
      </div>
    </div>
  )
}
