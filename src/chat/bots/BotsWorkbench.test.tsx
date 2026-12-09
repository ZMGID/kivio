import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import {
  isBotKickoffMessage,
  isBotSyntheticUserMessage,
  parseBotDirectPromptHeader,
  parseBotDirectPromptMessageId,
  parseBotSystemTurnMessage,
  summarizeBotSystemTurnPreview,
  type BotItem,
  type BotSummary,
} from '../../api/botContracts'
import { mcpActionReceipt } from '../mcpActionReceipts'
import { McpActionReceipt } from '../McpActionReceipt'
import { BotSystemTurnCard } from '../MessageBubble'
import { hasEstablishedRuntime, isPlainBlankConversation } from '../conversationFields'
import type { Conversation } from '../types'
import { BotChatsPanel } from './BotChatsPanel'
import { BotItemsPanel } from './BotItemsPanel'
import { BotSettingsPanel } from './BotSettingsPanel'
import { BotSoulMemoryPanel } from './BotSoulMemoryPanel'
import { NewBotModal } from './NewBotModal'
import { SidebarBotsSection } from './SidebarBotsSection'
import { setBotsSnapshotLocal } from './botsStore'
import { kbListLibraries } from '../knowledgeBase'

vi.mock('../knowledgeBase', () => ({
  kbListLibraries: vi.fn(async () => []),
  onKbIndex: vi.fn(async () => () => {}),
}))

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => false,
  api: {
    botsGetSnapshot: vi.fn(async () => ({ bots: [] })),
    botsGetPeerRequest: vi.fn(),
    onBotPeerChanged: vi.fn(),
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
    scheduledTasksSnapshot: vi.fn(async () => ({ tasks: [], liveRuns: [] })),
    onScheduledTasksChanged: vi.fn(async () => () => {}),
    automationList: vi.fn(async () => []),
    onAutomationChanged: vi.fn(async () => () => {}),
    onAutomationRun: vi.fn(async () => () => {}),
    onChatConversationsChanged: vi.fn(async () => () => {}),
  },
}))

vi.mock('../../api/externalCliSettings', () => ({
  externalCliSettingsApi: {
    detectExternalAgents: vi.fn(async () => [
      {
        id: 'codex',
        name: 'Codex',
        available: true,
        disabled: false,
        models: [],
        sandboxOptions: [
          { id: 'plan', label: '计划 (只读)' },
          { id: 'danger-full-access', label: '完全 (默认)' },
        ],
      },
    ]),
    detectExternalAgentModels: vi.fn(async () => ({
      source: 'probed' as const,
      models: [
        { id: 'gpt-5.4', label: 'GPT-5.4' },
        { id: 'gpt-5.4-mini', label: 'GPT-5.4 Mini' },
      ],
      reasoningOptions: [
        { id: 'low', label: 'low' },
        { id: 'high', label: 'high' },
      ],
      currentModel: 'gpt-5.4',
      currentReasoning: 'high',
    })),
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
  window.localStorage.removeItem('kivio-chat-dev-conversations')
  setBotsSnapshotLocal({ bots: [] })
})

describe('BotsWorkbench', () => {
  it('detects first-run kickoff and structured Bot wakeup/peer messages cleanly', () => {
    expect(isBotKickoffMessage('[Kivio Bot: first-run setup]\nBot 刚创建完成。')).toBe(true)
    expect(summarizeBotSystemTurnPreview('[Kivio Bot: first-run setup]\nBot 刚创建完成。')).toBe('初始建档引导')
    expect(isBotKickoffMessage('普通用户消息')).toBe(false)
    expect(isBotKickoffMessage('')).toBe(false)

    const wakeupRaw =
      '[事项看板唤醒 · 事项 #1「确认周五周报接收范围」]\n主人已完成拍板选择：\n- 发给谁？ -> 仅核心组\n\n请根据上述最新进展继续推进事项 #1，完成后记得用 `bot_items` 更新状态。'
    expect(isBotSyntheticUserMessage(wakeupRaw)).toBe(true)
    expect(parseBotSystemTurnMessage(wakeupRaw)).toEqual({
      kind: 'item_wakeup',
      header: '事项看板唤醒 · 事项 #1「确认周五周报接收范围」',
      lines: ['主人已完成拍板选择：', '- 发给谁？ -> 仅核心组'],
    })

    const workConvHandoffRaw =
      '[工作会话协同请求 · 来自对话「登录模块联调」(conv: `conv_work_9`) · 类型：handoff · 主题：整理接口文档与回归验收]\n这是一项正式移交…\n\n<peer_bot_message from="登录模块联调">\n登录接口已通过自测，请接手整理文档并盯测试验收。\n</peer_bot_message>'
    expect(summarizeBotSystemTurnPreview(workConvHandoffRaw)).toBe(
      '来自对话「登录模块联调」的任务移交：整理接口文档与回归验收',
    )
    expect(parseBotSystemTurnMessage(workConvHandoffRaw)).toEqual({
      kind: 'work_request',
      senderName: '登录模块联调',
      sourceConversationId: 'conv_work_9',
      purpose: 'handoff',
      subject: '整理接口文档与回归验收',
      body: '登录接口已通过自测，请接手整理文档并盯测试验收。',
    })

    const directPromptRaw =
      '[Bot 私聊]\n> 来自「邮件管家」 · 确认注册邮件\n> 工作邮箱十点收到确认信。\n\n本条消息 ID：msg_dm_1。请用 bot_send(action=reply) 显式发信。'
    expect(parseBotDirectPromptHeader(directPromptRaw)).toEqual({
      senderName: '邮件管家',
      subject: '确认注册邮件',
    })
    expect(isBotSyntheticUserMessage(directPromptRaw)).toBe(true)
    expect(parseBotDirectPromptMessageId(directPromptRaw.replace('> 工作邮箱', '> 本条消息 ID：msg_dm_quoted。\n> 工作邮箱'))).toBe('msg_dm_1')
    expect(summarizeBotSystemTurnPreview(directPromptRaw)).toBe('来自「邮件管家」的私聊：确认注册邮件')
  })

  it('produces bot-send action receipts for both native on-demand and Kivio-server MCP calls', () => {
    const nativeOnDemandHandoff = mcpActionReceipt({
      id: 'tc_1',
      name: 'write',
      source: 'native',
      status: 'completed',
      arguments: JSON.stringify({
        path: 'tool://bot_send',
        content: JSON.stringify({
          action: 'send',
          to: '日常全能助理',
          purpose: 'handoff',
          subject: '跟进发布验收',
          body: '请验收预发环境',
        }),
      }),
      structuredContent: {
        receiptKind: 'work_request',
        status: 'queued',
        toBotId: 'bot_1',
        toBotName: '日常全能助理',
        purpose: 'handoff',
        targetConversationId: 'conv_bot_home_1',
      },
    } as never)
    expect(nativeOnDemandHandoff).toEqual({
      resource: 'bot-send',
      delivery: 'queued',
      toBotId: 'bot_1',
      toBotName: '日常全能助理',
      purpose: 'handoff',
      subject: '跟进发布验收',
      targetConversationId: 'conv_bot_home_1',
    })

    const mcpToolCallQuestion = mcpActionReceipt({
      id: 'tc_2',
      name: 'mcp__Kivio-server__tool_call',
      serverName: 'Kivio-server',
      source: 'external_cli',
      status: 'completed',
      arguments: JSON.stringify({
        name: 'bot_send',
        arguments: {
          action: 'send',
          to: '@daily-assistant',
          purpose: 'question',
          subject: '核对客户名单路径',
          body: '上次整理的名单在哪个文件？',
        },
      }),
      result: JSON.stringify({
        content: [
          {
            type: 'text',
            text: JSON.stringify({
              receiptKind: 'work_request',
              status: 'deduplicated',
              messageId: 'msg_peer_existing',
              toBotId: 'bot_1',
              toBotName: '日常全能助理',
              purpose: 'question',
              targetConversationId: 'conv_bot_home_1',
            }),
          },
        ],
      }),
    } as never)
    expect(mcpToolCallQuestion).toEqual({
      resource: 'bot-send',
      delivery: 'deduplicated',
      requestId: 'msg_peer_existing',
      toBotId: 'bot_1',
      toBotName: '日常全能助理',
      purpose: 'question',
      subject: '核对客户名单路径',
      targetConversationId: 'conv_bot_home_1',
    })

    const mcpCreateAndDispatch = mcpActionReceipt({
      id: 'tc_3',
      name: 'mcp__Kivio-server__tool_call',
      serverName: 'Kivio-server',
      source: 'external_cli',
      status: 'completed',
      arguments: JSON.stringify({
        name: 'bot_send',
        arguments: {
          action: 'create',
          name: '架构审查员',
          task: '检查模块边界与测试覆盖',
        },
      }),
      result: JSON.stringify({
        content: [
          {
            type: 'text',
            text: JSON.stringify({
              receiptKind: 'bot_created',
              status: 'created_and_dispatched',
              bot: {
                id: 'bot_rev_1',
                slug: 'pr-reviewer',
                name: '架构审查员',
                avatar: { kind: 'mascot', id: 'owl' },
                color: '#6d48e5',
                homeConversationId: 'conv_bot_rev_home',
              },
              delivery: {
                receiptKind: 'work_request',
                status: 'queued',
                messageId: 'msg_peer_create_1',
                purpose: 'handoff',
                targetConversationId: 'conv_bot_rev_home',
              },
            }),
          },
        ],
      }),
    } as never)
    expect(mcpCreateAndDispatch).toEqual({
      resource: 'bot-send',
      delivery: 'created_and_dispatched',
      requestId: 'msg_peer_create_1',
      toBotId: 'bot_rev_1',
      toBotName: '架构审查员',
      purpose: 'handoff',
      targetConversationId: 'conv_bot_rev_home',
      embeddedAvatar: { kind: 'mascot', id: 'owl' },
      embeddedColor: '#6d48e5',
    })
  })

  it('updates the original handoff card when its reply status changes', async () => {
    let changed: ((id: string) => void) | undefined
    const stopListening = vi.fn()
    vi.mocked(api.onBotPeerChanged).mockImplementationOnce(async listener => {
      changed = listener
      return stopListening
    })
    vi.mocked(api.botsGetPeerRequest)
      .mockResolvedValueOnce({ phase: 'working', detail: 'Review started' })
      .mockResolvedValueOnce({ phase: 'reply_failed', detail: 'Source conversation is read-only' })
    const { unmount } = render(<McpActionReceipt receipt={{
      resource: 'bot-send', toBotName: 'Reviewer', purpose: 'handoff',
      delivery: 'queued', requestId: 'msg_peer_review', subject: 'Review the draft',
    }} />)
    expect(await screen.findByText('Review started')).toBeVisible()
    act(() => changed?.('msg_peer_review'))
    expect(await screen.findByText('Source conversation is read-only')).toBeVisible()
    unmount()
    expect(stopListening).toHaveBeenCalledOnce()
  })

  it('renders Bot avatar when sender Bot exists, falls back to icon for ordinary chats, and collapses long bodies', () => {
    setBotsSnapshotLocal({
      bots: [
        {
          ...sampleBot,
          id: 'bot_xiaod',
          slug: 'd',
          name: '小D',
          avatar: { kind: 'mascot', id: 'otter' },
          color: '#1d8f65',
        },
      ],
    })

    const shortReply = parseBotSystemTurnMessage(
      '[工作会话咨询回执 · 来自「小D」 (conv: `conv_xiaod`) (message: `msg_peer_question`)]\n对方已答复：\n<peer_bot_reply from="小D">\nonboarding-template.csv 精确字节数为 25 字节。\n</peer_bot_reply>',
    )!
    expect(shortReply.kind).toBe('work_reply')
    const openSource = vi.fn()
    const { container, rerender } = render(
      <BotSystemTurnCard turn={shortReply as Exclude<typeof shortReply, { kind: 'kickoff' }>} zh onOpenSourceConversation={openSource} />,
    )
    expect(screen.getByText('onboarding-template.csv 精确字节数为 25 字节。')).not.toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: /消息来自.*小D/ }))
    expect(screen.getByText('onboarding-template.csv 精确字节数为 25 字节。')).toBeVisible()
    fireEvent.click(screen.getByRole('button', { name: '查看来源对话' }))
    expect(openSource).toHaveBeenCalledWith('conv_xiaod', 'msg_peer_question')
    expect(container.querySelector('.kv-bot-avatar-momo')).not.toBeNull()
    expect(screen.queryByTestId('bot-system-fallback-icon')).toBeNull()
    expect(screen.queryByRole('button', { name: '展开全文' })).toBeNull()

    const longBody = Array.from(
      { length: 10 },
      (_, idx) => `${idx + 1}. 保持一页，保留照片与现有视觉风格基调；不新造经历、公司、数字，原文没有的量化指标一律不加。`,
    ).join('\n')
    const convHandoff = parseBotSystemTurnMessage(
      `[工作会话协同请求 · 来自对话「当前可用bot有哪些」(conv: \`conv_work_1\`) · 类型：handoff · 主题：优化简历]\n正式移交：\n\n<peer_bot_message from="当前可用bot有哪些">\n${longBody}\n</peer_bot_message>`,
    )!
    rerender(
      <BotSystemTurnCard key="handoff" turn={convHandoff as Exclude<typeof convHandoff, { kind: 'kickoff' }>} zh />,
    )
    expect(container.querySelector('.kv-bot-avatar-momo')).toBeNull()
    expect(screen.getByTestId('bot-system-fallback-icon')).toBeVisible()
    const notice = screen.getByRole('button', { name: /消息来自对话.*任务移交/ })
    expect(notice).toHaveAttribute('aria-expanded', 'false')
    fireEvent.click(notice)
    expect(notice).toHaveAttribute('aria-expanded', 'true')
    expect(screen.getByText('优化简历')).toBeVisible()
    expect(screen.getByText(/10\. 保持一页/)).toBeVisible()

  })

  it('treats blank Bot Topic Chats as established runtime conversations so bot_id is never stripped on first send', () => {
    const blankBotTopic = {
      id: 'conv_topic_1',
      title: '新对话',
      bot_id: 'bot_1',
      messages: [],
      created_at: 1700000000,
      updated_at: 1700000000,
    } as unknown as Conversation
    expect(hasEstablishedRuntime(blankBotTopic)).toBe(true)
    expect(isPlainBlankConversation(blankBotTopic)).toBe(false)
  })

  it('confirms permanent removal of the Bot home and only deletes after acceptance', async () => {
    const confirm = vi.spyOn(window, 'confirm').mockReturnValueOnce(false).mockReturnValueOnce(true)
    try {
      render(<BotSettingsPanel botId={sampleBot.id} lang="zh" active />)
      const remove = screen.getByRole('button', { name: '删除此 Bot' })
      await act(async () => fireEvent.click(remove))
      expect(confirm).toHaveBeenCalledWith(expect.stringContaining('家目录及其文件'))
      expect(confirm).toHaveBeenCalledWith(expect.stringContaining('已写入工作对话的消息会随聊天保留'))
      expect(api.botsDelete).not.toHaveBeenCalled()
      await act(async () => fireEvent.click(remove))
      expect(api.botsDelete).toHaveBeenCalledWith(sampleBot.id)
    } finally {
      confirm.mockRestore()
    }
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
    render(<NewBotModal open onClose={vi.fn()} onCreated={onCreated} />)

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

  it('picks external CLI agent, permission, model and resets to chat default via unified popover in NewBotModal', async () => {
    vi.mocked(api.botsCreate).mockResolvedValueOnce({
      bot: sampleBot,
      homeConversation: {
        id: 'conv_home_1',
        title: '代码审查员',
        bot_id: 'bot_1',
        messages: [],
        created_at: 1700000000,
        updated_at: 1700000000,
        revision: 1,
      } as never,
    })

    render(<NewBotModal open onClose={vi.fn()} onCreated={vi.fn()} />)

    fireEvent.change(screen.getByLabelText('Bot 名称'), { target: { value: '代码审查员' } })

    const trigger = screen.getByRole('button', { name: '智能体' })
    expect(trigger).toHaveTextContent('聊天默认')

    // Open unified picker popover
    fireEvent.click(trigger)
    const chatDefaultItem = screen.getByRole('menuitemradio', { name: /聊天默认/ })
    expect(chatDefaultItem).toHaveAttribute('aria-checked', 'true')

    // Switch to Codex in the left agent rail (popover stays open)
    const codexTab = await screen.findByRole('radio', { name: 'Codex' })
    fireEvent.click(codexTab)
    expect(screen.getByRole('menuitemradio', { name: /聊天默认/ })).toHaveAttribute('aria-checked', 'false')

    // Choose a permission mode in the footer row
    const permBtn = screen.getByRole('button', { name: '权限' })
    fireEvent.click(permBtn)
    fireEvent.click(screen.getByRole('menuitemradio', { name: /计划 \(只读\)/ }))

    // Pick a probed model (closes popover)
    const miniBtn = await screen.findByRole('button', { name: 'GPT-5.4 Mini' })
    fireEvent.click(miniBtn)

    await waitFor(() => {
      expect(screen.queryByRole('menuitemradio', { name: /聊天默认/ })).not.toBeInTheDocument()
    })
    expect(trigger).toHaveTextContent('Codex')
    expect(trigger).toHaveTextContent('GPT-5.4 Mini')
    expect(trigger).toHaveTextContent('计划 (只读)')

    // Submit and verify runtime payload
    fireEvent.click(screen.getByRole('button', { name: /创建/ }))
    await waitFor(() => {
      expect(api.botsCreate).toHaveBeenCalledTimes(1)
    })
    expect(api.botsCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        name: '代码审查员',
        runtime: expect.objectContaining({
          followDefault: false,
          agentRuntime: expect.objectContaining({
            kind: 'external',
            externalAgentId: 'codex',
            externalModel: 'gpt-5.4-mini',
            externalSandbox: 'plan',
          }),
        }),
      }),
    )
  })

  it('refreshes a stale decision card and submits the answer to the current question', async () => {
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
    const currentQuestion = {
      ...needsYouItem,
      version: 3,
      question: { asks: [{ id: 'when', question: '哪天发送？', options: ['周五'] }] },
    }
    const answered = {
      ...needsYouItem,
      status: 'working' as const,
      question: null,
      version: 4,
    }
    vi.mocked(api.botsAnswerNeedsYou).mockImplementationOnce(async () => {
      vi.mocked(api.botsListItems).mockResolvedValue([currentQuestion])
      throw new Error('conflict: 事项已更新')
    }).mockImplementationOnce(async () => {
      vi.mocked(api.botsListItems).mockResolvedValue([answered])
      return answered
    })

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)

    expect(await screen.findByText('确认周报分发范围')).toBeInTheDocument()
    // 点击推荐项必须选中该项（不会因默认预选而被反选成空对象）
    fireEvent.click(screen.getByRole('button', { name: /仅核心组/ }))
    fireEvent.change(screen.getByPlaceholderText(/补充说明/), {
      target: { value: '附带本周数据简表' },
    })

    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: /提交拍板并唤醒/ }))
    })

    expect(api.botsAnswerNeedsYou).toHaveBeenCalledWith(
      'bot_1',
      3,
      2,
      { scope: '仅核心组' },
      '附带本周数据简表',
      expect.stringMatching(/^ny_item_uid_1_v2_/),
    )
    expect(await screen.findByText('哪天发送？')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /提交拍板并唤醒/ })).toBeDisabled()
    fireEvent.click(screen.getByRole('button', { name: '周五' }))
    fireEvent.click(screen.getByRole('button', { name: /提交拍板并唤醒/ }))
    await waitFor(() => expect(screen.queryByText('哪天发送？')).not.toBeInTheDocument())
    expect(api.botsAnswerNeedsYou).toHaveBeenLastCalledWith(
      'bot_1', 3, 3, { when: '周五' }, null, expect.stringMatching(/^ny_item_uid_1_v3_/),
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

    const ui = render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)

    const editor = await screen.findByDisplayValue(/负责统筹日常工作/)
    fireEvent.change(editor, {
      target: { value: '# 小管家\n\n负责统筹日常工作与周报。\n' },
    })
    ui.rerender(<BotSoulMemoryPanel botId="bot_1" active={false} lang="zh" />)
    await act(async () => ui.rerender(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />))
    expect(editor).toHaveValue('# 小管家\n\n负责统筹日常工作与周报。\n')
    fireEvent.click(screen.getByRole('button', { name: '记忆 MEMORY' }))
    await screen.findByDisplayValue(/负责统筹日常工作。/)
    fireEvent.click(screen.getByRole('button', { name: '灵魂 SOUL' }))
    expect(await screen.findByDisplayValue(/负责统筹日常工作与周报/)).toBeInTheDocument()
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

  it('keeps the name draft across snapshot refreshes and reloads it when switching bots', async () => {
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

    act(() => {
      setBotsSnapshotLocal({ bots: [{ ...sampleBot, name: '服务端新名字' }, bot2] })
    })
    rerender(<BotSettingsPanel botId="bot_2" active lang="zh" />)

    await waitFor(() => {
      expect(screen.getByPlaceholderText('Bot 名称')).toHaveValue('小助手')
    })
  })

  it('navigates schedule links and ignores stale item lists after switching bots', async () => {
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
    // 上游给定时任务关联补了跳转路由，因此这里是有目标可跳的按钮（不再是死按钮）。
    fireEvent.click(screen.getByRole('button', { name: /每日 09:00 晨报/ }))
    expect(window.location.hash).toBe('#chat/schedules/task_1')

    // 旧 Bot 的响应晚到，也不能覆盖当前 Bot 的列表
    await act(async () => {
      resolveBot1([itemA])
    })
    expect(screen.queryByText('A 事项')).toBeNull()
  })

  it('auto-reloads SOUL.md live when soulSignature advances and renders aligned item event kinds', async () => {
    vi.mocked(api.botsReadHomeDoc)
      .mockResolvedValueOnce({
        content: '# 小管家\n\n初始占位。\n',
        signature: 'sig_1',
        lineCount: 2,
      })
      .mockResolvedValueOnce({
        content: '# 小管家\n\n首轮建档自动更新后的正式职责。\n',
        signature: 'sig_2',
        lineCount: 2,
      })

    render(<BotSoulMemoryPanel botId="bot_1" active lang="zh" />)
    expect(await screen.findByDisplayValue(/初始占位/)).toBeInTheDocument()

    act(() => {
      setBotsSnapshotLocal({
        bots: [{ ...sampleBot, soulSignature: 'sig_2' }],
      })
    })
    expect(await screen.findByDisplayValue(/首轮建档自动更新后的正式职责/)).toBeInTheDocument()

    const workingItem: BotItem = {
      uid: 'item_uid_2',
      number: 7,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '生成月度汇总报表',
      description: '读取 CSV 并输出图表',
      doneMeans: '生成 reports/monthly.png',
      status: 'working',
      version: 2,
      lastEventId: 12,
      lastActivityAt: 1700000300,
      createdAt: 1700000100,
      updatedAt: 1700000300,
      links: [{ kind: 'file', ref: 'reports/monthly.png', label: '月度图表', addedEventId: 11 }],
    }
    vi.mocked(api.botsListItems).mockResolvedValue([workingItem])
    vi.mocked(api.botsGetItemDetail).mockResolvedValue({
      item: workingItem,
      events: [
        {
          id: 12,
          itemUid: 'item_uid_2',
          actionGroupId: 12,
          kind: 'commented',
          actor: { kind: 'owner' },
          data: { resolvedLines: ['- 图表主题 -> 亮色清爽卡片'] },
          createdAt: 1700000300,
        },
        {
          id: 10,
          itemUid: 'item_uid_2',
          actionGroupId: 10,
          kind: 'made',
          actor: { kind: 'bot', name: '小管家' },
          data: { status: 'working' },
          createdAt: 1700000100,
        },
      ],
    })

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)
    fireEvent.click(await screen.findByText('生成月度汇总报表'))
    expect(await screen.findByText(/你已完成拍板：- 图表主题 -> 亮色清爽卡片/)).toBeInTheDocument()
    expect(screen.getByText(/小管家创建事项（进行中）/)).toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: '月度图表' }))
    expect(api.openLocalFile).toHaveBeenCalledWith('/tmp/bots/chief/reports/monthly.png')
  })

  it('aggregates Topic Chat scheduled tasks, Bot automations, and automation item links in BotItemsPanel', async () => {
    const autoLinkedItem: BotItem = {
      uid: 'item_uid_auto',
      number: 9,
      ownerBotId: 'bot_1',
      conversationId: 'conv_home_1',
      title: '等待巡检工作流跑完',
      description: '等待画布工作流输出巡检结果',
      doneMeans: '确认巡检报告无异常',
      status: 'waiting',
      waitSummary: '等待自动化巡检',
      version: 1,
      lastEventId: 15,
      lastActivityAt: 1700000400,
      createdAt: 1700000400,
      updatedAt: 1700000400,
      links: [{ kind: 'automation', ref: 'auto_inspect_1', label: '巡检工作流', addedEventId: 15 }],
    }
    vi.mocked(api.botsListItems).mockResolvedValue([autoLinkedItem])
    vi.mocked(api.botsGetItemDetail).mockResolvedValue({ item: autoLinkedItem, events: [] })
    const oldTopic: Conversation = {
      id: 'conv_topic_99', bot_id: 'bot_1', title: '专项巡检子话题', revision: 1,
      provider_id: '', model: '', messages: [], created_at: 1, updated_at: 2,
    }
    window.localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([
      ...Array.from({ length: 81 }, (_, index) => ({
        ...oldTopic, id: 'other_' + index, bot_id: 'bot_other', updated_at: index + 3,
      })),
      oldTopic,
    ]))
    vi.mocked(api.scheduledTasksSnapshot).mockResolvedValue({
      tasks: [
        {
          id: 'sched_topic_1',
          conversationId: 'conv_topic_99',
          name: '子话题每日复盘',
          prompt: '复盘',
          schedule: { kind: 'daily', hour: 18, minute: 0 },
          enabled: true,
          status: 'active',
          nextRunAt: null,
          lastRunAt: null,
          lastRunStatus: null,
          lastError: null,
          runCount: 0,
          source: 'user',
          createdAt: 1,
          updatedAt: 1,
        },
      ],
      liveRuns: [],
    })
    vi.mocked(api.automationList).mockResolvedValue([
      {
        id: 'auto_bot_bound',
        name: '早间值班工作流',
        enabled: true,
        triggerType: 'trigger.schedule',
        botIds: ['bot_1'],
        updatedAt: '2026-12-05T00:00:00Z',
      },
    ])

    render(<BotItemsPanel botId="bot_1" active lang="zh" />)
    const sectionBtn = await screen.findByRole('button', { name: /定时与自动化/ })
    await waitFor(() => {
      expect(sectionBtn).toHaveTextContent('2')
    })
    fireEvent.click(sectionBtn)
    expect(await screen.findByText('子话题每日复盘')).toBeInTheDocument()
    expect(screen.getByText('早间值班工作流')).toBeInTheDocument()

    fireEvent.click(screen.getByText('等待巡检工作流跑完'))
    fireEvent.click(await screen.findByRole('button', { name: '巡检工作流' }))
    expect(window.location.hash).toBe('#chat/automations/auto_inspect_1')
    render(<BotChatsPanel botId="bot_1" active currentConversationId={null} lang="zh" />)
    expect(await screen.findByRole('button', { name: '专项巡检子话题' })).toBeInTheDocument()
    expect(screen.getByText('子话题 (1)')).toBeInTheDocument()
  })

  it('clears unseen blue dot permanently after clicking a Bot and keeps all trailing status slots aligned in .kv-bot-row-meta', async () => {
    const botSchedule: BotSummary = {
      ...sampleBot,
      id: 'bot_sched',
      slug: 'inspector',
      name: '模型库巡检',
      avatar: { kind: 'mascot', id: 'sunbird' },
      color: '#e07b18',
      homeConversationId: 'conv_sched_home',
      needsYouCount: 0,
      workingCount: 0,
      unseenItemActivity: false,
    }
    const botWorking: BotSummary = {
      ...sampleBot,
      id: 'bot_work',
      slug: 'daily',
      name: '日常全能助理',
      avatar: { kind: 'mascot', id: 'seahorse' },
      color: '#1d6bf0',
      homeConversationId: 'conv_work_home',
      needsYouCount: 0,
      workingCount: 3,
      unseenItemActivity: false,
    }
    const botUnread: BotSummary = {
      ...sampleBot,
      id: 'bot_xiaod',
      slug: 'xiaod',
      name: '小D',
      avatar: { kind: 'mascot', id: 'otter' },
      color: '#1d8f65',
      homeConversationId: 'conv_xiaod_home',
      needsYouCount: 0,
      workingCount: 0,
      itemsSeenEventId: 2,
      itemsLastEventId: 8,
      unseenItemActivity: true,
    }
    setBotsSnapshotLocal({ bots: [botSchedule, botWorking, botUnread] })

    const onSelectConversation = vi.fn()
    const scheduleNames = new Map<string, string[]>([['conv_sched_home', ['每日巡检']]])
    const conversationsList = [
      {
        id: 'conv_xiaod_home',
        bot_id: 'bot_xiaod',
        title: '小D',
        preview: '',
        provider_id: '',
        model: '',
        message_count: 2,
        created_at: 1,
        updated_at: 2,
      },
      {
        id: 'conv_xiaod_topic',
        bot_id: 'bot_xiaod',
        title: '子话题跟进',
        preview: '',
        provider_id: '',
        model: '',
        message_count: 2,
        created_at: 1,
        updated_at: 3,
      },
    ]

    const baseProps = {
      lang: 'zh' as const,
      conversations: conversationsList,
      conversationPins: {},
      onSaveConversationPins: vi.fn(),
      scheduledTaskNamesByConversation: scheduleNames,
      onSelectConversation,
      onRenameConversation: vi.fn(async () => {}),
      onRegenerateConversationTitle: vi.fn(async () => {}),
      onTogglePinConversation: vi.fn(async () => {}),
      onArchiveConversation: vi.fn(async () => {}),
      onExportConversation: vi.fn(async () => {}),
      onDeleteConversation: vi.fn(async () => {}),
      onSidebarMutated: vi.fn(),
    }

    const { container, rerender } = render(
      <SidebarBotsSection {...baseProps} currentConversationId="conv_other" />,
    )

    // All 3 rows render their indicator inside `.kv-bot-row-meta` and `小D` shows the unread blue dot.
    const metaSlots = container.querySelectorAll('.kv-bot-row-meta')
    expect(metaSlots).toHaveLength(3)
    expect(metaSlots[1]).toHaveTextContent('3')
    expect(screen.getByLabelText('有新进展或回复')).toBeInTheDocument()

    // Clicking `小D` opens its Home Chat AND clears `unseenItemActivity` so switching back to `conv_other` does NOT bring the blue dot back!
    fireEvent.click(screen.getByRole('button', { name: '小D' }))
    expect(onSelectConversation).toHaveBeenCalledWith(
      'conv_xiaod_home',
      expect.objectContaining({ id: 'conv_xiaod_home' }),
      { project: null, set: null },
    )
    rerender(<SidebarBotsSection {...baseProps} currentConversationId="conv_xiaod_home" />)
    expect(screen.queryByLabelText('有新进展或回复')).not.toBeInTheDocument()

    rerender(<SidebarBotsSection {...baseProps} currentConversationId="conv_other" />)
    expect(screen.queryByLabelText('有新进展或回复')).not.toBeInTheDocument()

    // If a collapsed sub-topic receives an unread mark, `小D` shows the blue dot and clicking `小D` expands and opens that sub-topic!
    const topicMarks = new Map([['conv_xiaod_topic', 'unread' as const]])
    rerender(
      <SidebarBotsSection
        {...baseProps}
        currentConversationId="conv_other"
        conversationRunMarks={topicMarks}
      />,
    )
    expect(screen.getByLabelText('有新进展或回复')).toBeInTheDocument()

    onSelectConversation.mockClear()
    fireEvent.click(screen.getByRole('button', { name: '小D' }))
    expect(onSelectConversation).toHaveBeenCalledWith(
      'conv_xiaod_topic',
      expect.objectContaining({ id: 'conv_xiaod_topic' }),
      { project: null, set: null },
    )
  })

  it('mounts and updates knowledge bases in BotSettingsPanel and NewBotModal', async () => {
    vi.mocked(kbListLibraries).mockResolvedValue([
      {
        id: 'kb_product',
        name: '产品知识库',
        embeddingProviderId: 'openai',
        embeddingModel: 'text-embedding-3-small',
        embeddingDim: 1536,
        createdAt: 1,
        updatedAt: 2,
        docCount: 12,
        chunkCount: 140,
      },
      {
        id: 'kb_faq',
        name: '售后 FAQ',
        embeddingProviderId: 'openai',
        embeddingModel: 'text-embedding-3-small',
        embeddingDim: 1536,
        createdAt: 1,
        updatedAt: 2,
        docCount: 8,
        chunkCount: 64,
      },
    ])

    const botWithKb: BotSummary = {
      ...sampleBot,
      skillsPath: '/tmp/bots/chief/skills',
      exclusiveSkills: [
        {
          id: 'daily-briefing',
          name: 'daily-briefing',
          description: '按高信噪比格式输出每日重点简报卡',
          path: '/tmp/bots/chief/skills/daily-briefing/SKILL.md',
        },
      ],
      knowledgeBaseIds: ['kb_product', 'kb_deleted_stale'],
    }
    setBotsSnapshotLocal({ bots: [botWithKb] })
    vi.mocked(api.botsGetSnapshot).mockResolvedValue({ bots: [botWithKb] })
    vi.mocked(api.botsUpdate).mockResolvedValue({
      ...botWithKb,
      knowledgeBaseIds: ['kb_product', 'kb_faq'],
    })

    const { unmount } = render(<BotSettingsPanel botId="bot_1" active lang="zh" />)
    expect(await screen.findByText('按高信噪比格式输出每日重点简报卡')).toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /daily-briefing/ }))
    expect(api.openLocalFile).toHaveBeenCalledWith('/tmp/bots/chief/skills/daily-briefing/SKILL.md')
    fireEvent.click(screen.getByRole('button', { name: /打开 skills 目录/ }))
    expect(api.openLocalFile).toHaveBeenCalledWith('/tmp/bots/chief/skills')

    const productToggle = await screen.findByRole('switch', { name: '挂载知识库 产品知识库' })
    const faqToggle = await screen.findByRole('switch', { name: '挂载知识库 售后 FAQ' })
    expect(productToggle).toHaveAttribute('aria-checked', 'true')
    expect(faqToggle).toHaveAttribute('aria-checked', 'false')

    fireEvent.click(faqToggle)
    await waitFor(() => {
      expect(api.botsUpdate).toHaveBeenCalledWith('bot_1', {
        knowledgeBaseIds: ['kb_product', 'kb_faq'],
      })
    })
    unmount()

    vi.mocked(api.botsCreate).mockResolvedValue({
      bot: { ...sampleBot, id: 'bot_new_kb', name: '客服专员', knowledgeBaseIds: ['kb_faq'] },
      homeConversation: { id: 'conv_new_kb', title: '客服专员', bot_id: 'bot_new_kb' },
    })
    const onCreated = vi.fn()
    render(<NewBotModal open onClose={() => {}} onCreated={onCreated} />)

    const createFaqToggle = await screen.findByRole('switch', { name: '挂载知识库 售后 FAQ' })
    fireEvent.click(createFaqToggle)
    fireEvent.change(screen.getByPlaceholderText('给它起个名字…'), {
      target: { value: '客服专员' },
    })
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: /创建/ }))
    })
    expect(api.botsCreate).toHaveBeenCalledWith(
      expect.objectContaining({
        name: '客服专员',
        knowledgeBaseIds: ['kb_faq'],
      }),
    )
    expect(onCreated).toHaveBeenCalledTimes(1)
  })
})
