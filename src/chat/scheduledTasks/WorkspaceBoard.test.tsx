import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import type { WorkspaceBoardSnapshot } from '../../api/workspaceBoardContracts'
import { dismissNotice, getNotices } from '../../components/appNoticeStore'
import { chatApi } from '../api'
import { dockApi } from '../dock/api'
import { WorkspaceBoardPanel } from './WorkspaceBoardPanel'
import {
  computeDropUpdates,
  createDefaultBoardConfig,
  projectBoardLanes,
  shortenHomePath,
} from './workspaceBoardModel'

afterEach(() => {
  vi.restoreAllMocks()
  window.localStorage.clear()
  getNotices().forEach(notice => dismissNotice(notice.id))
})

function deferred<T>() {
  let resolve: (value: T) => void = () => {}
  const promise = new Promise<T>(done => { resolve = done })
  return { promise, resolve }
}

function makeSnapshot(): WorkspaceBoardSnapshot {
  const nowSec = Math.floor(Date.now() / 1000)
  return {
    config: createDefaultBoardConfig(),
    projects: [
      {
        id: 'proj-kivio',
        name: 'Kivio',
        color: '#2563eb',
        root_path: '/Users/zmair/ZM database/Kivio',
        created_at: 1,
        updated_at: nowSec - 120,
      },
      {
        id: 'proj-probe',
        name: 'Chat Probe',
        color: null,
        root_path: '/Users/zmair/ZM database/Chat Probe',
        created_at: 1,
        updated_at: nowSec - 3600,
      },
    ],
    workspaces: [
      {
        id: JSON.stringify(['proj-kivio', '/Users/zmair/ZM database/Kivio']),
        projectId: 'proj-kivio',
        projectName: 'Kivio',
        projectColor: '#2563eb',
        path: '/Users/zmair/ZM database/Kivio',
        isRoot: true,
        isGitRepo: true,
        branch: 'main',
        headSha: '7d58744',
        detached: false,
        existsOnDisk: true,
        changedFiles: 3,
        conflictedFiles: 0,
        ahead: 2,
        behind: 1,
        status: 'in-progress',
        pinned: false,
        manualOrder: null,
        displayName: null,
        comment: null,
        archived: false,
        lastActivityAt: nowSec - 60,
        conversations: [
          {
            id: 'conv-1',
            title: '优化工作区看板',
            providerId: '',
            model: '',
            agentRuntime: { kind: 'external', externalAgentId: 'antigravity', externalModel: 'gemini-4' },
            updatedAt: nowSec - 60,
            createdAt: nowSec - 300,
            messageCount: 4,
            pinned: false,
          },
          {
            id: 'conv-2',
            title: '核对后端契约',
            providerId: '',
            model: '',
            agentRuntime: { kind: 'external', externalAgentId: 'claude', externalModel: 'sonnet-4.6' },
            updatedAt: nowSec - 180,
            createdAt: nowSec - 400,
            messageCount: 2,
            pinned: false,
          },
          {
            id: 'conv-3',
            title: '整理样式令牌',
            providerId: '',
            model: 'gpt-5',
            agentRuntime: { kind: 'builtin' },
            updatedAt: nowSec - 300,
            createdAt: nowSec - 500,
            messageCount: 3,
            pinned: false,
          },
          {
            id: 'conv-4',
            title: '补充回归单测',
            providerId: '',
            model: '',
            agentRuntime: { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-5-codex' },
            updatedAt: nowSec - 600,
            createdAt: nowSec - 700,
            messageCount: 1,
            pinned: false,
          },
        ],
      },
      {
        id: JSON.stringify(['proj-kivio', '/Users/zmair/ZM database/Kivio-worktrees/kivio-feat01']),
        projectId: 'proj-kivio',
        projectName: 'Kivio',
        projectColor: '#2563eb',
        path: '/Users/zmair/ZM database/Kivio-worktrees/kivio-feat01',
        isRoot: false,
        isGitRepo: true,
        branch: 'feat/board-dnd',
        headSha: 'a1b2c3d',
        detached: false,
        existsOnDisk: true,
        changedFiles: 0,
        conflictedFiles: 0,
        ahead: 0,
        behind: 0,
        status: 'in-review',
        pinned: true,
        manualOrder: null,
        displayName: null,
        comment: '等待合并看板拖拽改动',
        archived: false,
        lastActivityAt: nowSec - 90,
        conversations: [],
      },
    ],
  }
}

describe('workspaceBoardModel', () => {
  it('shortens home paths and computes intra-lane manual reorder patches', () => {
    expect(shortenHomePath('/Users/zmair/ZM database/Kivio')).toBe('~/ZM database/Kivio')
    expect(shortenHomePath('C:\\Users\\zmair\\Projects\\Kivio')).toBe('~/Projects/Kivio')

    const snapshot = makeSnapshot()
    const cardA = { ...snapshot.workspaces[0], id: 'ws-a', status: 'todo' }
    const cardB = { ...snapshot.workspaces[1], id: 'ws-b', status: 'todo' }
    const res = computeDropUpdates({
      fullLaneItems: [cardA, cardB],
      draggedWorkspace: cardB,
      targetStatus: 'todo',
      dropIndex: 0,
      sortBy: 'recent',
      explicitSlot: true,
      now: 1700000,
    })
    expect(res.switchToManual).toBe(true)
    expect(res.patches.map(p => p.id)).toEqual(['ws-b', 'ws-a'])
    expect((res.patches[0].manualOrder ?? 0)).toBeGreaterThan(res.patches[1].manualOrder ?? 0)
  })

  it('filters by query while retaining full lane counts for fraction badges', () => {
    const snapshot = makeSnapshot()
    const projected = projectBoardLanes({
      workspaces: snapshot.workspaces,
      config: snapshot.config,
      query: '核对后端',
      projectId: '',
      pinnedOnly: false,
    })
    expect(projected.totalVisibleCount).toBe(2)
    expect(projected.matchingCount).toBe(1)
    const inProgress = projected.lanes.find(l => l.status.id === 'in-progress')!
    expect(inProgress.totalCount).toBe(1)
    expect(inProgress.items).toHaveLength(1)
    expect(inProgress.items[0].conversations.map(c => c.id)).toEqual(['conv-2'])
  })
})

describe('WorkspaceBoardPanel & WorkspaceBoard', () => {
  it('renders rich cards, filters, customizes status columns, edits details, and creates worktrees', async () => {
    const initial = makeSnapshot()
    vi.spyOn(api, 'onWorkspaceBoardChanged').mockResolvedValue(() => {})
    const snapshotSpy = vi.spyOn(api, 'workspaceBoardSnapshot').mockResolvedValue(initial)
    vi.spyOn(api, 'workspaceBoardProjectGit').mockResolvedValue([])
    const updateConfigSpy = vi.spyOn(api, 'workspaceBoardUpdateConfig').mockImplementation(async patch => ({
      ...initial.config,
      ...(patch.statuses ? { statuses: patch.statuses } : {}),
      ...(patch.columnWidth !== undefined ? { columnWidth: patch.columnWidth } : {}),
      ...(patch.sortBy ? { sortBy: patch.sortBy } : {}),
      ...(patch.showArchived !== undefined ? { showArchived: patch.showArchived } : {}),
      ...(patch.hideEmptyWorkspaces !== undefined ? { hideEmptyWorkspaces: patch.hideEmptyWorkspaces } : {}),
    }))
    const updateItemsSpy = vi.spyOn(api, 'workspaceBoardUpdateItems').mockResolvedValue()
    const createWorkspaceSpy = vi.spyOn(api, 'workspaceBoardCreateWorkspace').mockResolvedValue({
      workspaceId: '["proj-kivio","/tmp/wt-new"]',
      path: '/tmp/wt-new',
      branch: 'kivio/new01',
      conversationId: 'conv-created',
      warnings: ['Could not save the workspace display name'],
    })
    vi.spyOn(dockApi, 'availableEditors').mockResolvedValue(['vscode', 'cursor'])
    vi.spyOn(dockApi, 'gitBranches').mockResolvedValue({
      branches: [{ name: 'main', current: true, upstream: 'origin/main', ahead: 0, behind: 0 }],
      remotes: ['origin'],
      remoteBranches: [],
      defaultBranch: 'main',
    })

    const openConv = vi.fn()
    const newProjectChat = vi.fn()

    render(
      <WorkspaceBoardPanel
        refreshKey={0}
        activeConversationIds={new Set(['conv-4'])}
        onOpenConversation={openConv}
        onNewProjectChat={newProjectChat}
      />,
    )

    // Root card renders git branch, dirty count, shortened path, and collapsed chat indicator
    const rootCard = await screen.findByRole('article', { name: 'Kivio' })
    expect(within(rootCard).getByText('主目录')).toBeVisible()
    expect(within(rootCard).getByText('main')).toBeVisible()
    expect(within(rootCard).getByText('~/ZM database/Kivio')).toBeVisible()
    expect(within(rootCard).getByText('3 处改动')).toBeVisible()
    expect(within(rootCard).getByText(/↑2/)).toBeVisible()

    // Expand remaining conversation and verify active indicator + click navigation
    const moreBtn = within(rootCard).getByRole('button', { name: /另有 1 条对话/ })
    expect(within(moreBtn).getByText('运行中')).toBeVisible()
    fireEvent.click(moreBtn)
    fireEvent.click(within(rootCard).getByRole('button', { name: /补充回归单测/ }))
    expect(openConv).toHaveBeenCalledWith('conv-4')

    // Secondary worktree card renders note and pinned state, while idle Pin Drop Bar is hidden
    const wtCard = screen.getByRole('article', { name: 'feat/board-dnd' })
    expect(within(wtCard).getByText('等待合并看板拖拽改动')).toBeVisible()
    expect(screen.queryByText('拖到这里置顶，保留当前状态')).toBeNull()

    // Right-click card opens context menu: move to Done & edit details
    fireEvent.contextMenu(wtCard)
    const menu = await screen.findByRole('menu')
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: '已完成' }))
    await waitFor(() => expect(updateItemsSpy).toHaveBeenCalledWith([
      { id: initial.workspaces[1].id, status: 'done' },
    ]))

    fireEvent.contextMenu(screen.getByRole('article', { name: 'feat/board-dnd' }))
    fireEvent.click(within(await screen.findByRole('menu')).getByRole('menuitem', { name: '编辑名称与备注…' }))
    const editDialog = await screen.findByRole('dialog', { name: '编辑工作区信息' })
    fireEvent.change(within(editDialog).getByLabelText('显示名称'), { target: { value: '拖拽重构分支' } })
    fireEvent.click(within(editDialog).getByRole('button', { name: '保存' }))
    await waitFor(() => expect(updateItemsSpy).toHaveBeenCalledWith([
      {
        id: initial.workspaces[1].id,
        displayName: '拖拽重构分支',
        comment: '等待合并看板拖拽改动',
      },
    ]))
    expect(screen.getByRole('article', { name: '拖拽重构分支' })).toBeVisible()

    // Board settings: add a custom status column
    fireEvent.click(screen.getByRole('button', { name: '看板设置' }))
    const settingsPopover = await screen.findByRole('dialog', { name: '看板设置' })
    fireEvent.click(within(settingsPopover).getByRole('button', { name: '添加状态列' }))
    await waitFor(() => expect(updateConfigSpy).toHaveBeenCalled())
    fireEvent.keyDown(window, { key: 'Escape' })

    // Create workspace in Todo lane via `+` button
    fireEvent.click(screen.getAllByRole('button', { name: '在「待办」中新建工作区' })[0])
    const createDialog = await screen.findByRole('dialog', { name: '新建工作区' })
    fireEvent.change(within(createDialog).getByLabelText('新分支名称'), { target: { value: 'feat/todo-item' } })
    fireEvent.click(within(createDialog).getByRole('button', { name: '创建并开始对话' }))

    await waitFor(() => expect(createWorkspaceSpy).toHaveBeenCalledWith(expect.objectContaining({
      projectId: 'proj-kivio',
      mode: 'new_worktree',
      status: 'todo',
      branchName: 'feat/todo-item',
      openChat: true,
    })))
    expect(snapshotSpy).toHaveBeenCalledTimes(2)
    expect(openConv).toHaveBeenCalledWith('conv-created')
    expect(getNotices()).toContainEqual(expect.objectContaining({
      tone: 'warning',
      message: expect.stringContaining('/tmp/wt-new'),
    }))
  })

  it('opens catalog conversations immediately and adds Git results as each project finishes', async () => {
    const initial = makeSnapshot()
    const [root, worktree] = initial.workspaces
    const otherProject = initial.projects[1]
    const otherRoot = {
      ...root,
      id: JSON.stringify([otherProject.id, otherProject.root_path]),
      projectId: otherProject.id,
      projectName: otherProject.name,
      path: otherProject.root_path ?? '',
      conversations: [],
      branch: null,
      changedFiles: 0,
      ahead: 0,
      behind: 0,
    }
    const catalog = { ...initial, workspaces: [
      { ...root, branch: null, changedFiles: 0, ahead: 0, behind: 0 },
      otherRoot,
    ] }
    const fastGit = deferred<WorkspaceBoardSnapshot['workspaces']>()
    const slowGit = deferred<WorkspaceBoardSnapshot['workspaces']>()
    vi.spyOn(api, 'onWorkspaceBoardChanged').mockResolvedValue(() => {})
    vi.spyOn(api, 'workspaceBoardSnapshot').mockResolvedValue(catalog)
    vi.spyOn(api, 'workspaceBoardProjectGit').mockImplementation(projectId =>
      projectId === root.projectId ? fastGit.promise : slowGit.promise,
    )
    vi.spyOn(api, 'workspaceBoardUpdateItems').mockResolvedValue()
    vi.spyOn(dockApi, 'availableEditors').mockResolvedValue([])
    const openConversation = vi.fn()

    render(<WorkspaceBoardPanel
      refreshKey={0}
      activeConversationIds={new Set()}
      onOpenConversation={openConversation}
      onNewProjectChat={vi.fn()}
    />)

    const card = await screen.findByRole('article', { name: 'Kivio' })
    fireEvent.click(within(card).getByRole('button', { name: /优化工作区看板/ }))
    expect(openConversation).toHaveBeenCalledWith('conv-1')
    expect(within(card).queryByText('3 处改动')).toBeNull()
    expect(screen.queryByRole('article', { name: 'feat/board-dnd' })).toBeNull()

    fireEvent.contextMenu(card)
    fireEvent.click(within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: '待办' }))
    await act(async () => fastGit.resolve([{ ...root, conversations: [] }, worktree]))

    expect(screen.getByRole('article', { name: 'feat/board-dnd' })).toBeVisible()
    const updatedCard = screen.getByRole('article', { name: 'Kivio' })
    expect(within(updatedCard).getByText('3 处改动')).toBeVisible()
    expect(within(updatedCard).getByRole('button', { name: /优化工作区看板/ })).toBeVisible()
    fireEvent.contextMenu(updatedCard)
    expect(within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: '待办' })).toBeChecked()
    expect(screen.getByText('加载中…')).toBeVisible()

    await act(async () => slowGit.resolve([{ ...otherRoot, branch: 'other-main' }]))
    expect(within(screen.getByRole('article', { name: otherProject.name })).getByText('other-main')).toBeVisible()
    expect(screen.queryByText('加载中…')).toBeNull()
  })

  it('shows cached worktrees on a new mount and removes them after a successful rescan', async () => {
    const initial = makeSnapshot()
    const [root, cachedWorktree] = initial.workspaces
    const cached = {
      ...initial,
      projects: initial.projects.slice(0, 1),
      workspaces: [{ ...root, branch: null, changedFiles: 0 }],
      cachedGit: [{ ...root, conversations: [] }, cachedWorktree],
    }
    const refreshed = deferred<WorkspaceBoardSnapshot['workspaces']>()
    vi.spyOn(api, 'onWorkspaceBoardChanged').mockResolvedValue(() => {})
    vi.spyOn(api, 'workspaceBoardSnapshot').mockResolvedValue(cached)
    vi.spyOn(api, 'workspaceBoardProjectGit')
      .mockRejectedValueOnce(new Error('Git unavailable'))
      .mockReturnValue(refreshed.promise)
    vi.spyOn(dockApi, 'availableEditors').mockResolvedValue([])
    const props = {
      activeConversationIds: new Set<string>(),
      onOpenConversation: vi.fn(),
      onNewProjectChat: vi.fn(),
    }

    const { rerender } = render(<WorkspaceBoardPanel {...props} refreshKey={0} />)
    expect(await screen.findByRole('article', { name: 'feat/board-dnd' })).toBeVisible()
    expect(within(screen.getByRole('article', { name: 'Kivio' })).getByText('3 处改动')).toBeVisible()

    rerender(<WorkspaceBoardPanel {...props} refreshKey={1} />)
    expect(screen.getByRole('article', { name: 'feat/board-dnd' })).toBeVisible()
    await act(async () => refreshed.resolve([{ ...root, conversations: [], changedFiles: 1 }]))

    expect(screen.queryByRole('article', { name: 'feat/board-dnd' })).toBeNull()
    const refreshedRoot = screen.getByRole('article', { name: 'Kivio' })
    expect(within(refreshedRoot).getByText('1 处改动')).toBeVisible()
    expect(within(refreshedRoot).getByRole('button', { name: /优化工作区看板/ })).toBeVisible()
  })

  it('migrates legacy localStorage pin and status keys once into backend items', async () => {
    const wsId = JSON.stringify(['proj-kivio', '/Users/zmair/ZM database/Kivio'])
    window.localStorage.setItem(`kivio.workspace-board.v1.pin.${wsId}`, '1')
    window.localStorage.setItem(`kivio.workspace-board.v1.status.${wsId}`, 'todo')

    vi.spyOn(api, 'onWorkspaceBoardChanged').mockResolvedValue(() => {})
    vi.spyOn(api, 'workspaceBoardSnapshot').mockResolvedValue(makeSnapshot())
    vi.spyOn(api, 'workspaceBoardProjectGit').mockResolvedValue([])
    const migrateSpy = vi.spyOn(api, 'workspaceBoardUpdateItems').mockResolvedValue()
    vi.spyOn(dockApi, 'availableEditors').mockResolvedValue([])

    render(
      <WorkspaceBoardPanel
        refreshKey={0}
        activeConversationIds={new Set()}
        onOpenConversation={vi.fn()}
        onNewProjectChat={vi.fn()}
      />,
    )

    await waitFor(() => expect(migrateSpy).toHaveBeenCalledWith([
      { id: wsId, pinned: true, status: 'todo' },
    ]))
    expect(window.localStorage.getItem(`kivio.workspace-board.v1.pin.${wsId}`)).toBeNull()
  })

  it('falls back cleanly to existing catalog commands when host binary lacks workspace_board_snapshot', async () => {
    vi.spyOn(api, 'onWorkspaceBoardChanged').mockResolvedValue(() => {})
    vi.spyOn(api, 'workspaceBoardSnapshot').mockRejectedValue(
      new Error('Command workspace_board_snapshot not found'),
    )
    vi.spyOn(dockApi, 'availableEditors').mockResolvedValue([])
    vi.spyOn(chatApi, 'getProjects').mockResolvedValue([
      {
        id: 'proj-probe',
        name: 'Chat Probe',
        root_path: '/Users/zmair/ZM database/Chat Probe',
        created_at: 1,
        updated_at: 10,
      },
    ])
    const conversations = deferred<Awaited<ReturnType<typeof chatApi.getConversations>>>()
    vi.spyOn(chatApi, 'getConversations').mockReturnValue(conversations.promise)

    render(
      <WorkspaceBoardPanel
        refreshKey={0}
        activeConversationIds={new Set()}
        onOpenConversation={vi.fn()}
        onNewProjectChat={vi.fn()}
      />,
    )

    const card = await screen.findByRole('article', { name: 'Chat Probe' })
    expect(within(card).queryByText('查看上下文')).toBeNull()

    await act(async () => conversations.resolve([
      {
        id: 'conv-probe',
        title: '查看上下文',
        project_id: 'proj-probe',
        revision: 0,
        provider_id: '',
        model: '',
        agent_runtime: { kind: 'external', externalAgentId: 'claude', externalModel: 'sonnet' },
        message_count: 2,
        preview: '',
        created_at: 5,
        updated_at: 20,
      },
    ]))
    expect(within(card).getByText('查看上下文')).toBeVisible()
    expect(screen.queryByText(/工作区板加载失败/)).toBeNull()

    // Editing status in fallback mode persists into v2 localStorage without error
    fireEvent.contextMenu(card)
    fireEvent.click(within(await screen.findByRole('menu')).getByRole('menuitemradio', { name: '待办' }))
    expect(window.localStorage.getItem('kivio.workspace-board.v2.items')).toContain('"status":"todo"')
  })
})
