import { StrictMode } from 'react'
import { act, cleanup, fireEvent, render, renderHook, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { api, type BackgroundTaskInfo } from '../api/tauri'
import { LangContext } from '../components/i18n'
import { DelegationComposerStatus, DelegationOrigin } from './DelegationConversationStatus'
import type { DelegationChild } from './delegation'
import { stopBackgroundTask, useBackgroundTasks } from './useBackgroundTasks'
import { BackgroundTasksPanel } from './dock/BackgroundTasksPanel'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('../api/tauri', () => ({ api: {
  chatListBackgroundTasks: vi.fn(),
  chatKillBackgroundCommand: vi.fn(),
  chatStopExternalBackgroundTask: vi.fn(),
  chatClearFinishedBackgroundTasks: vi.fn(),
  chatWorkflowRuns: vi.fn(),
  onThreadWorkflowsChanged: vi.fn(),
  onAutomationRun: vi.fn(),
} }))

function TaskSubscriber({ conversationId }: { conversationId: string }) {
  useBackgroundTasks(conversationId)
  return null
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.spyOn(document, 'hidden', 'get').mockReturnValue(false)
  vi.mocked(api.chatListBackgroundTasks).mockResolvedValue([])
  vi.mocked(api.chatWorkflowRuns).mockResolvedValue({ runs: [] })
  vi.mocked(api.onThreadWorkflowsChanged).mockResolvedValue(() => {})
  vi.mocked(api.onAutomationRun).mockResolvedValue(() => {})
  vi.mocked(invoke).mockReset().mockImplementation(async command => {
    if (command === 'chat_subagent_snapshot') return { agents: [], runningCount: 0 }
    if (command === 'chat_get_delegation_projection') return { children: [], parent: null }
  })
})

afterEach(async () => {
  cleanup()
  await vi.runAllTicks()
  vi.useRealTimers()
  vi.clearAllMocks()
  vi.restoreAllMocks()
})

const running: BackgroundTaskInfo = {
  id: 'task-1', source: 'builtin', kind: 'bash', title: 'Build project',
  status: 'running', elapsedSecs: 1, startedAtMs: 1,
}

describe('background task consumers', () => {
  it('shows the current conversation workflow, then refreshes its completion and clears it on switch', async () => {
    const workflow = { id: 'workflow-1', workflow: 'Release checklist', status: 'waiting',
      wait: { name: 'approval', question: { prompt: 'Ready to publish?' } }, error: null } satisfies import('../api/tauri').ThreadWorkflowRun
    vi.mocked(api.chatWorkflowRuns).mockResolvedValueOnce({ runs: [workflow] })
    const view = render(<BackgroundTasksPanel active lang="en" conversationId="release" />)
    await act(async () => {})
    expect(screen.getByRole('region', { name: 'Conversation workflows' })).toBeVisible()
    expect(screen.getByText('Ready to publish?')).toBeVisible()
    const changed = vi.mocked(api.onThreadWorkflowsChanged).mock.calls.at(-1)?.[0]
    if (!changed) throw new Error('Workflow change listener is missing')
    await act(async () => { changed('unrelated') })
    expect(api.chatWorkflowRuns).toHaveBeenCalledTimes(1)
    vi.mocked(api.chatWorkflowRuns).mockResolvedValueOnce({ runs: [{ ...workflow, status: 'succeeded', wait: null }] })
    await act(async () => { changed('release') })
    expect(screen.getByText('Completed')).toBeVisible()
    expect(screen.queryByText('Ready to publish?')).not.toBeInTheDocument()
    view.rerender(<BackgroundTasksPanel active lang="en" conversationId="other" />)
    await act(async () => {})
    expect(screen.queryByText('Release checklist')).not.toBeInTheDocument()
  })

  it('opens a delegated child, cancels its branch, and follows the parent link', async () => {
    let child: DelegationChild = {
      taskId: 'job-1', threadId: 'child', parentMessageId: 'message', title: 'Review tests',
      runtime: 'pi', model: null, status: 'running', waitingForInput: true, activity: 'Needs approval',
      result: null, error: null, createdAt: 1, startedAt: 2, finishedAt: null,
    }
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'chat_subagent_snapshot') return { agents: [], runningCount: 0 }
      if (command === 'chat_get_delegation_projection') {
        return args && 'conversationId' in args && args.conversationId === 'child'
          ? { children: [], parent: { threadId: 'parent', title: 'Parent task', agentId: 'codex', agentName: 'Codex' } }
          : { children: [child], parent: null }
      }
      if (command === 'chat_cancel_delegated_task') {
        child = { ...child, status: 'cancelled', waitingForInput: false, activity: null, finishedAt: 3 }
      }
    })
    const openConversation = vi.fn()
    render(<LangContext.Provider value="en">
      <BackgroundTasksPanel active lang="en" conversationId="parent" onOpenConversation={openConversation} />
      <DelegationComposerStatus conversationId="parent" lang="en" />
      <DelegationOrigin conversationId="child" lang="en" onOpenConversation={openConversation} />
    </LangContext.Provider>)
    await act(async () => { await Promise.resolve() })
    expect(screen.getByText('Needs approval')).toBeVisible()
    expect(screen.getByRole('status')).toHaveTextContent('1 delegated task in progress · 1 awaiting input')
    fireEvent.click(screen.getByRole('button', { name: /Review tests.*Awaiting input/ }))
    expect(openConversation).toHaveBeenLastCalledWith('child')
    const parentLink = screen.getByRole('button', { name: 'Open parent conversation Parent task' })
    expect(parentLink).toHaveTextContent('Delegated by Codex · Parent task')
    expect(parentLink.querySelector('img')).toHaveAttribute('src', '/agent-icons/codex.svg')
    fireEvent.click(parentLink)
    expect(openConversation).toHaveBeenLastCalledWith('parent')
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Stop Review tests' })) })
    expect(invoke).toHaveBeenCalledWith('chat_cancel_delegated_task', { conversationId: 'parent', taskId: 'job-1' })
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
    expect(screen.getByText('Review tests')).not.toBeVisible()
    fireEvent.click(screen.getByText('Finished · 1'))
    expect(screen.getByText('Cancelled')).toBeVisible()
  })

  it('opens a legacy parent link without an icon when its agent is unavailable', async () => {
    vi.mocked(invoke).mockResolvedValue({ children: [], parent: { threadId: 'parent', title: 'Saved work' } })
    const open = vi.fn()
    render(<DelegationOrigin conversationId="legacy-child" lang="en" onOpenConversation={open} />)
    await act(async () => { await Promise.resolve() })
    const parentLink = screen.getByRole('button', { name: 'Open parent conversation Saved work' })
    expect(parentLink).toHaveTextContent('Delegated from · Saved work')
    expect(parentLink.querySelector('img, svg')).toBeNull()
    fireEvent.click(parentLink)
    expect(open).toHaveBeenCalledWith('parent')
  })

  it('deduplicates stops across consumers and updates only the matching task source', async () => {
    const external: BackgroundTaskInfo = { ...running, source: 'external', title: 'External build' }
    vi.mocked(api.chatListBackgroundTasks).mockResolvedValue([running, external])
    let confirmStop: () => void = () => { throw new Error('Stop request not started') }
    vi.mocked(api.chatKillBackgroundCommand).mockReturnValueOnce(new Promise<void>(resolve => { confirmStop = resolve }))
    const { result } = renderHook(() => useBackgroundTasks('conv_dedupe'))
    await act(async () => { await Promise.resolve() })
    const requests: Promise<void>[] = []
    await act(async () => {
      requests.push(stopBackgroundTask('conv_dedupe', running), stopBackgroundTask('conv_dedupe', running))
      await Promise.resolve()
    })
    expect(api.chatKillBackgroundCommand).toHaveBeenCalledTimes(1)
    expect(result.current.map(task => task.status)).toEqual(['running', 'running'])
    await act(async () => { confirmStop(); await Promise.all(requests) })
    expect(result.current.map(task => task.status)).toEqual(['stopped', 'running'])
  })

  it('keeps a failed stop running and allows a retry', async () => {
    vi.mocked(api.chatListBackgroundTasks).mockResolvedValue([running])
    vi.mocked(api.chatKillBackgroundCommand).mockRejectedValueOnce(new Error('Stop failed')).mockResolvedValueOnce(undefined)
    const { result } = renderHook(() => useBackgroundTasks('conv_retry'))
    await act(async () => { await Promise.resolve() })
    await act(async () => { await expect(stopBackgroundTask('conv_retry', running)).rejects.toThrow('Stop failed') })
    expect(result.current[0].status).toBe('running')
    await act(async () => { await stopBackgroundTask('conv_retry', running) })
    expect(result.current[0].status).toBe('stopped')
  })

  it('uses the current conversation for external tasks without a separate conversation id', async () => {
    const external: BackgroundTaskInfo = { ...running, source: 'external' }
    vi.mocked(api.chatListBackgroundTasks).mockResolvedValue([external])
    vi.mocked(api.chatStopExternalBackgroundTask).mockResolvedValueOnce(undefined)
    const { result } = renderHook(() => useBackgroundTasks('conv_external'))
    await act(async () => { await Promise.resolve() })
    await act(async () => { await stopBackgroundTask('conv_external', external) })
    expect(api.chatStopExternalBackgroundTask).toHaveBeenCalledWith('conv_external', running.id)
    expect(result.current[0].status).toBe('stopped')
  })

  it('shares each request between subscribers and the open task panel', async () => {
    render(<>
      <TaskSubscriber conversationId="conv_shared" />
      <BackgroundTasksPanel active lang="en" conversationId="conv_shared" />
    </>)
    await act(async () => { await Promise.resolve() })
    expect(api.chatListBackgroundTasks).toHaveBeenCalledTimes(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(2500) })
    expect(api.chatListBackgroundTasks).toHaveBeenCalledTimes(2)
  })

  it('does not overlap slow reads, and stops when the last consumer leaves', async () => {
    let resolve!: (value: BackgroundTaskInfo[]) => void
    vi.mocked(api.chatListBackgroundTasks).mockImplementationOnce(() => new Promise((done) => { resolve = done }))
    const view = render(<StrictMode><TaskSubscriber conversationId="conv_slow" /></StrictMode>)
    await act(async () => { await vi.advanceTimersByTimeAsync(10000) })
    expect(api.chatListBackgroundTasks).toHaveBeenCalledTimes(1)
    view.unmount()
    await act(async () => { await vi.runAllTicks(); resolve([running]); await Promise.resolve() })
    await act(async () => { await vi.advanceTimersByTimeAsync(10000) })
    expect(api.chatListBackgroundTasks).toHaveBeenCalledTimes(1)
  })

  it('ignores a late response after changing conversations', async () => {
    let resolve!: (value: BackgroundTaskInfo[]) => void
    vi.mocked(api.chatListBackgroundTasks).mockImplementationOnce(() => new Promise((done) => { resolve = done }))
    const view = render(<BackgroundTasksPanel active lang="en" conversationId="conv_old" />)
    view.rerender(<BackgroundTasksPanel active lang="en" conversationId="conv_new" />)
    await act(async () => { await vi.runAllTicks(); resolve([running]); await Promise.resolve() })
    expect(screen.queryByText(running.title)).not.toBeInTheDocument()
    expect(api.chatListBackgroundTasks).toHaveBeenLastCalledWith('conv_new')
  })

  it('pauses while hidden and refreshes immediately when visible again', async () => {
    render(<TaskSubscriber conversationId="conv_visibility" />)
    await act(async () => { await Promise.resolve() })
    vi.spyOn(document, 'hidden', 'get').mockReturnValue(true)
    fireEvent(document, new Event('visibilitychange'))
    await act(async () => { await vi.advanceTimersByTimeAsync(10000) })
    expect(api.chatListBackgroundTasks).toHaveBeenCalledTimes(1)
    vi.spyOn(document, 'hidden', 'get').mockReturnValue(false)
    await act(async () => { fireEvent(document, new Event('visibilitychange')); await Promise.resolve() })
    expect(api.chatListBackgroundTasks).toHaveBeenCalledTimes(2)
  })

  it('shares a confirmed stop and protects it from an older pending read', async () => {
    let resolve!: (value: BackgroundTaskInfo[]) => void
    vi.mocked(api.chatListBackgroundTasks)
      .mockResolvedValueOnce([running])
      .mockImplementationOnce(() => new Promise((done) => { resolve = done }))
    vi.mocked(api.chatKillBackgroundCommand).mockResolvedValueOnce(undefined)
    render(<>
      <TaskSubscriber conversationId="conv_stop" />
      <BackgroundTasksPanel active lang="en" conversationId="conv_stop" />
    </>)
    await act(async () => { await Promise.resolve() })
    await act(async () => { await vi.advanceTimersByTimeAsync(2500) })
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: /Build project/ })); await Promise.resolve() })
    expect(screen.queryByRole('button', { name: /Build project/ })).not.toBeInTheDocument()
    await act(async () => { resolve([running]); await Promise.resolve() })
    expect(screen.queryByRole('button', { name: /Build project/ })).not.toBeInTheDocument()
  })
})
