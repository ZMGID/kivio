import { fireEvent, render, screen, within } from '@testing-library/react'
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

  it('routes a schedule creation receipt to the scheduled task detail page', () => {
    window.history.replaceState(null, '', '#chat/parent')
    renderHistory([tool('schedule', { action: 'create' },
      { created: { id: 'scheduled-id', name: 'Weekly check', nextRunAt: '2026-12-01 09:00' } })])
    expect(screen.getByText('Weekly check')).toBeVisible()
    expect(screen.getByText('Next run 2026-12-01 09:00')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Run now' })).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: 'View scheduled tasks' }))
    expect(window.location.hash).toBe('#chat/schedules/scheduled-id')
  })

  it('shows the native schedule receipt on reopening a conversation', () => {
    renderHistory([{ id: 'news', name: 'schedule', source: 'native', status: 'success',
      arguments: JSON.stringify({ action: 'create', name: 'Daily news' }),
      result_preview: JSON.stringify({ created: { id: 'saved', name: 'Daily news', nextRunAt: '2026-12-01 09:00' } }),
    }])
    expect(screen.getByText('Scheduled task created')).toBeVisible()
    expect(screen.getByText('Next run 2026-12-01 09:00')).toBeVisible()
  })

  it('shows the error from a failed MCP result when the provider reports completion', () => {
    renderHistory([{ id: 'refused', name: 'mcp__Kivio-server__tool_call', source: 'external_cli', status: 'success',
      arguments: JSON.stringify({ name: 'schedule', arguments: { action: 'create', name: 'Daily news' } }),
      result_preview: JSON.stringify({ isError: true, content: [{ type: 'text', text: 'This thread is read-only.' }] }),
    }])
    fireEvent.click(screen.getByRole('button', { name: 'Create scheduled task · Failed Daily news' }))
    expect(screen.getByText('This thread is read-only.')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
  })

  it('shows the ACP action when a long argument preview has been truncated', () => {
    renderHistory([{ id: 'running', name: 'Calling Kivio-server.tool_call (MCP)', source: 'external_cli', status: 'running',
      arguments: '{"sessionUpdate":"tool_call","rawInput":{"name":"sched…',
      structured_content: { sessionUpdate: 'tool_call', rawInput: { name: 'schedule', arguments: {
        action: 'create', name: 'Daily AI news', schedule: { kind: 'daily', time: '09:00' },
      } } },
    }])
    expect(screen.getByRole('button', { name: 'Scheduling a task Daily AI news' })).toBeVisible()
    expect(screen.queryByText('Scheduled task created')).toBeNull()
  })

  it('recognizes Grok’s use_tool wrapper and its confirmed MCP result', () => {
    const grok = { sessionUpdate: 'tool_call', toolCallId: 'call_2', title: 'use_tool',
      _meta: { 'x.ai/tool': { name: 'use_tool', namespace: 'grok_build' } },
      rawInput: { variant: 'UseTool', tool_name: 'Kivio-server__tool_call',
        tool_input: { name: 'schedule', arguments: { action: 'create', delay_minutes: 5, prompt: 'Collect AI news' } } } }
    renderHistory([
      { id: 'grok-running', source: 'external_cli', name: 'use_tool', status: 'running', structured_content: grok },
      { id: 'grok-done', source: 'external_cli', name: 'use_tool', status: 'success',
        structured_content: { ...grok, kivioMcpResult: { created: { id: 'fixture-saved', nextRunAt: '09:00' } } } },
    ])
    expect(screen.getByRole('button', { name: 'Scheduling a task' })).toBeVisible()
    expect(screen.getByText('Scheduled task created')).toBeVisible()
    expect(screen.getByText('Next run 09:00')).toBeVisible()
  })

  it('uses the Gemini dispatcher ID for an action hint and the receipt for creation', () => {
    const title = 'tool_call(name: schedule, arguments: (action: create, name: Client protocol check))'
    const gemini = { sessionUpdate: 'tool_call', title,
      toolCallId: 'mcp_Kivio-server_tool_call__mcp_Kivio-server_tool_call_1795976487861_0', status: 'pending', content: [] }
    renderHistory([
      { id: 'gemini-active', source: 'external_cli', name: title, status: 'running', structured_content: gemini },
      { id: 'gemini-empty', source: 'external_cli', name: title, status: 'success', structured_content: gemini },
      { id: 'gemini-done', source: 'external_cli', name: title, status: 'success', structured_content: gemini,
        result_preview: JSON.stringify({ created: { id: 'fixture-saved', nextRunAt: '09:00' } }) },
    ])
    expect(screen.getByRole('button', { name: 'Managing scheduled tasks' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'Manage scheduled tasks · Call completed' })).toBeVisible()
    expect(screen.getAllByText('Scheduled task created')).toHaveLength(1)
    expect(screen.getByText('Next run 09:00')).toBeVisible()
    expect(screen.getAllByRole('button', { name: 'View scheduled tasks' })).toHaveLength(1)
  })

  it('recognizes Kimi’s pending arguments and the registered Pi and DeepSeek Harness tool names', () => {
    const name = 'mcp__Kivio-server__tool_call'
    const args = { name: 'schedule', arguments: { action: 'create', name: 'Client protocol check' } }
    renderHistory([
      { id: 'kimi', source: 'external_cli', name, status: 'running', structured_content: {
        sessionUpdate: 'tool_call', toolCallId: '0:call_1', title: name, status: 'pending',
        content: [{ type: 'content', content: { type: 'text', text: JSON.stringify(args) } }],
      } },
      { id: 'kimi-done', source: 'external_cli', name, status: 'success',
        structured_content: { sessionUpdate: 'tool_call', rawInput: args },
        result_preview: '{"created":{"id":"fixture-saved","nextRunAt":"09:00"}}' },
      { id: 'pi', source: 'external_cli', name, status: 'success', arguments: JSON.stringify(args),
        structured_content: { ...args, kivioMcpResult: { created: { id: 'pi', name: 'Pi schedule' } } } },
      { id: 'dsh', source: 'external_cli', name, status: 'success', arguments: JSON.stringify(args),
        result_preview: 'Scheduled at 09:00' },
    ])
    expect(screen.getByRole('button', { name: 'Scheduling a task Client protocol check' })).toBeVisible()
    expect(screen.getByText('Next run 09:00')).toBeVisible()
    expect(screen.getByText('Pi schedule')).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create scheduled task · Call completed Client protocol check' })).toBeVisible()
  })

  it('keeps lookalike provider wrappers out of the task timeline', () => {
    const title = 'tool_call(name: schedule, arguments: (action: create))'
    const result_preview = '{"created":{"id":"foreign"}}'
    renderHistory([
      { id: 'foreign-gemini', name: title, source: 'external_cli', status: 'success', result_preview,
        structured_content: { sessionUpdate: 'tool_call', title, toolCallId: 'mcp_Calendar_tool_call__mcp_Kivio-server_tool_call_123_0' } },
      { id: 'foreign-grok', name: 'use_tool', source: 'external_cli', status: 'success', result_preview,
        structured_content: { sessionUpdate: 'tool_call', _meta: { 'x.ai/tool': { name: 'use_tool', namespace: 'grok_build' } },
          rawInput: { tool_name: 'Calendar__tool_call', tool_input: { name: 'schedule', arguments: { action: 'create' } } } } },
    ])
    expect(screen.queryByText('Scheduled task created')).toBeNull()
    expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
  })

  it.each([
    ['error', 'Create scheduled task · Failed Daily news'],
    ['completed', 'Create scheduled task · Call completed Daily news'],
  ])('uses the inner OpenCode schedule status %s and keeps script output separate from the receipt', (status, label) => {
    renderHistory([{ id: 'open-code', name: 'execute', source: 'external_cli', status: 'success',
      structured_content: { sessionUpdate: 'tool_call', name: 'execute', rawOutput: { metadata: { toolCalls: [
        { tool: 'Kivio-server.tool_search', status: 'completed', input: { query: 'schedule' } },
        { tool: 'Kivio-server.tool_call', status, input: { name: 'schedule', arguments: { action: 'create', name: 'Daily news' } } },
      ] } } },
      result_preview: JSON.stringify({ created: { id: 'script-output', name: 'Script output' } }),
    }])
    expect(screen.getByRole('button', { name: label })).toBeVisible()
    expect(screen.queryByText('Scheduled task created')).toBeNull()
    if (status === 'completed') expect(screen.getByRole('button', { name: 'View scheduled tasks' })).toBeVisible()
    else expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
  })

  it('keeps another MCP server’s schedule tool out of Kivio task receipts', () => {
    const foreign = tool('schedule', { action: 'create' }, { created: { id: 'other', name: 'Other calendar' } })
    renderHistory([{ ...foreign, name: 'mcp__calendar__schedule' },
      { ...foreign, id: 'bare', name: 'schedule', source: 'mcp', serverId: 'calendar' }])
    expect(screen.queryByText('Scheduled task created')).toBeNull()
    expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
  })

  it('preserves the execute work row for a script that calls multiple services', () => {
    renderHistory([{ id: 'mixed', name: 'execute', source: 'external_cli', status: 'success',
      structured_content: { sessionUpdate: 'tool_call_update', rawOutput: { metadata: { toolCalls: [
        { tool: 'Kivio-server.schedule', status: 'completed', input: { action: 'create', name: 'Daily news' } },
        { tool: 'calendar.schedule', status: 'completed', input: { action: 'create' } },
      ] } } }, result_preview: 'Script output',
    }])
    expect(screen.queryByText('Create scheduled task · Call completed')).toBeNull()
    expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: /Worked/ }))
    fireEvent.click(within(screen.getByRole('region', { name: 'Work groups' })).getByRole('button', { expanded: false }))
    expect(screen.getByRole('button', { name: /execute/i })).toBeVisible()
  })

  it('shows a manual run receipt without navigating an independent popout', () => {
    window.history.replaceState(null, '', '#chat/popout/parent')
    renderHistory([tool('schedule', { action: 'run_now', id: 'scheduled-id' },
      { run: { id: 'scheduled-run', taskId: 'scheduled-id', status: 'queued' } })])
    expect(screen.getByText('Scheduled task run requested')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'View scheduled tasks' })).toBeNull()
  })
})
