import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import type { ScheduledTask, ScheduledTaskRun, ScheduledTasksChangedEvent } from '../../api/scheduledTaskContracts'
import { api } from '../../api/tauri'
import { chatApi } from '../api'
import { ScheduledTasksCenter } from './ScheduledTasksCenter'

afterEach(() => {
  vi.restoreAllMocks()
  window.history.replaceState(null, '', window.location.pathname + window.location.search)
})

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

it('filters tasks, cancels a live run, and navigates into task detail and run detail', async () => {
  window.history.replaceState(null, '', '#chat/schedules')
  const runningTask: ScheduledTask = {
    id: 'audit', conversationId: 'conv-audit', name: '仓库健康巡检', prompt: '检查测试与依赖状态。',
    schedule: { kind: 'daily', hour: 9, minute: 0 }, enabled: true, status: 'active', nextRunAt: 2000000000,
    lastRunAt: 1999999000, lastRunStatus: 'succeeded', lastError: null, runCount: 3, source: 'user',
    missedRunGraceMinutes: 30, precheck: { command: 'git status --porcelain', timeoutSeconds: 30 },
    usageSummary: { totalTokens: 12000, costUsd: 0.045, knownRuns: 3, pricedRuns: 3 },
    createdAt: 10, updatedAt: 10,
  }
  const webhookTask: ScheduledTask = {
    id: 'hook', conversationId: 'conv-hook', name: '告警回调', prompt: '分析 {{body.alert}}',
    schedule: { kind: 'webhook' }, enabled: false, status: 'active', nextRunAt: null,
    lastRunAt: null, lastRunStatus: null, lastError: null, runCount: 0, source: 'user',
    createdAt: 20, updatedAt: 20,
  }
  const liveRun: ScheduledTaskRun = {
    id: 'run-live', taskId: 'audit', trigger: 'manual', status: 'running',
    scheduledAt: 1999999500, startedAt: 1999999500, finishedAt: null,
    conversationId: 'conv-audit', error: null, createdAt: 1999999500,
  }
  const finishedRun: ScheduledTaskRun = {
    id: 'run-done', taskId: 'audit', trigger: 'schedule', status: 'succeeded',
    scheduledAt: 1999999000, startedAt: 1999999000, finishedAt: 1999999015,
    conversationId: 'conv-audit', error: null, createdAt: 1999999000,
    outputSnapshot: '仓库状态正常，全部测试通过。',
    precheckResult: {
      command: 'git status --porcelain',
      exitCode: 0,
      timedOut: false,
      durationMs: 42,
      stdout: 'M src/app.ts',
      stderr: '',
      stdoutTruncated: false,
      stderrTruncated: false,
      error: null,
    },
    usage: { inputTokens: 800, outputTokens: 200, totalTokens: 1000, costUsd: 0.005 },
  }
  vi.spyOn(api, 'onScheduledTasksChanged').mockResolvedValue(() => {})
  vi.spyOn(api, 'scheduledTasksSnapshot').mockResolvedValue({ tasks: [runningTask, webhookTask], liveRuns: [liveRun] })
  vi.spyOn(api, 'scheduledTaskRuns').mockResolvedValue([finishedRun])
  const cancelSpy = vi.spyOn(api, 'scheduledTaskCancelRun').mockResolvedValue({ ...liveRun, status: 'interrupted' })
  vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
  vi.spyOn(chatApi, 'getConversationSummaries').mockResolvedValue([
    { id: 'conv-audit', title: '巡检对话', revision: 0, provider_id: '', model: '', message_count: 1, preview: '', created_at: 1, updated_at: 1 },
    { id: 'conv-hook', title: '告警对话', revision: 0, provider_id: '', model: '', message_count: 1, preview: '', created_at: 1, updated_at: 1 },
  ])

  render(<ScheduledTasksCenter onOpenConversation={vi.fn()} onCreateByChat={vi.fn()} renderList={body => body} />)
  await screen.findByText('仓库健康巡检')
  expect(screen.getByText('告警回调')).toBeVisible()

  // Search filters list
  fireEvent.change(screen.getByRole('textbox', { name: '搜索名称、项目或提示词…' }), { target: { value: '巡检' } })
  expect(screen.getByText('仓库健康巡检')).toBeVisible()
  expect(screen.queryByText('告警回调')).not.toBeInTheDocument()

  // Cancel live run from list row
  fireEvent.click(screen.getByRole('button', { name: /取消运行/ }))
  await waitFor(() => expect(cancelSpy).toHaveBeenCalledWith('audit', 'run-live'))

  // Open task detail view
  fireEvent.click(screen.getByRole('button', { name: /查看详情 · 仓库健康巡检/ }))
  expect(window.location.hash).toBe('#chat/schedules/audit')
  await screen.findByText('调度与门控')
  expect(screen.getByText('git status --porcelain')).toBeVisible()

  // Open single run detail
  fireEvent.click(await screen.findByRole('button', { name: /成功/ }))
  await screen.findByText('仓库状态正常，全部测试通过。')
  expect(screen.getByText('M src/app.ts')).toBeVisible()
})

it('switches to global runs dashboard and issues a webhook URL in detail view', async () => {
  window.history.replaceState(null, '', '#chat/schedules')
  const webhookTask: ScheduledTask = {
    id: 'hook', conversationId: 'conv-hook', name: 'Webhook 通知', prompt: '处理 {{body}}',
    schedule: { kind: 'webhook' }, enabled: true, status: 'active', nextRunAt: null,
    lastRunAt: 1999999000, lastRunStatus: 'failed', lastError: 'Network error', runCount: 1,
    source: 'user', createdAt: 1, updatedAt: 1,
  }
  const failedRun: ScheduledTaskRun = {
    id: 'run-fail', taskId: 'hook', trigger: 'webhook', status: 'failed',
    scheduledAt: 1999999000, startedAt: 1999999000, finishedAt: 1999999005,
    conversationId: 'conv-hook', error: 'Network error', createdAt: 1999999000,
  }
  vi.spyOn(api, 'onScheduledTasksChanged').mockResolvedValue(() => {})
  vi.spyOn(api, 'scheduledTasksSnapshot').mockResolvedValue({ tasks: [webhookTask], liveRuns: [] })
  vi.spyOn(api, 'scheduledTasksRunsDashboard').mockResolvedValue({
    counts: { successful24h: 4, failed24h: 1, skipped24h: 0, successful7d: 12, failed7d: 2, skipped7d: 1 },
    runs: [{ ...failedRun, taskName: 'Webhook 通知', taskEnabled: true }],
  })
  vi.spyOn(api, 'scheduledTaskRuns').mockResolvedValue([failedRun])
  vi.spyOn(api, 'scheduledTaskWebhookStatus').mockResolvedValue({ active: false, url: null, method: 'POST' })
  const issueSpy = vi.spyOn(api, 'scheduledTaskWebhookIssue').mockResolvedValue({
    active: true, url: 'http://127.0.0.1:41234/hooks/schedule/secret-tok', method: 'POST',
  })
  vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
  vi.spyOn(chatApi, 'getConversationSummaries').mockResolvedValue([
    { id: 'conv-hook', title: 'Webhook 对话', revision: 0, provider_id: '', model: '', message_count: 1, preview: '', created_at: 1, updated_at: 1 },
  ])

  render(<ScheduledTasksCenter onOpenConversation={vi.fn()} onCreateByChat={vi.fn()} renderList={body => body} />)
  await screen.findByText('Webhook 通知')

  // Switch to global runs dashboard
  fireEvent.click(screen.getByRole('tab', { name: '运行看板' }))
  expect(window.location.hash).toBe('#chat/schedules/runs')
  await screen.findByText('Network error')
  expect(screen.getByText('12')).toBeVisible()

  // Click a run row to navigate into its detail, then back to task detail to issue webhook URL
  fireEvent.click(screen.getByRole('button', { name: /Webhook 通知/ }))
  await screen.findByText('重新运行')
  fireEvent.click(screen.getByRole('button', { name: 'Webhook 通知' }))
  const issueButtons = await screen.findAllByRole('button', { name: '生成 URL' })
  fireEvent.click(issueButtons[0])
  await waitFor(() => expect(issueSpy).toHaveBeenCalledWith('hook'))
  await screen.findByText('http://127.0.0.1:41234/hooks/schedule/secret-tok')
})
