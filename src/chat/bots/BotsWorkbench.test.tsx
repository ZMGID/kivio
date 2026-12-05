import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import { isBotKickoffMessage, type BotItem, type BotSummary } from '../../api/botContracts'
import { BotItemsPanel } from './BotItemsPanel'
import { BotSettingsPanel } from './BotSettingsPanel'
import { BotSoulMemoryPanel } from './BotSoulMemoryPanel'
import { NewBotModal } from './NewBotModal'
import { setBotsSnapshotLocal } from './botsStore'

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => false,
  api: {
    botsGetSnapshot: vi.fn(async () => ({ bots: [] })),
    botsListTemplates: vi.fn(async () => [
      {
        id: 'daily_chief',
        category: 'daily',
        name: '首席日常助理',
        line: '统筹日程、待办事项与信息跟进',
        purpose: '统筹日常优先事项，把零散事务收拢成清晰可交付的结论与行动项。',
        watches: '每日待办、跨天卡点',
        does: '拆解事项、跟进进度、输出简报',
        reports: '一页清晰结论卡',
        firstChat: '先问清日常工作节奏',
        mascot: 'sunbird',
        color: '#fde68a',
        examples: ['帮我梳理今天最重要的三件事'],
        skills: [
          { id: 'daily-briefing', name: 'daily-briefing', line: '结构化晨报与复盘' },
        ],
        schedules: [
          {
            id: 'morning_brief',
            name: '每日晨间梳理',
            whenLabel: '每天 09:00',
            whatLabel: '检查挂起事项并输出今日重点',
            schedule: { kind: 'daily', hour: 9, minute: 0 },
            prompt: '请梳理今日重点事项。',
          },
        ],
      },
    ]),
    botsCreate: vi.fn(),
    botsUpdate: vi.fn(),
    botsDelete: vi.fn(),
    botsReorder: vi.fn(),
    botsOpenHomeChat: vi.fn(),
    botsCreateTopicChat: vi.fn(),
    botsReadHomeDoc: vi.fn(),
    botsWriteHomeDoc: vi.fn(),
    botsListMemoryHistory: vi.fn(),
    botsUndoMemoryChange: vi.fn(),
    botsRunTidyUpNow: vi.fn(),
    botsListItems: vi.fn(),
    botsGetItemDetail: vi.fn(),
    botsSaveItem: vi.fn(),
    botsCommentItem: vi.fn(),
    botsAnswerNeedsYou: vi.fn(),
    botsMarkItemsSeen: vi.fn(),
    openLocalFile: vi.fn(async () => {}),
    onBotsChanged: vi.fn(async () => () => {}),
  },
}))

vi.mock('../../api/externalCliSettings', () => ({
  externalCliSettingsApi: {
    detectExternalAgents: vi.fn(async () => [
      { id: 'codex', name: 'Codex', available: true, disabled: false },
    ]),
  },
}))

const sampleBot: BotSummary = {
  id: 'bot_1',
  slug: 'chief',
  name: '小管家',
  avatar: { kind: 'mascot', id: 'sunbird' },
  color: '#fde68a',
  homeConversationId: 'conv_home_1',
  runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
  inheritGlobalL1: true,
  paused: false,
  firstRun: false,
  templateId: 'daily_chief',
  tidyUp: {
    enabled: true,
    every: 'night',
    consecutiveFailures: 0,
  },
  itemsStaleDays: 7,
  itemsSeenEventId: 0,
  connector: null,
  sortOrder: 0,
  createdAt: 1700000000,
  updatedAt: 1700000100,
  homePath: '/tmp/bots/chief',
  soulSummary: '统筹日常优先事项',
  needsYouCount: 1,
  workingCount: 0,
  waitingCount: 0,
  unseenItemActivity: false,
}

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = vi.fn(function (this: HTMLDialogElement) {
    this.setAttribute('open', '')
  })
  HTMLDialogElement.prototype.close = vi.fn(function (this: HTMLDialogElement) {
    this.removeAttribute('open')
  })
  setBotsSnapshotLocal({ bots: [sampleBot] })
  vi.clearAllMocks()
})

afterEach(() => {
  setBotsSnapshotLocal({ bots: [] })
})

describe('BotsWorkbench', () => {
  it('detects first-run kickoff system messages cleanly', () => {
    expect(isBotKickoffMessage('[Kivio Bot: first-run setup]\nBot 刚创建完成。')).toBe(true)
    expect(isBotKickoffMessage('普通用户消息')).toBe(false)
    expect(isBotKickoffMessage('')).toBe(false)
  })

  it('applies template in NewBotModal and submits botsCreate with skills & default-off schedules', async () => {
    vi.mocked(api.botsCreate).mockResolvedValueOnce({
      bot: sampleBot,
      homeConversation: {
        id: 'conv_home_1',
        title: '小管家',
        bot_id: 'bot_1',
        messages: [],
        created_at: 1700000000,
        updated_at: 1700000000,
        revision: 1,
      } as never,
    })

    const onCreated = vi.fn()
    render(<NewBotModal open lang="zh" onClose={vi.fn()} onCreated={onCreated} />)

    fireEvent.click(screen.getByRole('button', { name: /模板/ }))
    const tplButton = await screen.findByText('统筹日程、待办事项与信息跟进')
    fireEvent.click(tplButton)

    const useTplBtn = await screen.findByRole('button', { name: /使用此模板/ })
    fireEvent.click(useTplBtn)

    expect(screen.getByLabelText('Bot 名称')).toHaveValue('首席日常助理')
    expect(screen.getByText('daily-briefing')).toBeInTheDocument()
    expect(screen.getByText(/预置 1 项定时任务/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: /创建/ }))

    await waitFor(() => {
      expect(api.botsCreate).toHaveBeenCalledTimes(1)
    })
    expect(api.botsCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        name: '首席日常助理',
        templateId: 'daily_chief',
        selectedSkills: ['daily-briefing'],
        includeSchedules: true,
        inheritGlobalL1: true,
      }),
    )
    expect(onCreated).toHaveBeenCalledTimes(1)
  })

  it('renders Needs You decision card and submits idempotent answer to wake the Bot', async () => {
    const needsYouItem: BotItem = {
      uid: 'item_uid_1',
      number: 3,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '确认周报分发范围',
      description: '',
      doneMeans: '完成发送',
      status: 'needs_you',
      question: {
        comment: '周报草稿已就绪，请拍板发送范围：',
        asks: [
          {
            id: 'scope',
            question: '发送给哪些团队？',
            options: ['仅核心组', '全员同步'],
            recommended: '仅核心组',
          },
        ],
      },
      version: 2,
      lastEventId: 5,
      lastActivityAt: 1700000050,
      createdAt: 1700000000,
      updatedAt: 1700000050,
      links: [],
    }
    vi.mocked(api.botsListItems).mockResolvedValue([needsYouItem])
    vi.mocked(api.botsAnswerNeedsYou).mockResolvedValue({
      ...needsYouItem,
      status: 'working',
      question: null,
      version: 3,
    })

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)

    expect(await screen.findByText('确认周报分发范围')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /全员同步/ }))
    fireEvent.change(screen.getByPlaceholderText(/补充说明/), {
      target: { value: '附带本周数据简表' },
    })

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: /提交拍板并唤醒/ }))
    })

    expect(api.botsAnswerNeedsYou).toHaveBeenCalledWith(
      'bot_1',
      3,
      { scope: '全员同步' },
      '附带本周数据简表',
      expect.stringMatching(/^ny_item_uid_1_v2_/),
    )
  })

  it('saves SOUL.md with CAS signature and supports 1-click Undo in memory history', async () => {
    vi.mocked(api.botsReadHomeDoc).mockResolvedValue({
      content: '# 小管家\n\n负责统筹日常工作。\n',
      signature: 'sig_v1',
      lineCount: 3,
    })
    vi.mocked(api.botsWriteHomeDoc).mockResolvedValue({
      content: '# 小管家\n\n负责统筹日常工作与周报。\n',
      signature: 'sig_v2',
      lineCount: 3,
    })
    vi.mocked(api.botsListMemoryHistory).mockResolvedValue([
      {
        id: 'hist_1',
        botId: 'bot_1',
        actorKind: 'tidy_up',
        added: [{ line: '- 偏好亮色看板' }],
        removed: [{ line: '- 2026-01-01 临时待办' }],
        undoable: true,
        createdAt: 1700000200,
      },
    ])
    vi.mocked(api.botsUndoMemoryChange).mockResolvedValue({
      content: '- 偏好亮色看板\n- 2026-01-01 临时待办\n',
      signature: 'sig_mem_restored',
      lineCount: 2,
    })

    render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)

    const editor = await screen.findByDisplayValue(/负责统筹日常工作/)
    fireEvent.change(editor, {
      target: { value: '# 小管家\n\n负责统筹日常工作与周报。\n' },
    })
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: '保存' }))
    })

    expect(api.botsWriteHomeDoc).toHaveBeenCalledWith(
      'bot_1',
      'SOUL.md',
      '# 小管家\n\n负责统筹日常工作与周报。\n',
      'sig_v1',
    )

    fireEvent.click(screen.getByRole('button', { name: '变更历史' }))
    const undoBtn = await screen.findByRole('button', { name: /一键撤销/ })
    await act(async () => {
      fireEvent.click(undoBtn)
    })

    expect(api.botsUndoMemoryChange).toHaveBeenCalledWith('bot_1', 'hist_1')
  })

  it('keeps the name draft across snapshot refreshes and resets delete-home option when switching bots', async () => {
    const bot2: BotSummary = {
      ...sampleBot,
      id: 'bot_2',
      name: '小助手',
      homeConversationId: 'conv_home_2',
    }
    const { rerender } = render(<BotSettingsPanel botId="bot_1" active lang="zh" />)

    fireEvent.change(screen.getByPlaceholderText('Bot 名称'), {
      target: { value: '改了一半的名字' },
    })

    // 模拟 bots-changed 快照刷新：同一 Bot 的新对象不应重置名称草稿
    act(() => {
      setBotsSnapshotLocal({ bots: [{ ...sampleBot, name: '服务端新名字' }] })
    })
    expect(screen.getByPlaceholderText('Bot 名称')).toHaveValue('改了一半的名字')

    fireEvent.click(screen.getByRole('checkbox'))
    expect(screen.getByRole('checkbox')).toBeChecked()

    act(() => {
      setBotsSnapshotLocal({ bots: [{ ...sampleBot, name: '服务端新名字' }, bot2] })
    })
    rerender(<BotSettingsPanel botId="bot_2" active lang="zh" />)

    await waitFor(() => {
      expect(screen.getByPlaceholderText('Bot 名称')).toHaveValue('小助手')
    })
    expect(screen.getByRole('checkbox')).not.toBeChecked()
  })

  it('renders schedule links as a non-clickable chip and ignores stale item lists after switching bots', async () => {
    const itemA: BotItem = {
      uid: 'item_uid_a',
      number: 7,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: 'A 事项',
      description: '',
      doneMeans: '',
      status: 'planned',
      question: null,
      version: 1,
      lastEventId: 1,
      lastActivityAt: 1700000050,
      createdAt: 1700000000,
      updatedAt: 1700000050,
      links: [],
    }
    const itemB: BotItem = {
      ...itemA,
      uid: 'item_uid_b',
      ownerBotId: 'bot_2',
      conversationId: 'conv_home_2',
      title: 'B 事项',
      links: [{ kind: 'schedule', ref: 'task_1', label: '每日 09:00 晨报', addedEventId: 2 }],
    }
    const bot2: BotSummary = {
      ...sampleBot,
      id: 'bot_2',
      name: '小助手',
      homeConversationId: 'conv_home_2',
    }

    let resolveBot1: (items: BotItem[]) => void = () => {}
    const pendingBot1 = new Promise<BotItem[]>((resolve) => {
      resolveBot1 = resolve
    })
    vi.mocked(api.botsListItems).mockImplementation((id: string) =>
      id === 'bot_1' ? pendingBot1 : Promise.resolve([itemB]),
    )
    vi.mocked(api.botsGetItemDetail).mockResolvedValue({ item: itemB, events: [] })

    const { rerender } = render(<BotItemsPanel botId="bot_1" active lang="zh" />)
    act(() => {
      setBotsSnapshotLocal({ bots: [sampleBot, bot2] })
    })
    rerender(<BotItemsPanel botId="bot_2" active lang="zh" />)

    expect(await screen.findByText('B 事项')).toBeInTheDocument()
    fireEvent.click(screen.getByText('B 事项'))

    expect(await screen.findByText('每日 09:00 晨报')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /每日 09:00 晨报/ })).toBeNull()

    // 旧 Bot 的响应晚到，也不能覆盖当前 Bot 的列表
    await act(async () => {
      resolveBot1([itemA])
    })
    expect(screen.queryByText('A 事项')).toBeNull()
  })
})
