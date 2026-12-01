import { act, fireEvent, render, screen } from '@testing-library/react'
import { expect, it, vi } from 'vitest'
import type { ScheduledTask, ScheduledTasksChangedEvent } from '../../api/scheduledTaskContracts'
import { api } from '../../api/tauri'
import { chatApi } from '../api'
import { ScheduledTasksCenter } from './ScheduledTasksCenter'

it('shows a task created in chat and opens its bound conversation directly', async () => {
  const task: ScheduledTask = {
    id: 'brief', conversationId: 'news-thread', name: '每日简报', prompt: '收集今天的 AI 和科技新闻。',
    schedule: { kind: 'daily', hour: 9, minute: 0 }, enabled: true, status: 'active', nextRunAt: 2000000000,
    lastRunAt: null, lastError: null, runCount: 0, source: 'chat', createdAt: 1, updatedAt: 1,
  }
  let changed!: (event: ScheduledTasksChangedEvent) => void
  vi.spyOn(api, 'onScheduledTasksChanged').mockImplementation(async handler => {
    changed = handler
    return () => {}
  })
  vi.spyOn(api, 'scheduledTasksSnapshot')
    .mockResolvedValueOnce({ tasks: [], liveRuns: [] })
    .mockResolvedValue({ tasks: [task], liveRuns: [] })
  const openThread = vi.spyOn(chatApi, 'getConversation')
  vi.spyOn(chatApi, 'getConversationSummaries').mockResolvedValue([{
    id: task.conversationId, title: '科技动态', agent_runtime: { kind: 'external', externalAgentId: 'codex' },
    revision: 0, provider_id: '', model: '', message_count: 2, preview: '', created_at: 1, updated_at: 1,
  }])
  const open = vi.fn()
  render(<ScheduledTasksCenter onOpenConversation={open} onCreateByChat={vi.fn()} renderList={body => body} />)
  await screen.findByRole('button', { name: '手动创建' })
  act(() => changed({ taskId: task.id, run: null }))

  const link = await screen.findByRole('link', { name: '打开对话 · 科技动态' })
  expect(screen.getByText(task.prompt)).toBeVisible()
  expect(screen.getByText(/每天 09:00 GMT/)).toBeVisible()
  expect(screen.getByText(/下次执行/)).toBeVisible()
  expect(screen.getByText('codex')).toBeVisible()
  expect(link).toHaveAttribute('href', '#chat/news-thread')
  expect(openThread).not.toHaveBeenCalled()
  fireEvent.click(link)
  expect(open).toHaveBeenCalledWith(task.conversationId)
  expect(screen.queryByRole('dialog')).toBeNull()
})
