import { fireEvent, render, screen, within } from '@testing-library/react'
import { expect, it, vi } from 'vitest'
import { ToolCallBlock } from './ToolCallBlock'
import { lifecycleSubagentProvider } from './segments'
import type { ToolCallRecord } from './types'

it('shows the elapsed time from live and stored tool timestamps in Unix seconds', () => {
  const now = 1_796_014_815
  const clock = vi.spyOn(Date, 'now').mockReturnValue(now * 1000)
  try {
    const call: ToolCallRecord = {
      id: 'timed-grok', name: 'subagent', source: 'external_cli', status: 'running',
      arguments: { provider: 'grok', description: '检查耗时' }, startedAt: now - 12,
    }
    const { rerender } = render(<ToolCallBlock toolCall={call} />)
    expect(screen.getByText('12s')).toBeVisible()
    rerender(<ToolCallBlock toolCall={{ ...call, startedAt: undefined, started_at: now - 12, completed_at: now - 2, status: 'success' }} />)
    expect(screen.getByText('10s')).toBeVisible()
  } finally {
    clock.mockRestore()
  }
})

it('shows a Grok subagent on the shared timeline and opens its result', () => {
  localStorage.setItem('kivio-lang', 'zh')
  HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
  HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
  const call: ToolCallRecord = {
    id: 'grok-spawn', name: 'subagent', source: 'external_cli', status: 'running',
    arguments: { provider: 'grok', description: '检查架构', prompt: '梳理项目入口' },
    structured_content: { subagentProgress: { status: 'running', steps: ['读取目录'] } },
  }
  expect(lifecycleSubagentProvider(call)).toBe('grok')
  const { rerender } = render(<ToolCallBlock toolCall={call} />)
  const row = screen.getByRole('button', { name: '检查架构 Running' })
  expect(within(row).getByTitle('grok').querySelector('.agent-icon')).toHaveStyle({ maskImage: 'url("/agent-icons/grok.svg")' })
  fireEvent.click(row)
  const dialog = within(screen.getByRole('dialog'))
  expect(dialog.getByText('梳理项目入口')).toBeVisible()
  expect(dialog.getByText('读取目录')).toBeVisible()
  rerender(<ToolCallBlock toolCall={{ ...call, status: 'success', result_preview: '找到三个入口' }} />)
  expect(screen.getByRole('button', { name: '检查架构 Completed' })).toBe(row)
  expect(dialog.getByText('找到三个入口')).toBeVisible()
})

it('recognizes saved Grok spawn receipts without presenting output polling as a subagent', () => {
  const call: ToolCallRecord = {
    id: 'old-grok-spawn', name: 'spawn_subagent', source: 'external_cli', status: 'success',
    arguments: { sessionUpdate: 'tool_call', rawInput: { description: '检查历史' },
      _meta: { 'x.ai/tool': { name: 'spawn_subagent', kind: 'task', namespace: 'grok_build' } } },
    result_preview: 'Subagent started in background.\nsubagent_id: 00000000-0000-4000-8000-000000000002',
  }
  expect(lifecycleSubagentProvider(call)).toBe('grok')
  render(<ToolCallBlock toolCall={call} />)
  expect(screen.getByRole('button', { name: '检查历史 Unknown status' })).toBeVisible()
  expect(lifecycleSubagentProvider({ ...call, name: 'get_command_or_subagent_output', arguments: {
    sessionUpdate: 'tool_call', _meta: { 'x.ai/tool': { name: 'get_command_or_subagent_output', kind: 'background_task_action', namespace: 'grok_build' } },
  } })).toBeNull()
})
