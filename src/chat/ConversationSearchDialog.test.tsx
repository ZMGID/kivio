import { cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { BotSummary } from '../api/botContracts'
import { chatApi } from './api'
import { ConversationSearchDialog } from './ConversationSearchDialog'
import type { ChatProject, ChatSet, ConversationListItem, ConversationSearchHit } from './types'

const projectKivio: ChatProject = {
  id: 'proj_kivio',
  name: 'Kivio',
  root_path: '/Users/zmair/Kivio',
  color: '#2563eb',
  created_at: 1_700_000_000,
  updated_at: 1_700_000_000,
}

const writingSet: ChatSet = {
  id: 'set_writing',
  name: '写作',
  system_prompt: '',
  color: '#059669',
  created_at: 1_700_000_000,
  updated_at: 1_700_000_000,
}

const helperBot: BotSummary = {
  id: 'bot_ops',
  slug: 'ops-bot',
  name: '值班小助手',
  avatar: { kind: 'emoji', emoji: '🤖' },
  color: '#2563eb',
  homeConversationId: 'conv_bot_home',
  runtime: {
    followDefault: true,
    agentRuntime: { kind: 'builtin' },
  },
  inheritGlobalL1: true,
  paused: false,
  firstRun: false,
  tidyUp: { enabled: false, every: 'night', consecutiveFailures: 0 },
  itemsStaleDays: 7,
  itemsSeenEventId: 0,
  sortOrder: 0,
  createdAt: 1_700_000_000_000,
  updatedAt: 1_700_000_500_000,
  homePath: '/tmp/bots/ops-bot',
  soulSummary: '负责日常巡检与告警跟进',
  needsYouCount: 2,
  workingCount: 0,
  waitingCount: 0,
  unseenItemActivity: false,
}

function makeConversation(overrides: Partial<ConversationListItem> & { id: string; title: string }): ConversationListItem {
  const nowSec = Math.floor(Date.now() / 1000)
  return {
    provider_id: 'openai',
    model: 'gpt-5',
    preview: '',
    message_count: 4,
    created_at: nowSec - 120,
    updated_at: nowSec - 60,
    ...overrides,
  }
}

describe('ConversationSearchDialog', () => {
  beforeEach(() => {
    HTMLDialogElement.prototype.showModal ??= function () { this.open = true }
    HTMLDialogElement.prototype.close ??= function () { this.open = false }
    vi.restoreAllMocks()
    vi.spyOn(chatApi, 'searchConversations').mockResolvedValue([])
  })

  afterEach(() => {
    cleanup()
  })

  it('groups active, pinned, and recent chats and navigates with ArrowDown/Enter and Set scope preservation', async () => {
    const user = userEvent.setup()
    const nowSec = Math.floor(Date.now() / 1000)
    const activeConv = makeConversation({
      id: 'conv_active',
      title: '构建流水线排查',
      project_id: projectKivio.id,
      updated_at: nowSec - 3600,
      worktree: { path: '/Users/zmair/Kivio-wt', branch: 'fix/search' },
    })
    const pinnedSetConv = makeConversation({
      id: 'conv_set',
      title: '周报润色模板',
      set_id: writingSet.id,
      pinned: true,
      updated_at: nowSec - 7200,
      preview: '请帮我按本周交付整理周报',
    })
    const recentConversations = Array.from({ length: 24 }, (_, index) => makeConversation({
      id: `conv_recent_${index}`,
      title: `搜索页面视觉重构 ${index + 1}`,
      project_id: projectKivio.id,
      updated_at: nowSec - index,
      agent_runtime: { kind: 'external', externalAgentId: 'codex' },
    }))

    const onSelectConversation = vi.fn()
    const onOpenInPopout = vi.fn()
    const onClose = vi.fn()

    render(
      <ConversationSearchDialog
        conversations={[...recentConversations, activeConv, pinnedSetConv]}
        currentConversationId="conv_recent_0"
        generatingConversationIds={new Set(['conv_active'])}
        projects={[projectKivio]}
        sets={[writingSet]}
        bots={[helperBot]}
        onSelectConversation={onSelectConversation}
        onOpenInPopout={onOpenInPopout}
        onClose={onClose}
      />,
    )

    expect(screen.getByText('正在运行 / 待处理')).toBeInTheDocument()
    expect(screen.getByText('今天')).toBeInTheDocument()
    expect(screen.getByText('fix/search')).toBeInTheDocument()
    expect(screen.getByText('当前')).toBeInTheDocument()

    const options = screen.getAllByRole('option')
    expect(options).toHaveLength(24)
    expect(options[0]).toHaveAttribute('aria-selected', 'true')
    expect(options[0]).toHaveAccessibleName(/构建流水线排查/)
    expect(options[1]).toHaveAccessibleName(/周报润色模板/)

    // Move selection down to the pinned Set conversation and press Enter.
    await user.keyboard('{ArrowDown}{Enter}')
    expect(onSelectConversation).toHaveBeenCalledWith(
      'conv_set',
      expect.objectContaining({ id: 'conv_set' }),
      { project: null, set: writingSet },
    )
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  it('cycles scopes with Alt arrows and supports @ and Backspace for the Bots scope', async () => {
    const user = userEvent.setup()
    const botHomeConv = makeConversation({
      id: 'conv_bot_home',
      title: '值班小助手',
      bot_id: helperBot.id,
    })
    const projectConv = makeConversation({
      id: 'conv_proj',
      title: '接口契约检查',
      project_id: projectKivio.id,
    })
    const onSelectConversation = vi.fn()
    const onClose = vi.fn()

    render(
      <ConversationSearchDialog
        conversations={[projectConv, botHomeConv]}
        selectedProject={projectKivio}
        projects={[projectKivio]}
        sets={[]}
        bots={[helperBot]}
        onSelectConversation={onSelectConversation}
        onClose={onClose}
      />,
    )

    // Typing @ in an empty input enters Bots scope directly.
    const input = screen.getByRole('combobox', { name: '搜索对话' })
    await user.type(input, '@')
    expect(screen.getByRole('button', { name: /数字员工/ })).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByText('负责日常巡检与告警跟进')).toBeInTheDocument()
    expect(screen.getByText('2 项待确认')).toBeInTheDocument()

    // Backspace on empty query exits Bots scope back to All.
    await user.keyboard('{Backspace}')
    expect(screen.getByRole('button', { name: '全部' })).toHaveAttribute('aria-pressed', 'true')

    await user.keyboard('{Alt>}{ArrowDown}{/Alt}')
    expect(screen.getByRole('button', { name: 'Kivio' })).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByText('接口契约检查')).toBeInTheDocument()
    await user.keyboard('{Alt>}{ArrowUp}{/Alt}')
    expect(screen.getByRole('button', { name: '全部' })).toHaveAttribute('aria-pressed', 'true')
  })

  it('merges backend full-text hits with match role badges and jumps to Session Library', async () => {
    const user = userEvent.setup()
    const localProjectConv = makeConversation({
      id: 'conv_local_proj',
      title: '前端状态同步',
      project_id: projectKivio.id,
    })
    const backendHit: ConversationSearchHit = {
      ...makeConversation({
        id: 'conv_archived_hit',
        title: '历史性能优化',
        updated_at: Math.floor(Date.now() / 1000) - 5,
      }),
      match_field: 'reasoning',
      match_role: 'assistant',
      match_message_id: 'msg_42',
      match_snippet: '…定位到 Kivio 侧栏全量重绘瓶颈…',
    }
    const olderProjectHit = {
      ...backendHit,
      id: 'conv_older_project',
      title: '旧项目对话',
      project_id: projectKivio.id,
    }
    vi.mocked(chatApi.searchConversations).mockImplementation(async (_query, _limit, scope) =>
      scope?.kind === 'projects' ? [olderProjectHit] : [backendHit],
    )

    const onSelectConversation = vi.fn()
    const onOpenSessionLibrary = vi.fn()

    render(
      <ConversationSearchDialog
        conversations={[localProjectConv]}
        projects={[projectKivio]}
        sets={[]}
        bots={[]}
        onSelectConversation={onSelectConversation}
        onOpenSessionLibrary={onOpenSessionLibrary}
        onClose={vi.fn()}
      />,
    )

    const input = screen.getByRole('combobox', { name: '搜索对话' })
    await user.type(input, 'Kivio')

    await waitFor(() => {
      expect(screen.getByText('历史性能优化')).toBeInTheDocument()
    })
    // Both backend full-text hit AND local project-name match stay visible together!
    expect(screen.getByText('前端状态同步')).toBeInTheDocument()

    const hitRow = screen.getByText('历史性能优化').closest('[role="option"]') as HTMLElement
    expect(within(hitRow).getByText('思考')).toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: '项目' }))
    expect(await screen.findByText('旧项目对话')).toBeInTheDocument()
    expect(screen.queryByText('历史性能优化')).not.toBeInTheDocument()

    await user.tab({ shift: true })
    expect(screen.getByRole('button', { name: '打开对话库' })).toHaveFocus()
    await user.keyboard('{Enter}')
    expect(onOpenSessionLibrary).toHaveBeenCalledTimes(1)
    expect(onSelectConversation).not.toHaveBeenCalled()
  })

  it('keeps local matches on full-text failure and retries the current scope', async () => {
    const local = makeConversation({ id: 'conv_local', title: '本地报告', preview: '编译记录' })
    const hit: ConversationSearchHit = {
      ...makeConversation({ id: 'conv_hit', title: '项目记录', project_id: projectKivio.id }),
      match_field: 'content',
      match_message_id: 'message_hit',
      match_snippet: '这里记录了编译结果',
    }
    const search = vi.mocked(chatApi.searchConversations)
      .mockRejectedValueOnce(new Error('index unavailable'))
      .mockRejectedValueOnce(new Error('index still unavailable'))
      .mockResolvedValueOnce([hit])
    const user = userEvent.setup()

    render(
      <ConversationSearchDialog
        conversations={[local]}
        projects={[projectKivio]}
        sets={[]}
        bots={[]}
        onSelectConversation={vi.fn()}
        onClose={vi.fn()}
      />,
    )

    await user.type(screen.getByRole('combobox'), '编译')
    expect(await screen.findByRole('alert')).toHaveTextContent('全文检索失败')
    expect(screen.getByRole('option', { name: /本地报告/ })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '项目' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('全文检索失败')
    expect(screen.queryByText('当前筛选范围内没有匹配项')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '重试' }))
    expect(await screen.findByRole('option', { name: /项目记录/ })).toBeInTheDocument()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    expect(search).toHaveBeenLastCalledWith('编译', 30, { kind: 'projects', project_ids: [projectKivio.id] })
  })
})
