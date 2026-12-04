import { useCallback, useEffect, useRef, useState } from 'react'
import { api, isTauriRuntime } from '../../api/tauri'
import { automationApi } from './api'
import type { AutomationRun, AutomationRunSummary, NodeRunStatus } from '../../api/automationContracts'

function nodeStatus(status: string): NodeRunStatus {
  if (status === 'running' || status === 'error') return status
  if (status === 'skipped' || status === 'cancelled') return 'skipped'
  return 'success'
}

export function useAutomationRunState(automationId: string) {
  const [running, setRunning] = useState(false)
  const [runError, setRunError] = useState('')
  const [unsavedRun, setUnsavedRun] = useState<{ id: string; message: string }>()
  const [historyReadError, setHistoryReadError] = useState('')
  const [detailReadError, setDetailReadError] = useState('')
  const [statuses, setStatuses] = useState<Record<string, NodeRunStatus>>({})
  const [nodeOutput, setNodeOutput] = useState<Record<string, string>>({})
  const [runs, setRuns] = useState<AutomationRunSummary[]>([])
  const [runData, setRunData] = useState<AutomationRun | null>(null)
  const [liveStartedAt, setLiveStartedAt] = useState<string | null>(null)
  const startedAtRef = useRef<string | null>(null)
  const historyRequestRef = useRef(0)

  const loadRuns = useCallback(async (knownRun?: AutomationRunSummary) => {
    if (!isTauriRuntime()) return
    const request = ++historyRequestRef.current
    try {
      const history = await automationApi.listRuns(automationId)
      if (request === historyRequestRef.current) {
        setRuns(knownRun ? [knownRun, ...history.filter((run) => run.id !== knownRun.id)] : history)
        setHistoryReadError('')
        return history
      }
    } catch (error: unknown) {
      if (request === historyRequestRef.current) {
        setHistoryReadError(error instanceof Error ? error.message : String(error))
      }
    }
  }, [automationId])

  useEffect(() => {
    if (!isTauriRuntime()) return
    let disposed = false
    let revision = 0
    let dataRequest = 0
    let historyUnsaved = false
    let liveRunId: string | undefined
    const finishedRuns = new Set<string>()
    const readData = async (runId: string) => {
      const request = ++dataRequest
      try {
        const run = await automationApi.getRun(automationId, runId)
        if (!disposed && request === dataRequest) {
          setRunData(run)
          setDetailReadError('')
        }
      } catch (error: unknown) {
        if (!disposed && request === dataRequest) {
          setDetailReadError(error instanceof Error ? error.message : String(error))
        }
      }
    }
    let unlisten: (() => void) | undefined
    void api.onAutomationRun((event) => {
      if (disposed || event.automationId !== automationId) return
      if (finishedRuns.has(event.runId) || (liveRunId && event.runId !== liveRunId && event.kind !== 'run_started')) return
      liveRunId = event.runId
      revision += 1
      historyUnsaved = Boolean(event.historyError)
      setUnsavedRun(event.historyError ? { id: event.runId, message: event.historyError } : undefined)
      if (event.historyError) {
        dataRequest += 1
        historyRequestRef.current += 1
        setRunData(null)
        setDetailReadError('')
      }
      if (event.kind === 'run_started') {
        dataRequest += 1
        historyRequestRef.current += 1
        setRunData(null)
        setDetailReadError('')
        const startedAt = new Date().toISOString()
        startedAtRef.current = startedAt
        setLiveStartedAt(startedAt)
        setRunning(true)
        setRunError('')
        setStatuses({})
        setNodeOutput({})
      }
      if (!event.historyError && (event.kind === 'node_finished' || event.kind === 'run_finished')) void readData(event.runId)
      if (event.kind === 'node_started' && event.nodeId) {
        setRunning(true)
        setStatuses((current) => ({ ...current, [event.nodeId!]: 'running' }))
      }
      if (event.kind === 'node_finished' && event.nodeId) {
        setStatuses((current) => ({ ...current, [event.nodeId!]: nodeStatus(event.status ?? 'success') }))
        if (event.output != null) {
          setNodeOutput((current) => ({ ...current, [event.nodeId!]: event.output! }))
        }
        if (event.error && event.status === 'error') setRunError(event.error)
      }
      if (event.kind === 'run_finished') {
        finishedRuns.add(event.runId)
        liveRunId = undefined
        setRuns((current) => [{
          id: event.runId,
          origin: current.find((run) => run.id === event.runId)?.origin ?? '',
          status: event.status ?? 'success',
          startedAt: startedAtRef.current ?? new Date().toISOString(),
          error: event.error ?? null,
        }, ...current.filter((run) => run.id !== event.runId)])
        startedAtRef.current = null
        setRunning(false)
        setLiveStartedAt(null)
        setRunError(event.status === 'error' ? event.error ?? '' : '')
        if (!event.historyError) void loadRuns()
      }
    }).then(async (fn) => {
      if (disposed) { fn(); return }
      unlisten = fn
      // Subscribe first. If an event arrives during the query, fetch again so
      // a stale running snapshot cannot undo a newer run_finished event.
      while (!disposed) {
        const before = revision
        const run = await automationApi.activeRun(automationId)
        if (disposed) return
        if (before !== revision) continue
        if (historyUnsaved) return
        if (!run) {
          const beforeHistory = revision
          const history = await loadRuns()
          if (!disposed && beforeHistory === revision && history?.[0]) await readData(history[0].id)
          return
        }
        if (finishedRuns.has(run.id)) return
        liveRunId = run.id
        setRunData(run)
        setDetailReadError('')
        setUnsavedRun(run.historyError ? { id: run.id, message: run.historyError } : undefined)
        const active = run.status === 'running'
        setRunning(active)
        startedAtRef.current = active ? run.startedAt : null
        setLiveStartedAt(startedAtRef.current)
        setStatuses(Object.fromEntries(run.nodes.map((node) => [node.nodeId, nodeStatus(node.status)])))
        setNodeOutput(Object.fromEntries(run.nodes.filter((node) => node.output != null).map((node) => [node.nodeId, node.output!])))
        setRunError(run.status === 'error' ? run.error ?? '' : '')
        setRuns((current) => [run, ...current.filter((item) => item.id !== run.id)])
        void loadRuns(run.historyError && !active ? run : undefined)
        return
      }
    }).catch((error: unknown) => {
      if (!disposed) {
        setDetailReadError(error instanceof Error ? error.message : String(error))
        void loadRuns()
      }
    })
    return () => {
      disposed = true
      historyRequestRef.current += 1
      unlisten?.()
    }
  }, [automationId, loadRuns])

  return {
    running, setRunning, runError, setRunError, nodeStatus: statuses, nodeOutput, runs, liveStartedAt, runData,
    historyError: unsavedRun?.message ?? '', unsavedRunId: unsavedRun?.id, historyReadError: detailReadError || historyReadError,
  }
}
