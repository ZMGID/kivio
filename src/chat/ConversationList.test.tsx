import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { chatApi } from './api'
import { dockApi } from './dock/api'
import { cacheKey, resetPullRequestCache, writeCache } from './dock/pullRequestCache'
import { ConversationList } from './ConversationList'
import type { ConversationListItem } from './types'

const conversation: ConversationListItem = {
  id: 'conversation-1',
  title: '原会话标题',
  preview: '最近一条消息',
  provider_id: 'provider',
  model: 'model',
  message_count: 2,
  created_at: 1,
  updated_at: 1,
}

const listProps = {
  conversations: [conversation] as ConversationListItem[],
  projects: [] as [],
  sets: [] as [],
  lang: 'zh' as const,
  onSelectConversation: vi.fn(),
  onRenameConversation: vi.fn(),
  onRegenerateConversationTitle: vi.fn(),
  onTogglePinConversation: vi.fn(),
  onArchiveConversation: vi.fn(),
  onExportConversation: vi.fn(),
  onDeleteConversation: vi.fn(),
  onMoveConversationToProject: vi.fn(),
  onMoveConversationToSet: vi.fn(),
}

function renderList(onRenameConversation = vi.fn()) {
  render(
    <ConversationList
      {...listProps}
      onRenameConversation={onRenameConversation}
    />,
  )
  return onRenameConversation
}

afterEach(() => {
  vi.restoreAllMocks()
  resetPullRequestCache()
})

describe('ConversationList project branch', () => {
  it.each(['main', 'feature/a-long-sidebar-refinement', null])('shows the actual Git branch %s only for a repository', async (head) => {
    const query = vi.spyOn(dockApi, 'gitSnapshot').mockResolvedValue({
      state: { status: head ? 'ready' : 'not_repo', head: head ?? '', repoRoot: '/project', upstream: null, ahead: 0, behind: 0, stashCount: 0, entries: [] },
      diffStat: null,
    })
    render(<ConversationList {...listProps} cardLayout
      conversations={[{ ...conversation, project_id: 'project' }]}
      projects={[{ id: 'project', name: 'Kivio', root_path: '/project', created_at: 1, updated_at: 1 }]}
    />)
    await waitFor(() => expect(query).toHaveBeenCalled())
    if (head) expect(await screen.findByTitle(head)).toHaveTextContent(head)
    else expect(screen.queryByText('main')).not.toBeInTheDocument()
  })
})

describe('ConversationList project logo', () => {
  it('keeps the project label when its logo loads or fails to render', async () => {
    vi.spyOn(dockApi, 'projectIcon').mockResolvedValue('data:image/png;base64,logo')
    const { container } = render(<ConversationList {...listProps} cardLayout
      conversations={[{ ...conversation, project_id: 'project' }]}
      projects={[{ id: 'project', name: 'My project', root_path: '/logo-project', created_at: 1, updated_at: 1 }]}
    />)
    await waitFor(() => expect(container.querySelector('img')).toHaveAttribute('src', 'data:image/png;base64,logo'))
    expect(screen.getByTitle('My project')).toBeVisible()
    fireEvent.error(container.querySelector('img')!)
    expect(container.querySelector('img')).not.toBeInTheDocument()
    expect(screen.getByTitle('My project')).toBeVisible()
  })
})

describe('ConversationList inline rename', () => {
  it('opens rename input on double click and commits with Enter', async () => {
    const user = userEvent.setup()
    const onRename = renderList()

    await user.dblClick(screen.getByRole('button', { name: '原会话标题' }))
    const input = screen.getByDisplayValue('原会话标题')
    await user.clear(input)
    await user.type(input, '改名后的会话')
    await user.keyboard('{Enter}')

    expect(onRename).toHaveBeenCalledOnce()
    expect(onRename).toHaveBeenCalledWith('conversation-1', '改名后的会话')
  })
})

describe('ConversationList pin and archive', () => {
  it('toggles pin from the row pin button', async () => {
    const user = userEvent.setup()
    const onTogglePin = vi.fn()
    render(
      <ConversationList
        {...listProps}
        onTogglePinConversation={onTogglePin}
      />,
    )

    await user.click(screen.getByRole('button', { name: '置顶聊天' }))
    expect(onTogglePin).toHaveBeenCalledOnce()
    expect(onTogglePin).toHaveBeenCalledWith('conversation-1', true)
  })

  it('archives from the row archive button', async () => {
    const user = userEvent.setup()
    const onArchive = vi.fn()
    render(
      <ConversationList
        {...listProps}
        onArchiveConversation={onArchive}
      />,
    )

    await user.click(screen.getByRole('button', { name: '归档' }))
    expect(onArchive).toHaveBeenCalledOnce()
    expect(onArchive).toHaveBeenCalledWith('conversation-1')
  })

  it('collapses the archived row without remounting the rows below it', async () => {
    const user = userEvent.setup()
    const second: ConversationListItem = {
      ...conversation,
      id: 'conversation-2',
      title: '留下的对话',
    }
    render(
      <ConversationList
        {...listProps}
        conversations={[conversation, second]}
      />,
    )
    const remaining = screen.getByRole('button', { name: '留下的对话' })

    await user.click(screen.getAllByRole('button', { name: '归档' })[0])

    expect(screen.queryByRole('button', { name: '原会话标题' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '留下的对话' })).toBe(remaining)
  })

  it('opens context menu on right-click without rename, pin, or native session', async () => {
    const user = userEvent.setup()
    const { container } = render(<ConversationList {...listProps} />)

    const row = container.querySelector('.kv-conv-row')
    expect(row).toBeTruthy()
    await user.pointer({ keys: '[MouseRight>]', target: row as Element })

    expect(screen.getByRole('menuitem', { name: '重新生成标题' })).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: '重命名' })).not.toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: '置顶聊天' })).not.toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: /原生会话/ })).not.toBeInTheDocument()
  })

  it('shows the bound native session id for local CLI conversations', async () => {
    const user = userEvent.setup()
    vi.spyOn(chatApi, 'getExternalNativeSessionId').mockResolvedValue(
      '0194abcd-61e2-7113-b077-58d3d91fb3d7',
    )
    const { container } = render(
      <ConversationList
        {...listProps}
        conversations={[
          {
            ...conversation,
            agent_runtime: { kind: 'external', externalAgentId: 'codex' },
          },
        ]}
      />,
    )

    const row = container.querySelector('.kv-conv-row')
    expect(row).toBeTruthy()
    await user.pointer({ keys: '[MouseRight>]', target: row as Element })

    await waitFor(() => {
      expect(screen.getByRole('menuitem', { name: /原生会话/ })).toHaveTextContent('0194abcd')
    })
  })

  it('regenerates title from the context menu', async () => {
    const user = userEvent.setup()
    const onRegenerate = vi.fn()
    const { container } = render(
      <ConversationList
        {...listProps}
        onRegenerateConversationTitle={onRegenerate}
      />,
    )

    const row = container.querySelector('.kv-conv-row')
    expect(row).toBeTruthy()
    await user.pointer({ keys: '[MouseRight>]', target: row as Element })

    await user.click(screen.getByRole('menuitem', { name: '重新生成标题' }))
    expect(onRegenerate).toHaveBeenCalledWith('conversation-1')
  })

  it.each(['replacement before exit', 'exit before replacement'] as const)('keeps the second conversation menu when React batches %s', (order) => {
    vi.useFakeTimers()
    try {
      const onRegenerate = vi.fn()
      const second = { ...conversation, id: 'conversation-2', title: '下一条会话' }
      render(<ConversationList {...listProps} conversations={[conversation, second]} onRegenerateConversationTitle={onRegenerate} />)
      const firstRow = screen.getByRole('button', { name: conversation.title })
      const secondRow = screen.getByRole('button', { name: second.title })
      fireEvent.contextMenu(firstRow, { button: 2 })
      expect(screen.getByRole('menuitem', { name: '重新生成标题' })).toBeVisible()
      fireEvent.mouseDown(secondRow, { button: 2 })
      const replace = () => { fireEvent.contextMenu(secondRow, { button: 2 }) }
      act(() => {
        if (order === 'replacement before exit') replace()
        vi.advanceTimersByTime(400)
        if (order === 'exit before replacement') replace()
      })
      fireEvent.click(screen.getByRole('menuitem', { name: '重新生成标题' }))
      expect(onRegenerate.mock.calls).toEqual([[second.id]])
      act(() => { vi.advanceTimersByTime(400) })
      expect(screen.queryByRole('menuitem', { name: '重新生成标题' })).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('ConversationList generating wave', () => {
  it.each([
    { compact: true },
    { cardLayout: true },
    {},
  ])('shows the running wave before the title in %j and keeps the title selectable', async layout => {
    const user = userEvent.setup()
    const onSelect = vi.fn()
    const props = { ...listProps, ...layout, onSelectConversation: onSelect }
    const view = render(<ConversationList {...props} generatingConversationIds={new Set([conversation.id])} />)
    const wave = screen.getByRole('status', { name: '正在生成' })
    const title = screen.getByRole('button', { name: conversation.title })
    expect(wave.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(wave.closest('.kv-conv-trailing')).toBeNull()
    await user.click(title)
    expect(onSelect).toHaveBeenCalledWith(conversation.id, conversation)

    view.rerender(<ConversationList {...props} />)
    expect(screen.queryByRole('status', { name: '正在生成' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: conversation.title })).toBe(title)
    expect(wave).toBeInTheDocument()
    expect(wave).toHaveAttribute('aria-hidden', 'true')
    expect(title.previousElementSibling?.querySelector('svg')).not.toBeInTheDocument()

    view.rerender(<ConversationList {...props} generatingConversationIds={new Set([conversation.id])} />)
    expect(screen.getByRole('status', { name: '正在生成' })).toBe(wave)
    expect(wave).not.toHaveAttribute('aria-hidden')
  })

  it('still fires pin while generating — the wave must not swallow the click', async () => {
    const user = userEvent.setup()
    const onTogglePin = vi.fn()
    render(
      <ConversationList
        {...listProps}
        generatingConversationIds={new Set(['conversation-1'])}
        onTogglePinConversation={onTogglePin}
      />,
    )
    expect(screen.getByRole('status', { name: '正在生成' })).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '置顶聊天', hidden: true }))
    expect(onTogglePin).toHaveBeenCalledWith('conversation-1', true)
  })

  it('keeps the pin marker and shows the wave when a pinned conversation is generating', () => {
    const { container } = render(
      <ConversationList
        {...listProps}
        conversations={[{ ...conversation, pinned: true }]}
        generatingConversationIds={new Set(['conversation-1'])}
      />,
    )

    const trailing = container.querySelector('.kv-conv-trailing')
    expect(trailing).toHaveAttribute('data-pinned')
    expect(container.querySelector('.kv-conv-meta svg')).toBeInTheDocument()
    expect(screen.getByRole('status', { name: '正在生成' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: '取消置顶' })).toBeInTheDocument()
  })
})

describe('ConversationList folder marker and metadata slots', () => {
  it('omits the project glyph from single-line rows while keeping the project name in tooltip', () => {
    vi.spyOn(dockApi, 'projectIcon').mockResolvedValue(null)
    render(
      <ConversationList
        {...listProps}
        showFolderLabel
        conversations={[{ ...conversation, project_id: 'project' }]}
        projects={[{ id: 'project', name: 'Kivio Mobile', root_path: '/p', created_at: 1, updated_at: 1 }]}
      />,
    )
    expect(screen.queryByLabelText('Kivio Mobile')).not.toBeInTheDocument()
    const row = screen.getByRole('button', { name: '原会话标题' })
    fireEvent.mouseEnter(row)
    expect(row.title).toContain('Kivio Mobile')
    expect(screen.queryByText('Kivio Mobile')).not.toBeInTheDocument()
  })

  it('shows the external CLI icon in the trailing slot and hides it for Kivio built-in runtimes', () => {
    const { container } = render(
      <ConversationList
        {...listProps}
        conversations={[
          { ...conversation, id: 'ext', title: '外部对话', agent_runtime: { kind: 'external', externalAgentId: 'claude' } },
          { ...conversation, id: 'builtin', title: '内置对话', agent_runtime: { kind: 'builtin' } },
        ]}
      />,
    )
    expect(screen.getByLabelText('Claude Code')).toBeInTheDocument()
    expect(container.querySelectorAll('.kv-conv-cli-icon')).toHaveLength(1)
  })

  it('places scheduled clock in left slot, prioritizes PR in left slot and spills clock to right, and fuses running/waiting states', () => {
    writeCache(cacheKey('/repo', 'open'), {
      status: 'ready',
      hint: '',
      viewer: 'alice',
      repository: 'org/repo',
      repositoryUrl: 'https://github.com/org/repo',
      defaultBranch: 'main',
      currentBranch: 'main',
      current: null,
      totalCount: 1,
      items: [{
        number: 148,
        title: 'Tasks header polish',
        url: 'https://github.com/org/repo/pull/148',
        state: 'open',
        createdAt: '2026-11-30T00:00:00Z',
        updatedAt: '2026-11-30T00:00:00Z',
        additions: 10,
        deletions: 2,
        changedFiles: 1,
        headRef: 'feat/tasks-ui',
        baseRef: 'main',
        crossRepository: false,
        author: 'alice',
        authorAvatar: '',
        labels: [],
        comments: 0,
        checks: 'success',
        reviewDecision: '',
        conflicting: false,
        reviewRequested: false,
      }],
      endCursor: null,
      hasMore: false,
    })

    const { container } = render(
      <ConversationList
        {...listProps}
        projects={[{ id: 'p1', name: 'Kivio', root_path: '/repo', created_at: 1, updated_at: 1 }]}
        conversations={[
          {
            ...conversation,
            id: 'both-wait',
            title: 'PR 与定时共存且等待审批',
            project_id: 'p1',
            worktree: { path: '/repo-wt/tasks', branch: 'feat/tasks-ui' },
          },
          {
            ...conversation,
            id: 'sched-run',
            title: '仅定时且运行中',
          },
          {
            ...conversation,
            id: 'plain-wait',
            title: '普通对话等待回复',
          },
        ]}
        generatingConversationIds={new Set(['both-wait', 'sched-run', 'plain-wait'])}
        waitingConversations={new Map([
          ['both-wait', 'approval'],
          ['plain-wait', 'input'],
        ])}
        scheduledTaskNamesByConversation={new Map([
          ['both-wait', ['每日巡检']],
          ['sched-run', ['晨报']],
        ])}
      />,
    )

    const rows = container.querySelectorAll('.kv-conv-row')
    // Row 0: PR wins left slot with waiting ring (beats generating), scheduled clock spills to trailing, plus 待审批 pill & worktree branch glyph
    expect(rows[0].querySelector('.kv-lead-icon[data-waiting]')).toBeInTheDocument()
    expect(rows[0].querySelector('.kv-lead-wait-ring')).toBeInTheDocument()
    expect(rows[0].querySelector('.kv-conv-trailing')?.textContent).toContain('待审批')
    expect(rows[0].querySelector('.kv-conv-trailing [aria-label="定时任务：每日巡检"]')).toBeInTheDocument()
    expect(rows[0].querySelector('.kv-conv-trailing [aria-label="Worktree 分支：feat/tasks-ui"]')).toBeInTheDocument()

    // Row 1: Scheduled clock takes left slot with blue running orbit ring; no duplicate clock in trailing
    expect(rows[1].querySelector('.kv-lead-icon[data-running]')).toBeInTheDocument()
    expect(rows[1].querySelector('.kv-lead-orbit-ring')).toBeInTheDocument()
    expect(rows[1].querySelector('.kv-conv-trailing [aria-label="定时任务：晨报"]')).toBeNull()

    // Row 2: Plain conversation waiting shows amber wait mark (not running wave) + 待回复 pill
    expect(rows[2].querySelector('.kv-run-mark[data-waiting]')).toBeInTheDocument()
    expect(rows[2].querySelector('.kv-wait-mark')).toBeInTheDocument()
    expect(rows[2].querySelector('.kv-run-mark-ring')).toBeNull()
    expect(rows[2].querySelector('.kv-conv-trailing')?.textContent).toContain('待回复')
  })

  it('marks the selected row', () => {
    const { container } = render(<ConversationList {...listProps} currentConversationId="conversation-1" />)
    expect(container.querySelector('.kv-conv-row')).toHaveClass('is-active')
  })
})

describe('ConversationList trailing status', () => {
  it('shows a snoozed thread and its settled state when the snooze expires', () => {
    vi.useFakeTimers()
    try {
      const triage = { unread: false, settled: true, snoozed_until: Date.now() + 60_000 }
      render(<ConversationList {...listProps} conversations={[{ ...conversation, triage }]} />)
      expect(screen.getByLabelText(/稍后处理/)).toBeInTheDocument()
      act(() => vi.advanceTimersByTime(60_000))
      expect(screen.getByLabelText('已处理')).toBeInTheDocument()
      expect(screen.queryByLabelText(/稍后处理/)).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('shows no age in the row and puts the relative time into the row tooltip', () => {
    const nowSec = Math.floor(Date.now() / 1000)
    const { container } = render(
      <ConversationList
        {...listProps}
        conversations={[{ ...conversation, updated_at: nowSec - 2 * 3600 }]}
      />,
    )

    expect(container.querySelector('.kv-conv-trailing')).not.toHaveTextContent('2h')
    const row = screen.getByRole('button', { name: '原会话标题' })
    fireEvent.mouseEnter(row)
    expect(row).toHaveAttribute('title', '原会话标题\n2 小时前')
  })

  it('lists only the first line of a multi-line title and keeps the full title in the tooltip', () => {
    render(<ConversationList {...listProps} conversations={[{ ...conversation, title: '聊天渲染相关代码概览\n聊天消息的渲染流程' }]} />)
    const row = screen.getByRole('button', { name: '聊天渲染相关代码概览' })
    fireEvent.mouseEnter(row)
    expect(row.title.startsWith('聊天渲染相关代码概览\n聊天消息的渲染流程')).toBe(true)
  })

  it('groups pinned conversations under a header and separates the rest', () => {
    const { container } = render(
      <ConversationList
        {...listProps}
        groupPinned
        conversations={[
          { ...conversation, id: 'p', title: '置顶的', pinned: true },
          { ...conversation, id: 'n', title: '普通的' },
        ]}
      />,
    )

    expect(screen.getByText('置顶')).toBeInTheDocument()
    expect(screen.getAllByRole('separator')).toHaveLength(1)
    // 分组内不再逐行画钉子：行尾无状态
    expect(container.querySelector('.kv-conv-meta svg')).not.toBeInTheDocument()
  })

  it('shows neither header nor separator when nothing is pinned', () => {
    render(<ConversationList {...listProps} groupPinned />)
    expect(screen.queryByText('置顶')).not.toBeInTheDocument()
    expect(screen.queryByRole('separator')).not.toBeInTheDocument()
  })
})

describe('ConversationList title display', () => {
  it('shows the first-message fallback instead of 新对话', () => {
    render(
      <ConversationList
        {...listProps}
        conversations={[{
          ...conversation,
          title: '新对话',
          preview: '我这几天玩apex，总是突然掉帧',
        }]}
      />,
    )

    expect(screen.getByRole('button', { name: /我这几天玩apex，总是突然掉帧/ })).toBeInTheDocument()
    expect(screen.queryByText('新对话')).not.toBeInTheDocument()
  })

  it('shows untitled instead of 新对话 when there is no fallback', () => {
    render(
      <ConversationList
        {...listProps}
        conversations={[{
          ...conversation,
          title: '新对话',
          preview: '',
        }]}
      />,
    )

    expect(screen.getByRole('button', { name: '未命名对话' })).toBeInTheDocument()
    expect(screen.queryByText('新对话')).not.toBeInTheDocument()
  })

  it('hides 新对话 on a forked placeholder', () => {
    render(
      <ConversationList
        {...listProps}
        conversations={[{
          ...conversation,
          title: '新对话（分支）',
          preview: '吉林天气查询',
          forked_from: { conversation_id: 'conversation-0', title: '原会话' },
        }]}
      />,
    )

    expect(screen.getByRole('button', { name: /吉林天气查询/ })).toBeInTheDocument()
    expect(screen.queryByText('新对话')).not.toBeInTheDocument()
  })

  it('does not commit a no-op rename of a derived placeholder title', async () => {
    const user = userEvent.setup()
    const onRename = vi.fn()
    render(
      <ConversationList
        {...listProps}
        conversations={[{
          ...conversation,
          title: '新对话',
          preview: '我这几天玩apex，总是突然掉帧',
        }]}
        onRenameConversation={onRename}
      />,
    )

    await user.dblClick(screen.getByRole('button', { name: /我这几天玩apex，总是突然掉帧/ }))
    expect(screen.getByDisplayValue('我这几天玩apex，总是突然掉帧')).toBeInTheDocument()
    await user.keyboard('{Enter}')
    expect(onRename).not.toHaveBeenCalled()
  })
})
