import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { History, RefreshCw } from 'lucide-react'
import { api } from '../../api/tauri'
import type { ScheduledTaskDashboardRun, ScheduledTasksRunsDashboard } from '../../api/scheduledTaskContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { Button } from '../../components/Button'
import { useLang, useT } from '../../components/i18n'
import { SearchInput } from '../../settings/public/controls'
import {
  formatCostUsd,
  formatRelativeScheduleTime,
  formatScheduleTime,
  formatTokensCompact,
  runListedAt,
  runStatusLabel,
  runStatusTone,
} from './scheduleSummary'

type DashboardStatusFilter = 'all' | 'succeeded' | 'failed' | 'active' | 'skipped'

export function ScheduledRunsDashboard({
  revision,
  onOpenRun,
  viewToggle,
}: {
  revision: number
  onOpenRun: (taskId: string, runId: string) => void
  viewToggle: React.ReactNode
}) {
  const t = useT()
  const lang = useLang()
  const [data, setData] = useState<ScheduledTasksRunsDashboard | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [query, setQuery] = useState('')
  const [statusFilter, setStatusFilter] = useState<DashboardStatusFilter>('all')
  // 请求代际序号：并发刷新时只应用最新一次响应，避免后到者覆盖先到者
  const requestSeq = useRef(0)

  const reload = useCallback(async () => {
    const seq = ++requestSeq.current
    setLoading(true)
    try {
      const result = await api.scheduledTasksRunsDashboard(200)
      if (seq !== requestSeq.current) return
      setData(result)
      setError('')
    } catch (err) {
      if (seq !== requestSeq.current) return
      setError(String(err))
    } finally {
      if (seq === requestSeq.current) setLoading(false)
    }
  }, [])

  useEffect(() => {
    void reload()
  }, [reload, revision])

  const filteredRuns = useMemo(() => {
    const list = data?.runs ?? []
    const needle = query.trim().toLowerCase()
    return list.filter((run: ScheduledTaskDashboardRun) => {
      if (statusFilter === 'succeeded' && run.status !== 'succeeded') return false
      if (statusFilter === 'failed' && run.status !== 'failed') return false
      if (statusFilter === 'active' && run.status !== 'queued' && run.status !== 'running') return false
      if (statusFilter === 'skipped' && run.status !== 'skipped' && run.status !== 'interrupted') return false
      if (!needle) return true
      return (
        run.taskName.toLowerCase().includes(needle)
        || (run.error?.toLowerCase().includes(needle) ?? false)
        || (run.outputSnapshot?.toLowerCase().includes(needle) ?? false)
      )
    })
  }, [data, query, statusFilter])

  const counts = data?.counts ?? {
    successful24h: 0, failed24h: 0, skipped24h: 0,
    successful7d: 0, failed7d: 0, skipped7d: 0,
  }

  const filterChips: { value: DashboardStatusFilter; label: string }[] = [
    { value: 'all', label: t.chatSchedulesFilterAll },
    { value: 'succeeded', label: t.chatSchedulesSucceeded },
    { value: 'failed', label: t.chatSchedulesFailed },
    { value: 'active', label: t.chatSchedulesRunning },
    { value: 'skipped', label: t.chatSchedulesSkipped },
  ]

  return (
    <div className="kv-tasks-scroll custom-scrollbar">
      <div className="kv-tasks-body-inner">
        <div className="kv-tasks-toolbar">
          <div className="kv-tasks-toolbar-left">{viewToggle}</div>
          <div className="kv-tasks-toolbar-right">
            <div className="kv-tasks-search-wrap">
              <SearchInput
                value={query}
                onChange={setQuery}
                placeholder={t.chatSchedulesRunsSearchPlaceholder}
                clearLabel={t.chatSchedulesClearSearch}
                aria-label={t.chatSchedulesRunsSearchPlaceholder}
              />
            </div>
            <Button size="sm" variant="ghost" disabled={loading} onClick={() => { void reload() }}>
              <RefreshCw size={13} strokeWidth={1.75} />
              {t.chatSchedulesRefresh}
            </Button>
          </div>
        </div>

        <div className="kv-runs-summary-grid">
          <div className="kv-runs-summary-card">
            <div className="kv-runs-summary-label">{t.chatSchedulesRuns24hOk}</div>
            <div className="kv-runs-summary-value is-succeeded">{counts.successful24h}</div>
          </div>
          <div className="kv-runs-summary-card">
            <div className="kv-runs-summary-label">{t.chatSchedulesRuns24hFail}</div>
            <div className={`kv-runs-summary-value${counts.failed24h > 0 ? ' is-failed' : ''}`}>{counts.failed24h}</div>
          </div>
          <div className="kv-runs-summary-card">
            <div className="kv-runs-summary-label">{t.chatSchedulesRuns7dOk}</div>
            <div className="kv-runs-summary-value">{counts.successful7d}</div>
          </div>
          <div className="kv-runs-summary-card">
            <div className="kv-runs-summary-label">{t.chatSchedulesRuns7dFail}</div>
            <div className={`kv-runs-summary-value${counts.failed7d > 0 ? ' is-failed' : ''}`}>{counts.failed7d}</div>
          </div>
        </div>

        <div className="kv-tasks-filter-pills" role="group" aria-label={t.chatSchedulesFilterStatus}>
          {filterChips.map(chip => (
            <button
              key={chip.value}
              type="button"
              className="kv-tasks-chip"
              aria-pressed={statusFilter === chip.value}
              onClick={() => setStatusFilter(chip.value)}
            >
              {chip.label}
            </button>
          ))}
        </div>

        {error && <ErrorNotice message={error} />}

        {!data && loading ? (
          <p className="text-[13px] text-[var(--text-muted)]">{t.chatSchedulesLoading}</p>
        ) : filteredRuns.length === 0 ? (
          <div className="kv-task-history-empty">
            <span className="kv-tasks-empty-icon" aria-hidden="true">
              <History size={20} strokeWidth={1.6} />
            </span>
            <p className="m-0">{t.chatSchedulesRunsEmpty}</p>
          </div>
        ) : (
          <ul className="kv-task-list">
            {filteredRuns.map(run => {
              const duration = run.startedAt !== null && run.finishedAt !== null
                ? Math.max(0, run.finishedAt - run.startedAt)
                : null
              const listedAt = runListedAt(run)
              const triggerLabel = run.trigger === 'webhook'
                ? 'Webhook'
                : run.trigger === 'manual'
                  ? t.chatSchedulesTriggerManual
                  : t.chatSchedulesTriggerSchedule
              const tokens = run.usage?.totalTokens ?? null
              return (
                <li key={`${run.taskId}:${run.id}`} className="kv-task-card">
                  <button
                    type="button"
                    className="kv-task-card-main"
                    onClick={() => onOpenRun(run.taskId, run.id)}
                  >
                    <span className="kv-task-card-copy">
                      <span className="kv-task-card-title-row">
                        <span className={`kv-task-pill ${runStatusTone(run.status)}`}>
                          <span className="kv-task-pill-dot" aria-hidden="true" />
                          {runStatusLabel(run.status, run.skipKind, t)}
                        </span>
                        <span className="kv-task-card-title">{run.taskName}</span>
                        <span className="kv-task-pill is-muted">{triggerLabel}</span>
                        {(run.occurrenceCount ?? 1) > 1 && (
                          <span className="kv-task-pill is-muted">×{run.occurrenceCount}</span>
                        )}
                      </span>
                      {(run.error || run.outputSnapshot) && (
                        <span className="kv-schedule-prompt">
                          {run.error ?? run.outputSnapshot}
                        </span>
                      )}
                      <span className="kv-task-card-meta">
                        <span title={formatScheduleTime(listedAt, lang)}>
                          {formatRelativeScheduleTime(listedAt, lang)}
                        </span>
                        {duration !== null && <> · <span>{duration}{t.chatSchedulesSeconds}</span></>}
                        {tokens !== null && <> · <span>{formatTokensCompact(tokens)} tokens</span></>}
                        {run.usage?.costUsd != null && <> · <span>{formatCostUsd(run.usage.costUsd)}</span></>}
                      </span>
                    </span>
                  </button>
                </li>
              )
            })}
          </ul>
        )}
      </div>
    </div>
  )
}
