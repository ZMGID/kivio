import { render } from '../../test/renderWithNotices'
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { useState } from 'react'
import type { ReactFlowProps } from '@xyflow/react'
import type { AutomationRfNode } from './nodes/FlowNode'
import type { Automation } from '../../api/automationContracts'
import { AutomationEditor } from './AutomationEditor'
import { createBlankAutomation, ensureNodeSpacing } from './graph'
import { setBotsSnapshotLocal } from '../bots/botsStore'

const capture = vi.hoisted(() => ({ flow: null as ReactFlowProps<AutomationRfNode> | null, saved: vi.fn() }))
vi.mock('@xyflow/react', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@xyflow/react')>()
  return {
    ...actual,
    ReactFlow: (props: ReactFlowProps<AutomationRfNode>) => { capture.flow = props; return <div /> },
    ReactFlowProvider: ({ children }: { children: React.ReactNode }) => children,
    useReactFlow: () => ({ screenToFlowPosition: (point: { x: number, y: number }) => point }),
  }
})
vi.mock('../../api/tauri', () => ({ api: {}, isTauriRuntime: () => false }))
vi.mock('./NodeInspector', () => ({ NodeInspector: () => null }))

function Host({ initial }: { initial: Automation }) {
  const [automation, setAutomation] = useState(initial)
  return <AutomationEditor automation={automation} onBack={() => {}} onFlushSave={async () => {}}
    onChange={(next) => { capture.saved(next); setAutomation(next) }} />
}

function fixture(): Automation {
  return {
    ...createBlankAutomation(),
    nodes: [
      { id: 'trigger', type: 'trigger.manual', data: { label: 'manual' }, position: { x: 0, y: 0 } },
      { id: 'next', type: 'action.notify', data: { label: 'notify' }, position: { x: 0, y: 0 } },
    ],
    edges: [{ id: 'edge', source: 'trigger', target: 'next' }],
  }
}

beforeEach(() => {
  capture.saved.mockClear()
  capture.flow = null
  setBotsSnapshotLocal({ bots: [] })
})

describe('AutomationEditor spacing persistence', () => {
  it('persists corrected imported positions and preserves them when reopened', async () => {
    const view = render(<Host initial={fixture()} />)
    await waitFor(() => expect(capture.saved).toHaveBeenCalled())
    const saved = capture.saved.mock.lastCall![0] as Automation
    expect(ensureNodeSpacing(saved.nodes)).toBe(saved.nodes)
    expect(saved.nodes[1].position).not.toEqual({ x: 0, y: 0 })
    view.unmount()
    capture.saved.mockClear()
    render(<Host initial={saved} />)
    expect(capture.flow!.nodes!.map((node) => node.position)).toEqual(saved.nodes.map((node) => node.position))
    expect(capture.saved).not.toHaveBeenCalled()
  })

  it('saves the collision-adjusted position when drag change and drag stop are batched', async () => {
    render(<Host initial={fixture()} />)
    await waitFor(() => expect(capture.saved).toHaveBeenCalled())
    const fixed = capture.flow!.nodes![0].position
    capture.saved.mockClear()
    act(() => {
      capture.flow!.onNodesChange!([{ id: 'next', type: 'position', position: fixed, dragging: true }])
      capture.flow!.onNodeDragStop!(new MouseEvent('mouseup'), capture.flow!.nodes![1], [])
    })
    const saved = capture.saved.mock.lastCall![0] as Automation
    expect(saved.nodes[0].position).toEqual(fixed)
    expect(saved.nodes[1].position).not.toEqual(fixed)
    expect(ensureNodeSpacing(saved.nodes)).toBe(saved.nodes)
    expect(capture.flow!.nodes![1].position).toEqual(saved.nodes[1].position)
  })
})

it('keeps an incomplete workflow disabled and tells the user how to fix it', () => {
  render(<Host initial={createBlankAutomation()} />)
  expect(screen.queryByRole('button', { name: /配置检查/ })).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole('switch'))
  expect(screen.getByRole('switch')).toHaveAttribute('aria-checked', 'false')
  expect(screen.getByRole('alert')).toHaveTextContent('添加并启用一个触发器')
  expect(capture.saved).not.toHaveBeenCalled()
})

it('lets the user pick a trigger starter directly from the empty canvas', () => {
  render(<Host initial={createBlankAutomation()} />)
  fireEvent.click(screen.getAllByRole('button', { name: /手动/ })[0])
  expect(capture.saved).toHaveBeenCalled()
  const saved = capture.saved.mock.lastCall![0] as Automation
  expect(saved.nodes).toHaveLength(1)
  expect(saved.nodes[0].type).toBe('trigger.manual')
})

it('chains action.bot steps with smart Bot handoff defaults and supports Undo / Redo', () => {
  setBotsSnapshotLocal({
    bots: [
      {
        id: 'bot_1',
        slug: 'chief',
        name: '早报总管',
        avatar: { kind: 'mascot', id: 'momo-default' },
        color: '#2563eb',
        homeConversationId: 'conv_1',
        runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
        inheritGlobalL1: true,
        paused: false,
        firstRun: false,
        tidyUp: { enabled: false, every: 'night', consecutiveFailures: 0 },
        itemsStaleDays: 7,
        itemsSeenEventId: 0,
        sortOrder: 0,
        createdAt: 1,
        updatedAt: 1,
        homePath: '/tmp/bot_1',
        soulSummary: '负责早报',
        needsYouCount: 0,
        workingCount: 0,
        waitingCount: 0,
        unseenItemActivity: false,
      },
      {
        id: 'bot_2',
        slug: 'ops',
        name: '运营专员',
        avatar: { kind: 'emoji', emoji: '🚀' },
        color: '#16a34a',
        homeConversationId: 'conv_2',
        runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
        inheritGlobalL1: true,
        paused: false,
        firstRun: false,
        tidyUp: { enabled: false, every: 'night', consecutiveFailures: 0 },
        itemsStaleDays: 7,
        itemsSeenEventId: 0,
        sortOrder: 1,
        createdAt: 2,
        updatedAt: 2,
        homePath: '/tmp/bot_2',
        soulSummary: '负责执行',
        needsYouCount: 0,
        workingCount: 0,
        waitingCount: 0,
        unseenItemActivity: false,
      },
    ],
  })
  render(<Host initial={createBlankAutomation()} />)
  // 1. Add manual trigger
  fireEvent.click(screen.getAllByRole('button', { name: /手动/ })[0])
  // 2. Add first Bot step
  fireEvent.click(screen.getByRole('button', { name: '添加节点' }))
  fireEvent.click(screen.getByRole('button', { name: /数字员工/ }))
  // 3. Add second Bot step — should automatically pick Bot 2 and relay {{output}}!
  fireEvent.click(screen.getByRole('button', { name: '添加节点' }))
  fireEvent.click(screen.getByRole('button', { name: /数字员工/ }))

  let saved = capture.saved.mock.lastCall![0] as Automation
  expect(saved.nodes.map((n) => n.type)).toEqual(['trigger.manual', 'action.bot', 'action.bot'])
  expect(saved.nodes[1].data.bot?.botId).toBe('bot_1')
  expect(saved.nodes[1].data.label).toBe('早报总管')
  expect(saved.nodes[2].data.bot?.botId).toBe('bot_2')
  expect(saved.nodes[2].data.label).toBe('运营专员')
  expect(saved.nodes[2].data.bot?.prompt).toContain('{{output}}')
  expect(saved.edges).toHaveLength(2)

  // 4. Undo removes the second Bot step; Redo restores it
  fireEvent.keyDown(window, { key: 'z', ctrlKey: true })
  saved = capture.saved.mock.lastCall![0] as Automation
  expect(saved.nodes).toHaveLength(2)

  fireEvent.keyDown(window, { key: 'z', ctrlKey: true, shiftKey: true })
  saved = capture.saved.mock.lastCall![0] as Automation
  expect(saved.nodes).toHaveLength(3)
  expect(saved.nodes[2].data.bot?.botId).toBe('bot_2')
})

it('auto-attaches default runtime and context slots when adding action.agent', () => {
  render(<Host initial={createBlankAutomation()} />)
  fireEvent.click(screen.getAllByRole('button', { name: /手动/ })[0])
  fireEvent.click(screen.getByRole('button', { name: '添加节点' }))
  fireEvent.click(screen.getByRole('button', { name: /^Agent\b/ }))

  const saved = capture.saved.mock.lastCall![0] as Automation
  expect(saved.nodes.map((n) => n.type)).toEqual([
    'trigger.manual',
    'action.agent',
    'agent.runtime',
    'agent.context',
  ])
  expect(saved.edges.some((e) => e.targetHandle === 'runtime')).toBe(true)
  expect(saved.edges.some((e) => e.targetHandle === 'context')).toBe(true)
})
