import { act, renderHook } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { subscribeSettings } from '../../api/settingsCache'
import type { Settings } from '../../api/tauri'
import { dockApi } from '../dock/api'
import { deviceApi } from '../dock/deviceApi'
import {
  requestDockDiffPreview,
  requestDockMarkdownPreview,
  requestDockPreview,
  requestDockSideAsk,
} from '../dock/dockPreview'
import { insertTextIntoComposer } from '../composerInsert'
import { useRightDock } from './useRightDock'

vi.mock('../../api/settingsCache', () => ({
  peekSettings: () => null,
  subscribeSettings: vi.fn(() => () => {}),
}))

vi.mock('../dock/api', () => ({
  dockApi: { resolveCwd: vi.fn() },
}))
vi.mock('../composerInsert', () => ({
  insertTextIntoComposer: vi.fn(),
}))

const mockResolveCwd = vi.mocked(dockApi.resolveCwd)

function setup(overrides: Partial<Parameters<typeof useRightDock>[0]> = {}) {
  return renderHook(
    (props: Parameters<typeof useRightDock>[0]) => useRightDock(props),
    {
      initialProps: {
        conversationId: 'c1',
        projectId: null,
        agentRuntimeKind: 'builtin',
        ...overrides,
      },
    },
  )
}

beforeEach(() => {
  window.localStorage.clear()
  mockResolveCwd.mockReset()
  mockResolveCwd.mockResolvedValue('C:/work/proj')
})

describe('useRightDock: device events', () => {
  it('shows the Devices tab only when this conversation opens a device', async () => {
    let notify: Parameters<typeof deviceApi.subscribe>[0] = () => {}
    const subscription = vi.spyOn(deviceApi, 'subscribe').mockImplementation(listener => {
      notify = listener
      return () => {}
    })
    try {
      const { result } = setup()
      await act(async () => { notify({ conversationId: 'unrelated', kind: 'opened' }) })
      expect(result.current.open).toBe(false)
      expect(result.current.openTabRequest).toBeNull()

      act(() => { notify({ conversationId: 'c1', kind: 'opened' }) })
      expect(result.current.open).toBe(true)
      expect(result.current.tab).toBe('devices')
      expect(result.current.openTabRequest).toEqual({ tab: 'devices' })
    } finally {
      subscription.mockRestore()
    }
  })
})

describe('useRightDock: workdir', () => {
  it('uses a new worktree immediately for the same conversation and ignores an older directory lookup', async () => {
    let finishOld: (cwd: string) => void = () => {}
    mockResolveCwd.mockImplementationOnce(() => new Promise(resolve => { finishOld = resolve }))
    const { result, rerender } = setup({ projectId: 'p1' })
    const updated = {
      conversationId: 'c1', projectId: 'p1', agentRuntimeKind: 'builtin' as const,
      worktreePath: '/repo-worktrees/c1',
    }
    rerender(updated)
    expect(result.current.workdir).toBe('/repo-worktrees/c1')
    await act(async () => { finishOld('/repo') })
    expect(result.current.workdir).toBe('/repo-worktrees/c1')
  })

  it('uses the default workdir when opening a new non-project chat', async () => {
    const { result, rerender } = setup()
    await act(async () => {})
    expect(mockResolveCwd).toHaveBeenCalledWith('c1', null)
    expect(result.current.workdir).toBe('C:/work/proj')

    mockResolveCwd.mockResolvedValue('/default/work')
    rerender({
      conversationId: null, projectId: null, agentRuntimeKind: 'builtin',
    })
    await act(async () => {})
    expect(result.current.workdir).toBe('/default/work')
  })

  it.each(['builtin', 'external'] as const)('refreshes %s workdir on settings changes and ignores older results', async (kind) => {
    let changed: ((settings: Settings) => void) | undefined
    vi.mocked(subscribeSettings).mockImplementationOnce((listener) => {
      changed = listener
      return () => { changed = undefined }
    })
    const { result, unmount } = setup({ agentRuntimeKind: kind })
    await act(async () => {})
    let finishOld: (cwd: string) => void = () => {}
    mockResolveCwd.mockImplementationOnce(() => new Promise((resolve) => { finishOld = resolve }))
    const settings = (root: string) => ({ chatTools: { nativeTools: { workingDirectory: root } } }) as Settings
    await act(async () => { changed?.(settings('/work/b')) })
    mockResolveCwd.mockResolvedValueOnce('/work/c')
    await act(async () => { changed?.(settings('/work/c')) })
    expect(result.current.workdir).toBe('/work/c')
    await act(async () => { finishOld('/work/b') })
    expect(result.current.workdir).toBe('/work/c')
    unmount()
    expect(changed).toBeUndefined()
  })

  it('re-resolves when the agent runtime kind changes (built-in vs external write dirs differ)', async () => {
    const { rerender } = setup()
    await act(async () => {})
    mockResolveCwd.mockResolvedValue('C:/work/external')
    rerender({
      conversationId: 'c1', projectId: null, agentRuntimeKind: 'external',
    })
    await act(async () => {})
    expect(mockResolveCwd).toHaveBeenCalledTimes(2)
  })

  it('ignores a late resolve for a superseded conversation', async () => {
    let resolveFirst: (cwd: string) => void = () => {}
    mockResolveCwd.mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve }))
    const { result, rerender } = setup()
    mockResolveCwd.mockResolvedValueOnce('C:/second')
    rerender({
      conversationId: 'c2', projectId: null, agentRuntimeKind: 'builtin',
    })
    await act(async () => {})
    expect(result.current.workdir).toBe('C:/second')
    await act(async () => { resolveFirst('C:/first-late') })
    expect(result.current.workdir).toBe('C:/second')
  })

  it.each(['p1', 'p2'])('only retains a read-only titlebar directory while resolving within the same project (%s)', async projectId => {
    const { result, rerender } = setup({ projectId: 'p1' })
    await act(async () => {})
    let finish: (cwd: string) => void = () => {}
    mockResolveCwd.mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    rerender({ conversationId: 'c2', projectId, agentRuntimeKind: 'builtin' })
    expect(result.current).toMatchObject({
      workdir: '',
      workspaceWorkdir: projectId === 'p1' ? 'C:/work/proj' : '',
      workspaceReadOnly: projectId === 'p1',
    })
    await act(async () => { finish('C:/second') })
    expect(result.current).toMatchObject({
      workdir: 'C:/second', workspaceWorkdir: 'C:/second', workspaceReadOnly: false,
    })
  })
})

describe('useRightDock: persisted UI state', () => {
  it('toggles / closes and remembers the open state', () => {
    const { result } = setup()
    const initial = result.current.open
    act(() => result.current.toggle())
    expect(result.current.open).toBe(!initial)
    act(() => result.current.close())
    expect(result.current.open).toBe(false)
    const { result: fresh } = setup()
    expect(fresh.current.open).toBe(false)
  })

  it('openGit / openTasks switch tab and force the dock open', () => {
    const { result } = setup()
    act(() => result.current.close())
    act(() => result.current.openGit())
    expect(result.current).toMatchObject({ open: true, tab: 'git' })
    act(() => result.current.openTasks())
    expect(result.current).toMatchObject({ open: true, tab: 'tasks' })
  })

  it('keeps a newer open request when an older one is acknowledged', () => {
    const { result } = setup()
    act(() => result.current.openGit())
    const first = result.current.openTabRequest
    expect(first).not.toBeNull()
    act(() => result.current.openTasks())
    const second = result.current.openTabRequest
    expect(second).not.toBe(first)
    act(() => result.current.onOpenTabRequestHandled(first!))
    expect(result.current.openTabRequest).toBe(second)
    act(() => result.current.onOpenTabRequestHandled(second!))
    expect(result.current.openTabRequest).toBeNull()
  })

  it('remembers width and tab across mounts', () => {
    const { result } = setup()
    act(() => {
      result.current.setWidth(420)
      result.current.setTab('terminal')
    })
    const { result: fresh } = setup()
    expect(fresh.current.width).toBe(420)
    expect(fresh.current.tab).toBe('terminal')
  })

  it('persists tree expansion per workdir and reloads it when the workdir changes back', async () => {
    const { result, rerender } = setup()
    await act(async () => {})
    act(() => result.current.setTreeExpanded(['src', 'src/chat']))
    expect(result.current.treeExpanded).toEqual(['src', 'src/chat'])

    mockResolveCwd.mockResolvedValue('C:/other')
    rerender({
      conversationId: 'c2', projectId: null, agentRuntimeKind: 'builtin',
    })
    await act(async () => {})
    expect(result.current.treeExpanded).toEqual([])

    mockResolveCwd.mockResolvedValue('C:/work/proj')
    rerender({
      conversationId: 'c1', projectId: null, agentRuntimeKind: 'builtin',
    })
    await act(async () => {})
    expect(result.current.treeExpanded).toEqual(['src', 'src/chat'])
  })
})

describe('useRightDock: preview channels', () => {
  it('resolves a clicked link against its own conversation when the directory lookup is pending', async () => {
    const { result, rerender } = setup()
    await act(async () => {})
    let ready: (cwd: string) => void = () => {}
    mockResolveCwd.mockImplementationOnce(() => new Promise(resolve => { ready = resolve }))
    rerender({ conversationId: 'c2', projectId: null, agentRuntimeKind: 'builtin' })
    act(() => {
      expect(requestDockPreview('old.md', { conversationId: 'c1' })).toBe(false)
      requestDockPreview('docs/first.md', { conversationId: 'c2' })
      requestDockPreview('docs/report.md', { conversationId: 'c2', line: 23 })
    })
    expect(result.current.preview).toBeNull()
    await act(async () => { ready('D:/next-project') })
    expect(result.current.preview).toMatchObject({ workdir: 'D:/next-project', path: 'docs/report.md', line: 23 })
  })

  it('file preview inside the workdir opens files tab, reveals and previews', async () => {
    const { result } = setup()
    await act(async () => {})
    act(() => result.current.close())
    act(() => requestDockPreview('src/a.ts'))
    expect(result.current).toMatchObject({ open: true, tab: 'files' })
    expect(result.current.reveal).toMatchObject({ path: 'src/a.ts', nonce: 1 })
    expect(result.current.preview).toMatchObject({ kind: 'file', workdir: 'C:/work/proj', path: 'src/a.ts', nonce: 1 })
  })

  it('file preview outside the workdir previews without revealing', async () => {
    const { result } = setup()
    await act(async () => {})
    act(() => requestDockPreview('D:/desk/out.md'))
    expect(result.current.reveal).toBeNull()
    expect(result.current.preview).toMatchObject({ kind: 'file', workdir: 'D:/desk', path: 'out.md' })
  })

  it('diff and markdown previews bump the nonce so identical payloads still re-render', () => {
    const { result } = setup()
    act(() => requestDockDiffPreview({ title: 't', patch: 'p' }))
    act(() => requestDockDiffPreview({ title: 't', patch: 'p' }))
    expect(result.current.preview).toMatchObject({ kind: 'diff', title: 't', patch: 'p', nonce: 2 })
    act(() => requestDockMarkdownPreview({ title: '计划', text: '# plan' }))
    expect(result.current.preview).toMatchObject({ kind: 'markdown', title: '计划', text: '# plan', nonce: 3 })
  })

  it('revealInTree and insertMention plumb to the tree / composer', () => {
    const { result } = setup()
    act(() => result.current.revealInTree('src/x.ts'))
    expect(result.current).toMatchObject({ open: true, tab: 'files' })
    expect(result.current.reveal).toMatchObject({ path: 'src/x.ts' })
    result.current.insertMention('src/x.ts')
    expect(insertTextIntoComposer).toHaveBeenCalledWith('@src/x.ts ')
  })

  it('clears pending sideAsk request on conversation switch and consumes handled nonces monotonically', async () => {
    const { result, rerender } = setup({ conversationId: 'conv-a' })
    await act(async () => {})

    act(() => requestDockSideAsk({ quote: 'Conv A quote', sourceMessageId: 'm1' }))
    expect(result.current.sideAsk).toEqual({ quote: 'Conv A quote', sourceMessageId: 'm1', nonce: 1 })

    // Switching conversation clears unconsumed sideAsk so Conv A's quote cannot leak into Conv B.
    rerender({ conversationId: 'conv-b', projectId: null, agentRuntimeKind: 'builtin' })
    await act(async () => {})
    expect(result.current.sideAsk).toBeNull()

    // New request gets a strictly increasing nonce even after clearing, and stale ack is ignored.
    act(() => requestDockSideAsk({ quote: 'Conv B quote', sourceMessageId: 'm2' }))
    expect(result.current.sideAsk).toEqual({ quote: 'Conv B quote', sourceMessageId: 'm2', nonce: 2 })
    act(() => result.current.onSideAskRequestHandled(1))
    expect(result.current.sideAsk).toEqual({ quote: 'Conv B quote', sourceMessageId: 'm2', nonce: 2 })
    act(() => result.current.onSideAskRequestHandled(2))
    expect(result.current.sideAsk).toBeNull()
  })
})
