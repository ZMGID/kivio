import { fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { LangContext } from '../components/i18n'
import { MessageList } from './MessageList'
import type { ChatMessage, ChatMessageSegment, ToolCallRecord } from './types'

function tool(name: string, args: unknown, result: unknown): ToolCallRecord {
  return {
    id: name,
    name: `mcp__Kivio-server__${name}`,
    source: 'external_cli',
    status: 'success',
    arguments: JSON.stringify(args),
    result_preview: JSON.stringify({ structuredContent: result }),
  }
}

function renderHistory(tools: ToolCallRecord[], onOpenConversation = vi.fn()) {
  const messages: ChatMessage[] = [{
    id: 'parent-answer', role: 'assistant', timestamp: 1, content: 'Finished processing the request.',
    tool_calls: tools,
    segments: [
      ...tools.map<ChatMessageSegment>((call, order) => ({
        id: `segment-${call.id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: call.id,
      })),
      { id: 'answer', kind: 'text', phase: 'plain', order: tools.length, text: 'Finished processing the request.' },
    ],
  }]
  render(<LangContext.Provider value="en">
    <MessageList conversationId="parent" messages={messages} onOpenConversation={onOpenConversation} />
  </LangContext.Provider>)
  return onOpenConversation
}

afterEach(() => window.history.replaceState(null, '', window.location.pathname + window.location.search))

describe('Kivio action receipts in conversation history', () => {
  it('opens the conversation created directly and the conversation returned by a wrapped fork', () => {
    const open = renderHistory([
      tool('kivio_thread_launch', { title: 'Write docs' }, { thread_id: 'new-thread' }),
      tool('tool_call', { name: 'kivio_thread_transfer', arguments: { action: 'fork' } },
        { thread_id: 'fork-thread', source_thread_id: 'parent', warning: 'Some history was unavailable' }),
    ])
    fireEvent.click(screen.getByRole('button', { name: 'Open Write docs' }))
    fireEvent.click(screen.getByRole('button', { name: 'Open Forked conversation' }))
    expect(open.mock.calls).toEqual([['new-thread'], ['fork-thread']])
    expect(screen.getByText('Some history was unavailable')).toBeVisible()
  })

  it('opens created batch threads by receipt index and keeps item failures visible', () => {
    const open = renderHistory([
      tool('create_threads', { threads: [{ title: 'Review' }, { title: 'Build' }, { title: 'Document' }] },
        { request_id: 'batch', threads: [
          { index: 2, thread_id: 'docs', status: 'queued' },
          { index: 0, thread_id: 'review', status: 'idle' },
          { index: 1, status: 'failed', error: 'Project no longer exists' },
        ] }),
    ])
    expect(screen.getByText('Project no longer exists')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Open Build' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Open Review' }))
    fireEvent.click(screen.getByRole('button', { name: 'Open Document' }))
    expect(open.mock.calls).toEqual([['review'], ['docs']])
  })

  it('routes a schedule creation receipt to the existing scheduled tasks center', () => {
    window.history.replaceState(null, '', '#chat/parent')
    renderHistory([tool('schedule', { action: 'create' },
      { created: { id: 'scheduled-id', name: 'Weekly check', nextRunAt: '2026-12-01 09:00' } })])
    expect(screen.getByText('Weekly check')).toBeVisible()
    expect(screen.getByText('Next run 2026-12-01 09:00')).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: 'View scheduled tasks' }))
    expect(window.location.hash).toBe('#chat/schedules')
  })

  it('shows a manual run receipt without navigating an independent popout', () => {
    window.history.replaceState(null, '', '#chat/popout/parent')
    renderHistory([tool('schedule', { action: 'run_now', id: 'scheduled-id' },
      { run: { id: 'scheduled-run', taskId: 'scheduled-id', status: 'queued' } })])
    expect(screen.getByText('Scheduled task run requested')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
  })
})
