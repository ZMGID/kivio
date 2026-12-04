import { act, render, screen } from '@testing-library/react'
import { expect, it, vi } from 'vitest'
import type { AutomationMeta, AutomationRunEvent } from '../../api/automationContracts'
import { TasksCenter } from './TasksCenter'

const mocks = vi.hoisted(() => ({ list: vi.fn(), receive: null as ((event: AutomationRunEvent) => void) | null }))
vi.mock('../../api/tauri', () => ({
  api: {
    onAutomationChanged: async () => () => {},
    onAutomationRun: async (receive: (event: AutomationRunEvent) => void) => {
      mocks.receive = receive
      return () => {}
    },
  },
  isTauriRuntime: () => true,
}))
vi.mock('../automation/api', () => ({ automationApi: { list: mocks.list } }))
vi.mock('./useScheduledTasks', () => ({ useScheduledTasks: () => ({ tasks: [] }) }))

const automation: AutomationMeta = {
  id: 'auto', name: 'Daily workflow', enabled: true, triggerType: 'trigger.manual', updatedAt: '', lastRunStatus: 'success',
}

it('refreshes a run from another window and keeps the newer incomplete history visible', async () => {
  let finishOlderList!: (items: AutomationMeta[]) => void
  mocks.list.mockResolvedValueOnce([automation])
    .mockImplementationOnce(() => new Promise<AutomationMeta[]>((resolve) => { finishOlderList = resolve }))
    .mockResolvedValueOnce([{ ...automation, lastRunStatus: 'incomplete' }])
  render(<TasksCenter tab="automations" onOpenConversation={() => {}} onCreateByChat={() => {}} />)
  expect(await screen.findByText('上次成功')).toBeVisible()
  act(() => mocks.receive?.({ automationId: 'auto', runId: 'run', kind: 'run_started' }))
  act(() => mocks.receive?.({
    automationId: 'auto', runId: 'run', kind: 'run_finished', status: 'success', historyError: 'disk full',
  }))
  expect(await screen.findByText('运行历史不完整')).toBeVisible()
  await act(async () => { finishOlderList([{ ...automation, lastRunStatus: 'running' }]) })
  expect(screen.queryByText('运行中')).not.toBeInTheDocument()
  expect(screen.queryByText('上次失败')).not.toBeInTheDocument()
  expect(screen.getByRole('button', { name: '立即运行' })).toBeEnabled()
})
