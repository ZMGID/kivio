import { act, fireEvent, render, screen } from '@testing-library/react'
import { beforeEach, expect, it, vi } from 'vitest'
import type { AutomationRun } from '../../api/automationContracts'
import { createBlankAutomation } from './graph'
import { RunDetails } from './RunDetails'

const { getRun, onBotPeerChanged } = vi.hoisted(() => ({ getRun: vi.fn(), onBotPeerChanged: vi.fn() }))
vi.mock('./api', () => ({ automationApi: { getRun } }))
vi.mock('../../api/tauri', async (importOriginal) => {
  const original = await importOriginal<typeof import('../../api/tauri')>()
  return { ...original, api: { ...original.api, onBotPeerChanged } }
})
const run: AutomationRun = {
  id: 'old', automationId: 'auto', origin: 'manual', status: 'error', startedAt: '2026-10-03T00:00:00Z',
  nodes: [{ nodeId: 'removed', nodeType: 'action.http', status: 'error', error: 'HTTP 503',
    input: { text: 'recorded input', json: { query: 'old' } }, output: 'response preview' }],
}
beforeEach(() => {
  getRun.mockReset()
  onBotPeerChanged.mockReset()
})

it('shows stored input, failure and preview even when the node no longer exists', async () => {
  getRun.mockResolvedValue(run)
  render(<RunDetails automation={createBlankAutomation()} runId="old" onClose={() => {}} onLocate={() => {}} />)
  await screen.findByText('HTTP 503')
  expect(screen.getByText(/recorded input/)).toBeInTheDocument()
  expect(screen.getByText('response preview')).toBeInTheDocument()
  expect(screen.getByText('此节点已从画布删除。')).toBeInTheDocument()
  expect(screen.queryByRole('button', { name: '定位到画布' })).not.toBeInTheDocument()
})

it('retries failed reads and ignores late results from a previously selected run', async () => {
  let finish!: (run: AutomationRun) => void
  getRun.mockImplementationOnce(() => new Promise<AutomationRun>((resolve) => { finish = resolve }))
  const props = { automation: createBlankAutomation(), onClose: () => {}, onLocate: () => {} }
  const view = render(<RunDetails {...props} runId="old" />)
  getRun.mockRejectedValueOnce(new Error('read failed'))
  view.rerender(<RunDetails {...props} runId="new" />)
  await screen.findByText('read failed')
  getRun.mockResolvedValue({ ...run, id: 'new', nodes: [] })
  fireEvent.click(screen.getByRole('button', { name: '重试' }))
  await screen.findByText('没有节点记录。')
  await act(async () => { finish(run) })
  expect(screen.queryByText('HTTP 503')).not.toBeInTheDocument()
})

it('shows the Bot reply when the corresponding handoff finishes after the run', async () => {
  const node = { nodeId: 'bot', nodeType: 'action.bot', status: 'success' }
  getRun.mockResolvedValue({ ...run, status: 'success', nodes: [{
    ...node, handoff: { requestId: 'handoff', status: { phase: 'waiting' } },
  }] })
  const unsubscribe = vi.fn()
  let notify: ((id: string) => void) | undefined
  onBotPeerChanged.mockImplementation(async (listener: (id: string) => void) => {
    notify = listener
    return unsubscribe
  })
  const view = render(<RunDetails automation={createBlankAutomation()} runId="old" onClose={() => {}} onLocate={() => {}} />)
  await screen.findByText('等待 Bot 回执')
  getRun.mockResolvedValue({ ...run, status: 'success', nodes: [{
    ...node, handoff: { requestId: 'handoff', status: { phase: 'completed', detail: '巡检完成' } },
  }] })
  act(() => notify?.('handoff'))
  await screen.findByText('Bot 已完成')
  fireEvent.click(screen.getByText('Bot 已完成'))
  expect(screen.getByText('巡检完成')).toBeVisible()
  view.unmount()
  expect(unsubscribe).toHaveBeenCalledOnce()
})
