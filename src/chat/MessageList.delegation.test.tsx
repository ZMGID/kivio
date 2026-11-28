import { act, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { LangContext } from '../components/i18n'
import type { DelegationChild } from './delegation'
import { MessageList } from './MessageList'
import type { ChatMessage, ToolCallRecord } from './types'

vi.mock('@tauri-apps/api/core', async importOriginal => ({
  ...await importOriginal<typeof import('@tauri-apps/api/core')>(),
  invoke: vi.fn(),
}))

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

afterEach(() => { vi.useRealTimers(); vi.clearAllMocks() })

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

it('displays and opens a child before the parent CLI reports a tool result, then restores its completed output', async () => {
  vi.useFakeTimers()
  const openConversation = vi.fn()
  let child = task
  projection(() => [child])
  const mount = (toolCall?: ToolCallRecord) => render(<LangContext.Provider value="en">
    <MessageList conversationId="conv-parent" messages={savedHistory(toolCall)} onOpenConversation={openConversation} />
  </LangContext.Provider>)
  const first = mount()
  await act(async () => {})
  expect(screen.getByText('Reading source files', { exact: true })).toBeVisible()
  expect(invoke).toHaveBeenCalledWith('chat_get_delegation_projection', { conversationId: 'conv-parent' })
  fireEvent.click(screen.getByRole('button', { name: 'Check formatting' }))
  expect(openConversation).toHaveBeenCalledWith('conv-child')

  child = { ...child, waitingForInput: true }
  await act(async () => { await vi.advanceTimersByTimeAsync(500) })
  expect(screen.getByText('Awaiting input', { exact: true })).toBeVisible()
  child = { ...child, status: 'completed', waitingForInput: false, activity: null, result: 'Formatting verified.' }
  await act(async () => { await vi.advanceTimersByTimeAsync(500) })
  expect(screen.getByText('Formatting verified.')).toBeVisible()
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

it('exposes a remote receipt without navigating to a fabricated local conversation', async () => {
  projection(() => [])
  const remote = { ...tool, result_preview: JSON.stringify({ id: 'peer:e:j', thread_id: 'peer:e:j', status: 'queued' }) }
  render(<LangContext.Provider value="en"><MessageList conversationId="conv-parent" messages={savedHistory(remote)} onOpenConversation={vi.fn()} /></LangContext.Provider>)
  expect(await screen.findByText('Submitted to linked environment')).toBeVisible()
  const row = screen.getByText('Submitted to linked environment').closest('button')
  expect(row).toHaveAttribute('aria-haspopup', 'dialog')
})
