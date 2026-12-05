import { StrictMode } from 'react'
import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { LangContext } from '../components/i18n'
import { delegationForMessage, type DelegationChild } from './delegation'
import { MessageList } from './MessageList'
import type { ChatMessage, ToolCallRecord } from './types'

vi.mock('@tauri-apps/api/core', async importOriginal => ({
  ...await importOriginal<typeof import('@tauri-apps/api/core')>(),
  invoke: vi.fn(),
}))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }))

const tool: ToolCallRecord = {
  id: 'call', name: 'mcp__Kivio-server__tool_call', source: 'external_cli', status: 'success',
  arguments: JSON.stringify({ name: 'delegate_task', arguments: { agent: 'pi', title: 'Check formatting', task: 'Review formatting' } }),
  result_preview: JSON.stringify({ structuredContent: { id: 'job', thread_id: 'conv-child', status: 'queued' } }),
}

function savedHistory(toolCall?: ToolCallRecord): ChatMessage[] {
  return [
    { id: 'question', role: 'user', content: 'Delegate a task', timestamp: 1 },
    { id: 'reply', role: 'assistant', content: 'I sent it to Pi.', timestamp: 2, tool_calls: toolCall ? [toolCall] : [], segments: [
      ...(toolCall ? [{ id: 'step', kind: 'tool' as const, phase: 'tool_loop' as const, order: 0, tool_call_id: 'call' }] : []),
      { id: 'answer', kind: 'text', phase: 'synthesis', order: 1, text: 'I sent it to Pi.' },
    ] },
  ]
}

afterEach(() => {
  vi.useRealTimers()
  vi.clearAllMocks()
  vi.mocked(listen).mockResolvedValue(() => {})
})

const task: DelegationChild = {
  taskId: 'job',
  threadId: 'conv-child',
  parentMessageId: 'reply',
  title: 'Check formatting',
  runtime: 'pi',
  model: null,
  status: 'running',
  waitingForInput: false,
  activity: 'Reading source files',
  result: null,
  error: null,
  createdAt: 10,
  startedAt: null,
  finishedAt: null,
}

function projection(children: () => DelegationChild[]) {
  vi.mocked(invoke).mockImplementation(async command =>
    command === 'chat_get_delegation_projection' ? { children: children(), parent: null } : undefined)
}

it('opens the reported task by identity and keeps quoted wake instructions as user text', async () => {
  const open = vi.fn()
  const prompt = 'Kivio task completion notification. Delegated task job has ended. Read task_status for the result.'
  projection(() => [{
    ...task, currentTaskId: 'retry', activity: 'Retrying formatting',
    originalTurn: { status: 'failed', result: null, error: 'Formatter exited with code 1.', startedAt: 10, finishedAt: 20 },
  }])
  const history: ChatMessage[] = [
    ...savedHistory(),
    { id: 'wake', role: 'user', content: prompt, delegation_task_id: task.taskId, timestamp: 3 },
    { id: 'summary', role: 'assistant', content: 'Formatting needs another pass.', timestamp: 4 },
    { id: 'quoted', role: 'user', content: prompt, timestamp: 5 },
    { id: 'older-wake', role: 'user', content: prompt, delegation_task_id: 'removed-job', timestamp: 6 },
  ]
  render(<LangContext.Provider value="en"><MessageList conversationId="wake-parent" messages={history} onOpenConversation={open} /></LangContext.Provider>)
  const notice = await screen.findByRole('button', { name: 'Open child conversation · Check formatting · Failed' })
  expect(within(notice).getByText('Formatter exited with code 1.')).toBeVisible()
  expect(screen.getAllByText('Retrying formatting', { exact: true })).toHaveLength(1)
  expect(notice.querySelector('time')).toHaveAttribute('datetime', new Date(3000).toISOString())
  fireEvent.click(notice)
  expect(open).toHaveBeenCalledWith(task.threadId)
  expect(screen.getByText('Delegated task ended')).toBeVisible()
  expect(screen.getByText('Formatting needs another pass.')).toBeVisible()
  expect(screen.getByText(prompt).closest('[data-message-id]')).toHaveAttribute('data-message-id', 'quoted')
})

it('leaves same-title dispatches inspectable until their task identities are known', () => {
  const pending: ToolCallRecord = { ...tool, status: 'running', result_preview: undefined }
  const repeated = { ...pending, id: 'second-call' }
  expect(delegationForMessage([task], 'reply', [pending, repeated], true).represented.size).toBe(0)

  const differentTask = { ...task, taskId: 'second', threadId: 'conv-second' }
  expect(delegationForMessage([task, differentTask], 'reply', [pending], true).represented.size).toBe(0)
  expect([...delegationForMessage([task, differentTask], 'reply', [tool, repeated], true).represented]).toEqual([tool])
})

it('displays and opens a child before the parent CLI reports a tool result, then restores its completed output', async () => {
  vi.useFakeTimers()
  const openConversation = vi.fn()
  let child = task
  projection(() => [child])
  const mount = (toolCall?: ToolCallRecord) => render(<LangContext.Provider value="en">
    <MessageList lang="en" conversationId="conv-parent" messages={savedHistory(toolCall)} onOpenConversation={openConversation} />
  </LangContext.Provider>)
  const first = mount()
  await act(async () => {})
  expect(screen.getByText('Reading source files', { exact: true })).toBeVisible()
  expect(screen.getByRole('status')).toHaveTextContent(/^Waiting for task results$/)
  expect(invoke).toHaveBeenCalledWith('chat_get_delegation_projection', { conversationId: 'conv-parent' })
  fireEvent.click(screen.getByRole('button', { name: 'Check formatting' }))
  expect(openConversation).toHaveBeenCalledWith('conv-child')

  child = { ...child, waitingForInput: true }
  await act(async () => { await vi.advanceTimersByTimeAsync(500) })
  expect(screen.getByText('Awaiting input', { exact: true })).toBeVisible()
  child = { ...child, status: 'completed', waitingForInput: false, activity: null, result: 'Formatting verified.' }
  await act(async () => { await vi.advanceTimersByTimeAsync(500) })
  expect(screen.getByText('Formatting verified.')).toBeVisible()
  expect(screen.queryByText('Waiting for task results')).toBeNull()
  first.unmount()
  mount(tool)
  await act(async () => {})
  expect(screen.getAllByText('Formatting verified.')).toHaveLength(1)
  expect(screen.queryByText('Delegate task', { exact: true })).toBeNull()
})

it('groups only children attached to the original reply, even if a task receipt is referenced again', async () => {
  projection(() => [task, { ...task, taskId: 'second', threadId: 'conv-two', title: 'Audit entry points', status: 'failed', activity: null, error: 'Task timed out.' }])
  const messages = [...savedHistory(tool), { ...savedHistory(tool)[1], id: 'later', timestamp: 9 }]
  const { container } = render(<LangContext.Provider value="en">
    <MessageList conversationId="conv-parent" messages={messages} onOpenConversation={vi.fn()} />
  </LangContext.Provider>)
  const group = await screen.findByRole('button', { name: '2 subagents' })
  expect(group).toHaveAttribute('aria-expanded', 'false')
  fireEvent.click(group)
  expect(screen.getByText('Task timed out.')).toBeVisible()
  expect(container.querySelector('[data-message-id="later"] [data-subagent-group]')).toBeNull()
})

it.each([
  { status: 'awaiting_approval', label: 'Awaiting approval in linked environment' },
  { status: 'submitted', label: 'Submitted to linked environment' },
  { status: 'queued', label: 'Submitted to linked environment' },
])('shows a peer receipt with status $status and its target CLI', async ({ status, label }) => {
  projection(() => [])
  const remote: ToolCallRecord = {
    ...tool, name: 'mcp__Kivio-server__delegate_task',
    arguments: JSON.stringify({ title: 'Check formatting', task: 'Review formatting', target: { environment_id: 'e', agent: 'grok' } }),
    result_preview: JSON.stringify({ id: 'peer:e:j', thread_id: 'peer:e:j', status }),
  }
  render(<LangContext.Provider value="en"><MessageList conversationId="conv-parent" messages={savedHistory(remote)} onOpenConversation={vi.fn()} /></LangContext.Provider>)
  const row = await screen.findByRole('button', { name: new RegExp(label) })
  expect(within(row).getByTitle('grok')).toBeVisible()
  expect(row).toHaveAttribute('aria-haspopup', 'dialog')
})

it('reads idle and completed projections once, then refreshes when delegation changes', async () => {
  vi.useFakeTimers()
  const unlisten = vi.fn()
  let notify: () => void = () => { throw new Error('Delegation listener was not registered') }
  let ready: () => void = () => { throw new Error('Delegation listener was not registered') }
  vi.mocked(listen).mockImplementation((event, callback) => {
    if (event !== 'chat-delegation-changed') return Promise.resolve(() => {})
    notify = () => callback({ event, id: 1, payload: null })
    return new Promise(resolve => { ready = () => resolve(unlisten) })
  })
  let children: DelegationChild[] = []
  projection(() => children)
  const pane = render(<StrictMode><LangContext.Provider value="en">
    <MessageList conversationId="event-parent" messages={savedHistory()} />
  </LangContext.Provider></StrictMode>)
  expect(invoke).not.toHaveBeenCalled()
  ready()
  await act(async () => { await vi.advanceTimersByTimeAsync(6000) })
  expect(invoke).toHaveBeenCalledTimes(1)

  children = [task]
  await act(async () => { notify() })
  expect(screen.getByText('Reading source files')).toBeVisible()

  children = [{ ...task, status: 'completed', activity: null, result: 'Formatting verified.' }]
  await act(async () => { notify() })
  expect(screen.getByText('Formatting verified.')).toBeVisible()
  expect(invoke).toHaveBeenCalledTimes(3)
  await act(async () => { await vi.advanceTimersByTimeAsync(6000) })
  expect(invoke).toHaveBeenCalledTimes(3)

  pane.unmount()
  await act(async () => { await vi.advanceTimersByTimeAsync(0) })
  expect(unlisten).toHaveBeenCalledOnce()
})

it('shows each prompted batch child once and preserves failures and promptless receipts', async () => {
  projection(() => [{ ...task, parentMessageId: null }])
  const batch: ToolCallRecord = {
    ...tool, name: 'mcp__Kivio-server__create_threads',
    arguments: JSON.stringify({ threads: [
      { title: task.title, prompt: 'Review formatting' },
      { title: 'Draft notes' },
      { title: 'Try another project', prompt: 'Check files' },
      { title: 'Older child', prompt: 'Read history' },
    ] }),
    result_preview: JSON.stringify({ structuredContent: { threads: [
      { index: 0, id: task.taskId, thread_id: task.threadId, status: 'queued' },
      { index: 1, thread_id: 'notes', status: 'idle' },
      { index: 2, status: 'failed', error: 'Project unavailable' },
      { index: 3, id: 'older-task', thread_id: 'older-child', status: 'queued' },
    ] } }),
  }
  const open = vi.fn()
  render(<LangContext.Provider value="en">
    <MessageList conversationId="batch-parent" messages={savedHistory(batch)} onOpenConversation={open} />
  </LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: task.title }))
  expect(screen.getAllByText(task.title, { exact: true })).toHaveLength(1)
  fireEvent.click(screen.getByRole('button', { name: 'Open Draft notes' }))
  fireEvent.click(screen.getByRole('button', { name: 'Open Older child' }))
  expect(screen.getByText('Project unavailable')).toBeVisible()
  expect(open.mock.calls).toEqual([[task.threadId], ['notes'], ['older-child']])
})

it('anchors subagents dispatched inside a wrapper tool after that tool instead of hoisting above earlier prose', async () => {
  const secondTask: DelegationChild = {
    ...task,
    taskId: 'job-2',
    threadId: 'conv-child-2',
    title: 'AI news',
    runtime: 'grok',
    createdAt: 20_000,
  }
  const firstTask: DelegationChild = {
    ...task,
    taskId: 'job-1',
    threadId: 'conv-child-1',
    title: 'World news',
    runtime: 'grok',
    createdAt: 19_500,
  }
  projection(() => [firstTask, secondTask])
  const schemaTool: ToolCallRecord = {
    id: 'call-schema',
    name: 'run_code',
    source: 'external_cli',
    status: 'success',
    arguments: JSON.stringify({ code: 'tool_search("delegate_task")' }),
    startedAt: 10_000,
    completedAt: 12_000,
  }
  const dispatchTool: ToolCallRecord = {
    id: 'call-dispatch',
    name: 'run_code',
    source: 'external_cli',
    status: 'success',
    arguments: JSON.stringify({ code: 'delegate_task({ agent: "grok", task: "..." })' }),
    result_preview: JSON.stringify({ ids: ['job-1', 'job-2'] }),
    startedAt: 19_000,
    completedAt: 21_000,
  }
  const waitTool: ToolCallRecord = {
    id: 'call-wait',
    name: 'run_code',
    source: 'external_cli',
    status: 'running',
    arguments: JSON.stringify({ code: 'task_status({ task_id: "job-1" })' }),
    startedAt: 25_000,
  }
  const messages: ChatMessage[] = [
    { id: 'q', role: 'user', content: 'Delegate two grok subagents', timestamp: 1 },
    {
      id: 'reply',
      role: 'assistant',
      content: 'Checked schema.\n\nQueued two tasks.',
      timestamp: 2,
      tool_calls: [schemaTool, dispatchTool, waitTool],
      segments: [
        { id: 'r1', kind: 'reasoning', phase: 'tool_loop', order: 0, text: 'Let me check schema first.' },
        { id: 't1', kind: 'text', phase: 'tool_loop', order: 1, text: 'Checked schema.' },
        { id: 's-schema', kind: 'tool', phase: 'tool_loop', order: 2, tool_call_id: 'call-schema' },
        { id: 's-dispatch', kind: 'tool', phase: 'tool_loop', order: 3, tool_call_id: 'call-dispatch' },
        { id: 't2', kind: 'text', phase: 'tool_loop', order: 4, text: 'Queued two tasks.' },
        { id: 's-wait', kind: 'tool', phase: 'tool_loop', order: 5, tool_call_id: 'call-wait' },
      ],
    },
  ]

  const resolved = delegationForMessage([firstTask, secondTask], 'reply', [schemaTool, dispatchTool, waitTool], true)
  expect(resolved.represented.size).toBe(0)
  expect(resolved.hostAnchorTool).toBe(dispatchTool)

  render(
    <LangContext.Provider value="en">
      <MessageList conversationId="conv-parent" messages={messages} onOpenConversation={vi.fn()} />
    </LangContext.Provider>,
  )
  const group = await screen.findByRole('button', { name: '2 subagents' })
  const firstProse = screen.getByText('Checked schema.')
  const secondProse = screen.getByText('Queued two tasks.')
  expect(firstProse.compareDocumentPosition(group) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  expect(group.compareDocumentPosition(secondProse) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
})

it('reconciles native Kivio Agent delegate_task calls into the shared delegation card without a duplicate tool row', async () => {
  const openConversation = vi.fn()
  projection(() => [{ ...task, status: 'completed', activity: null, result: 'Formatting verified.' }])
  const nativeCall: ToolCallRecord = {
    id: 'call',
    name: 'delegate_task',
    source: 'native',
    server_name: 'Kivio',
    status: 'success',
    arguments: JSON.stringify({ agent: 'pi', title: 'Check formatting', task: 'Review formatting' }),
    structured_content: { kivioMcpResult: { id: 'job', thread_id: 'conv-child', status: 'queued' } },
  }
  render(
    <LangContext.Provider value="en">
      <MessageList conversationId="conv-parent" messages={savedHistory(nativeCall)} onOpenConversation={openConversation} />
    </LangContext.Provider>,
  )
  expect(await screen.findByText('Formatting verified.')).toBeVisible()
  expect(screen.queryByText('Delegate task', { exact: true })).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: 'Check formatting' }))
  expect(openConversation).toHaveBeenCalledWith('conv-child')
})

it('reconciles a live running delegate_task call when title is omitted', () => {
  const defaultTitledChild: typeof task = {
    ...task,
    title: 'Delegated task',
    parentMessageId: 'live-reply',
    runtime: 'codex',
    status: 'running',
  }
  const runningCall: ToolCallRecord = {
    id: 'call-live',
    name: 'delegate_task',
    source: 'native',
    status: 'running',
    arguments: JSON.stringify({ agent: 'codex', task: 'Inspect test failures' }),
  }
  const resolved = delegationForMessage([defaultTitledChild], 'live-reply', [runningCall], true)
  expect(resolved.represented.has(runningCall)).toBe(true)
})
