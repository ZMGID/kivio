import { useEffect, useState } from 'react'
import { Crosshair, History } from 'lucide-react'
import { Button } from '../../components/Button'
import { useLang, useT } from '../../components/i18n'
import type { Automation, AutomationRun, NodeOutput } from '../../api/automationContracts'
import { automationApi } from './api'

function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return ''
  if (ms < 1000) return `${Math.round(ms)}ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`
  const mins = Math.floor(ms / 60_000)
  const secs = Math.round((ms % 60_000) / 1000)
  return `${mins}m ${secs}s`
}

/** Historical snapshots stay separate from the live run used by execution controls. */
export function RunDetails({ automation, runId, unsaved = false, onClose, onLocate }: {
  automation: Automation; runId: string; unsaved?: boolean; onClose: () => void; onLocate: (nodeId: string) => void
}) {
  const english = useLang() === 'en'
  const t = useT()
  const [record, setRecord] = useState<AutomationRun | null>(null)
  const [error, setError] = useState('')
  const [attempt, setAttempt] = useState(0)

  useEffect(() => {
    let disposed = false
    setRecord(null)
    setError('')
    void automationApi.getRun(automation.id, runId).then((run) => {
      if (!disposed) setRecord(run)
    }).catch((err: unknown) => {
      if (!disposed) setError(err instanceof Error ? err.message : String(err))
    })
    return () => { disposed = true }
  }, [automation.id, runId, attempt])

  const status = (value: string) => ({
    success: t.chatAutomationStatusSuccess,
    error: t.chatAutomationStatusError,
    running: t.chatAutomationStatusRunning,
    incomplete: t.chatAutomationHistoryIncomplete,
    cancelled: t.chatAutomationCancelled,
    skipped: english ? 'Skipped' : '已跳过',
  })[value] ?? value

  const durationMs = record?.finishedAt
    ? Date.parse(record.finishedAt) - Date.parse(record.startedAt)
    : null
  const durationLabel = durationMs !== null ? formatDuration(durationMs) : ''
  const checkpoint = unsaved || record?.status === 'incomplete'
  const snapshotStatus = (value: string) => checkpoint && value === 'running' ? 'incomplete' : value

  return (
    <section className="kv-workbench" aria-label={english ? 'Run details' : '运行详情'}>
      <header className="kv-automation-sheet-top">
        <div className="kv-automation-side-head">
          <div className="kv-automation-side-head-main">
            <span className="kv-automation-tone-badge kv-automation-inspector-icon is-tone-action" aria-hidden>
              <History size={16} strokeWidth={1.75} />
            </span>
            <div className="min-w-0 flex-1">
              <div className="kv-automation-inspector-kicker">{t.chatAutomationExecutions}</div>
              <h2 className="kv-automation-inspector-title">{english ? 'Run details' : '运行详情'}</h2>
            </div>
          </div>
          <Button size="sm" variant="ghost" onClick={onClose}>
            {english ? 'Back to editing' : '返回编辑'}
          </Button>
        </div>
      </header>

      <div className="kv-workbench-content kv-workbench-data custom-scrollbar">
        {error ? (
          <div className="kv-workbench-card">
            <p className="kv-automation-inspector-note">{t.chatAutomationHistoryUnavailable}</p>
            <p className="kv-workbench-alert" role="alert">{error}</p>
            <Button size="sm" onClick={() => setAttempt((n) => n + 1)}>
              {english ? 'Retry' : '重试'}
            </Button>
          </div>
        ) : !record ? (
          <p role="status" className="kv-automation-inspector-note">{t.chatLoading}</p>
        ) : (
          <>
            <div className="kv-run-summary-card">
              <div className="kv-run-summary-row">
                <span className={`kv-run-status-pill is-${snapshotStatus(record.status)}`}>{status(snapshotStatus(record.status))}</span>
                <span>{new Date(record.startedAt).toLocaleString()}</span>
                {durationLabel ? <span>· {durationLabel}</span> : null}
              </div>
              <p className="kv-automation-inspector-note">
                {checkpoint ? t.chatAutomationHistoryCheckpoint
                  : english ? 'Recorded data from this execution. Node names follow the current canvas.' : '以下是这次执行保存的数据，节点名称以当前画布为准。'}
              </p>
              {record.error && <p className="kv-workbench-alert" role="alert">{record.error}</p>}
            </div>

            {record.nodes.length === 0 && (
              <p className="kv-automation-inspector-note">{english ? 'No node records.' : '没有节点记录。'}</p>
            )}

            {record.nodes.map((node, index) => {
              const current = automation.nodes.find((item) => item.id === node.nodeId)
              const stepStatus = snapshotStatus(node.status)
              return (
                <details key={node.nodeId} className="kv-run-step-card" open={node.status === 'error'}>
                  <summary>
                    <span className="min-w-0 flex-1 truncate">
                      {index + 1}. {current?.data.label || node.nodeType}
                    </span>
                    <span className={`kv-run-status-pill is-${stepStatus}`}>{status(stepStatus)}</span>
                  </summary>
                  <div className="kv-run-step-body">
                    {current ? (
                      <Button size="sm" variant="ghost" onClick={() => onLocate(node.nodeId)}>
                        <Crosshair size={13} />
                        {english ? 'Locate on canvas' : '定位到画布'}
                      </Button>
                    ) : (
                      <p className="kv-automation-inspector-note">{english ? 'This node has been deleted.' : '此节点已从画布删除。'}</p>
                    )}
                    {node.error && <p className="kv-workbench-alert" role="alert">{node.error}</p>}
                    <h3>{english ? 'Input' : '输入'}</h3>
                    <Snapshot value={node.input} english={english} />
                    <h3>{english ? 'Output' : '输出'}</h3>
                    <Snapshot value={node.result} fallback={node.output} english={english} />
                  </div>
                </details>
              )
            })}
          </>
        )}
      </div>
    </section>
  )
}

function Snapshot({ value, fallback, english }: { value?: NodeOutput | null; fallback?: string | null; english: boolean }) {
  return value ? (
    <pre className="kv-workbench-code custom-scrollbar">{JSON.stringify({ text: value.text, json: value.json }, null, 2)}</pre>
  ) : (
    <>
      <p className="kv-automation-inspector-note">
        {english ? 'Full snapshot unavailable (not recorded or exceeded the storage limit).' : '完整数据不可用（未记录或超过保存上限）。'}
      </p>
      {fallback && <pre className="kv-workbench-code custom-scrollbar">{fallback}</pre>}
    </>
  )
}
