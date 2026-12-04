import { act, renderHook, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { AutomationRun, AutomationRunEvent } from '../../api/automationContracts'
import { useAutomationRunState } from './useAutomationRunState'

const mocks = vi.hoisted(() => ({ subscribe: vi.fn(), active: vi.fn(), list: vi.fn(), get: vi.fn(), unlisten: vi.fn() }))
vi.mock('../../api/tauri', () => ({ isTauriRuntime: () => true, api: { onAutomationRun: mocks.subscribe } }))
vi.mock('./api', () => ({ automationApi: { activeRun: mocks.active, listRuns: mocks.list, getRun: mocks.get } }))

const snapshot: AutomationRun = {
  id: 'run', automationId: 'auto', origin: 'schedule', status: 'running', startedAt: '2026-09-06T00:00:00Z',
  nodes: [
    { nodeId: 'trigger', nodeType: 'trigger.schedule', status: 'success', output: 'schedule' },
    { nodeId: 'agent', nodeType: 'action.agent', status: 'running' },
  ],
}
let listener: (event: AutomationRunEvent) => void

beforeEach(() => {
  vi.resetAllMocks()
  mocks.subscribe.mockImplementation(async (fn: typeof listener) => { listener = fn; return mocks.unlisten })
  mocks.list.mockResolvedValue([])
  mocks.active.mockResolvedValue(null)
  mocks.get.mockResolvedValue(snapshot)
})

describe('useAutomationRunState', () => {
  it('loads the latest completed run for input/output inspection after reopening', async () => {
    const completed = { ...snapshot, status: 'success', nodes: [{ nodeId: 'agent', nodeType: 'action.agent', status: 'success', result: { text: 'done', json: { ok: true } } }] }
    mocks.list.mockResolvedValue([completed])
    mocks.get.mockResolvedValue(completed)
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(result.current.runData).toEqual(completed))
    expect(result.current.running).toBe(false)
  })

  it('does not display late data from the previous run after a new run starts', async () => {
    let resolve!: (value: AutomationRun) => void
    mocks.get.mockImplementation(() => new Promise<AutomationRun>((done) => { resolve = done }))
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(mocks.active).toHaveBeenCalled())
    act(() => listener({ automationId: 'auto', runId: 'old', kind: 'node_finished', nodeId: 'agent', status: 'success' }))
    act(() => listener({ automationId: 'auto', runId: 'new', kind: 'run_started' }))
    await act(async () => { resolve(snapshot) })
    expect(result.current.runData).toBeNull()
    expect(result.current.running).toBe(true)
  })
  it('restores an existing background run and its node progress on mount', async () => {
    mocks.active.mockResolvedValue(snapshot)
    const { result, unmount } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(result.current.running).toBe(true))
    expect(result.current.liveStartedAt).toBe(snapshot.startedAt)
    expect(result.current.nodeStatus).toEqual({ trigger: 'success', agent: 'running' })
    expect(result.current.nodeOutput.trigger).toBe('schedule')
    expect(mocks.subscribe.mock.invocationCallOrder[0]).toBeLessThan(mocks.active.mock.invocationCallOrder[0])
    unmount()
    expect(mocks.unlisten).toHaveBeenCalledOnce()
  })

  it('does not resurrect a finished run when an older snapshot arrives late', async () => {
    let resolve!: (value: AutomationRun) => void
    mocks.active.mockImplementationOnce(() => new Promise<AutomationRun>((done) => { resolve = done }))
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(mocks.active).toHaveBeenCalledOnce())
    act(() => listener({ automationId: 'auto', runId: 'run', kind: 'run_finished', status: 'cancelled' }))
    await act(async () => { resolve(snapshot) })
    await waitFor(() => expect(mocks.active).toHaveBeenCalledTimes(2))
    expect(result.current.running).toBe(false)
    expect(result.current.liveStartedAt).toBeNull()
  })

  it('ignores other automations and clears state when a restored run stops', async () => {
    mocks.active.mockResolvedValue(snapshot)
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(result.current.running).toBe(true))
    act(() => listener({ automationId: 'other', runId: 'else', kind: 'run_finished', status: 'success' }))
    expect(result.current.running).toBe(true)
    act(() => {
      listener({ automationId: 'auto', runId: 'run', kind: 'node_finished', nodeId: 'agent', status: 'cancelled' })
      listener({ automationId: 'auto', runId: 'run', kind: 'run_finished', status: 'cancelled' })
    })
    expect(result.current.running).toBe(false)
    expect(result.current.nodeStatus.agent).toBe('skipped')
    expect(result.current.runError).toBe('')
  })

  it('keeps execution and history outcomes independent when saving fails', async () => {
    mocks.list.mockResolvedValue([snapshot])
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(mocks.get).toHaveBeenCalled())
    act(() => {
      listener({ automationId: 'auto', runId: 'run', kind: 'run_started' })
      listener({ automationId: 'auto', runId: 'run', kind: 'node_started', nodeId: 'agent', historyError: 'disk full' })
    })
    expect(result.current.running).toBe(true)
    expect(result.current.historyError).toBe('disk full')
    act(() => listener({ automationId: 'auto', runId: 'run', kind: 'node_finished', nodeId: 'agent', status: 'success' }))
    expect(result.current.historyError).toBe('')
    await act(async () => {
      listener({ automationId: 'auto', runId: 'run', kind: 'run_finished', status: 'success', historyError: 'read-only' })
    })
    expect(result.current.running).toBe(false)
    expect(result.current.runs[0].status).toBe('success')
    expect(result.current.runError).toBe('')
    expect(result.current.historyError).toBe('read-only')
    expect(result.current.runData).toBeNull()
  })

  it('keeps the live failure and unsaved warning when the initial history read returns late', async () => {
    let resolve!: (value: AutomationRun) => void
    mocks.active.mockImplementationOnce(() => new Promise<AutomationRun>((done) => { resolve = done }))
    mocks.active.mockResolvedValue(snapshot)
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(mocks.active).toHaveBeenCalledOnce())
    act(() => listener({
      automationId: 'auto', runId: 'run', kind: 'run_finished', status: 'error',
      error: 'step failed', historyError: 'disk full',
    }))
    await act(async () => { resolve(snapshot) })
    expect(result.current.running).toBe(false)
    expect(result.current.runError).toBe('step failed')
    expect(result.current.historyError).toBe('disk full')
    expect(result.current.runs[0].status).toBe('error')
    expect(result.current.runData).toBeNull()
  })

  it('does not apply an in-flight snapshot after unmount', async () => {
    let resolve!: (value: AutomationRun) => void
    mocks.active.mockImplementationOnce(() => new Promise<AutomationRun>((done) => { resolve = done }))
    const { unmount } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(mocks.active).toHaveBeenCalledOnce())
    unmount()
    await act(async () => { resolve(snapshot) })
    expect(mocks.unlisten).toHaveBeenCalledOnce()
    expect(mocks.active).toHaveBeenCalledOnce()
  })

  it('restores the actual active snapshot and clears its warning after a successful checkpoint', async () => {
    mocks.active.mockResolvedValue({
      ...snapshot, historyError: 'disk full',
      nodes: [{ nodeId: 'agent', nodeType: 'action.agent', status: 'success', output: 'real output' }],
    })
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(result.current.historyError).toBe('disk full'))
    expect(result.current.running).toBe(true)
    expect(result.current.runError).toBe('')
    expect(result.current.nodeOutput.agent).toBe('real output')
    act(() => listener({ automationId: 'auto', runId: 'run', kind: 'node_started', nodeId: 'notify' }))
    expect(result.current.historyError).toBe('')
    expect(result.current.running).toBe(true)
  })

  it('reports an unavailable active snapshot separately from execution failure', async () => {
    mocks.active.mockRejectedValue(new Error('cannot read active snapshot'))
    const { result } = renderHook(() => useAutomationRunState('auto'))
    await waitFor(() => expect(result.current.historyReadError).toBe('cannot read active snapshot'))
    expect(result.current.runError).toBe('')
    act(() => {
      listener({ automationId: 'auto', runId: 'new', kind: 'run_started' })
      listener({ automationId: 'auto', runId: 'old', kind: 'run_finished', status: 'error', error: 'old error' })
    })
    expect(result.current.running).toBe(true)
    expect(result.current.runError).toBe('')
  })
})
