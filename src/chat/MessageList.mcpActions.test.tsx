import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api/tauri'
import type { BotSummary } from '../api/botContracts'
import type { ScheduledTask, ScheduledTaskRun, ScheduledTasksChangedEvent } from '../api/scheduledTaskContracts'
import { LangContext } from '../components/i18n'
import { BotDirectHistoryProvider } from './bots/BotDirectHistory'
import { setBotsSnapshotLocal } from './bots/botsStore'
import { MessageList } from './MessageList'
import type { ChatMessage, ChatMessageSegment, ToolCallRecord } from './types'

function tool(name: string, args: unknown, result: unknown, status: ToolCallRecord['status'] = 'success'): ToolCallRecord {
  return {
    id: `${name}-${Math.random().toString(36).slice(2, 7)}`,
    name: `mcp__Kivio-server__${name}`,
    source: 'external_cli',
    status,
    arguments: JSON.stringify(args),
    result_preview: result === undefined ? undefined : JSON.stringify({ structuredContent: result }),
  }
}

function renderHistory(
  tools: ToolCallRecord[],
  onOpenConversation = vi.fn(),
  lang: 'en' | 'zh' = 'en',
) {
  const messages: ChatMessage[] = [{
    id: 'parent-answer', role: 'assistant', timestamp: 1, content: 'Finished processing the request.',
    tool_calls: tools,
    segments: [
      ...tools.map<ChatMessageSegment>((call, order) => ({
        id: `segment-${call.id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: call.id,
      })),
      { id: 'answer', kind: 'text', phase: 'plain', order: tools.length, text: 'Finished processing the request.' },
    ],
  }]
  render(<LangContext.Provider value={lang}>
    <MessageList conversationId="parent" messages={messages} onOpenConversation={onOpenConversation} lang={lang} />
  </LangContext.Provider>)
  return onOpenConversation
}

const sampleBaseBot: BotSummary = {
  id: 'source-bot',
  slug: 'source',
  name: '小萌',
  avatar: { kind: 'mascot', id: 'otter' },
  color: '#1d8f65',
  homeConversationId: 'parent',
  runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
  inheritGlobalL1: true,
  paused: false,
  firstRun: false,
  tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
  itemsStaleDays: 7,
  itemsSeenEventId: 0,
  connector: null,
  sortOrder: 0,
  createdAt: 1700000000,
  updatedAt: 1700000100,
  homePath: '/tmp/bots/source',
  needsYouCount: 0,
  workingCount: 0,
  waitingCount: 0,
  unseenItemActivity: false,
}

afterEach(() => {
  setBotsSnapshotLocal({ bots: [] })
  vi.restoreAllMocks()
  window.history.replaceState(null, '', window.location.pathname + window.location.search)
})

describe('Kivio action receipts in conversation history', () => {
  it('omits retired Bot-to-Bot relay requests and replies in Bot chats while preserving incoming consultation replies in ordinary chats', () => {
    const messages: ChatMessage[] = [
      { id: 'queued-1', role: 'user', timestamp: 1, content: '[跨数字员工请求 · 来自「甲」]\n<peer_bot_message from="甲">旧问题</peer_bot_message>' },
      { id: 'queued-2', role: 'user', timestamp: 2, content: '[跨数字员工问题回执 · 来自「乙」]\n<peer_bot_reply from="乙">旧答复</peer_bot_reply>' },
      { id: 'answer', role: 'assistant', timestamp: 3, content: '乙已确认周五交付。' },
    ]
    const { unmount } = render(<MessageList botId="bot-jia" conversationId="parent" messages={messages} />)
    expect(screen.getByText('乙已确认周五交付。')).toBeVisible()
    expect(screen.queryByText(/旧问题|旧答复/)).toBeNull()
    expect(screen.queryByRole('button', { name: /消息来自/ })).toBeNull()
    unmount()

    render(<MessageList conversationId="ordinary-chat" messages={[
      { id: 'reply-legacy', role: 'user', timestamp: 1, content: '[跨数字员工问题回执 · 来自「小D」(id: `bot_xiaod`) (conv: `conv_xiaod`) (message: `msg_peer_1`) · 类型：completed]\n说明\n\n<peer_bot_reply from="小D">\n在线\n</peer_bot_reply>' },
      { id: 'reply-summary', role: 'assistant', timestamp: 2, content: '小D 在线。' },
    ]} />)
    expect(screen.getByRole('button', { name: /消息来自.*小D/ })).toBeVisible()

    renderHistory([tool('bot_send', { action: 'send', to: 'OldBot', purpose: 'question' }, {
      status: 'queued', messageId: 'msg_peer_1', toBotName: 'OldBot',
    })])
    expect(screen.queryByRole('button', { name: /Message sent to OldBot/ })).toBeNull()
  })

  it('shows resultless ACP Bot sends once per saved message and keeps silent records (including running ones) out of the main chat', () => {
    const botId = 'source-bot'
    const acpSend = (messageId: string, operationKey: string, deliveryState = 'delivered'): ToolCallRecord => ({
      id: 'acp-tool-1', name: 'Run mcp_Kivio-server_bot_send', source: 'external_cli', status: 'completed',
      structured_content: {
        sessionUpdate: 'tool_call_update',
        rawInput: { action: 'send', body: 'Check the mailbox', operation_key: operationKey },
        kivioMcpResult: {
          toBotName: 'Mailbox',
          deliveryState,
          botDirectMessage: { messageId, threadId: messageId, senderBotId: botId, recipientBotId: 'mail-bot' },
        },
      },
    })
    const calls: ToolCallRecord[] = [
      acpSend('send-1', 'operation-1'),
      acpSend('send-1', 'operation-1'),
      acpSend('send-2', 'operation-2'),
      acpSend('progress', 'operation-3', 'silent'),
      {
        id: 'native-silent-running', name: 'write', source: 'native', status: 'running',
        arguments: { path: 'tool://bot_send', content: JSON.stringify({ action: 'reply', reply_to: 'send-1', kind: 'progress', body: 'Working...' }) },
      },
      {
        id: 'native-tool', name: 'write', source: 'native', status: 'completed',
        arguments: { path: 'tool://bot_send', content: JSON.stringify({ action: 'reply', kind: 'acknowledged' }) },
        structuredContent: {
          toBotName: 'Mailbox', deliveryState: 'silent',
          botDirectMessage: { messageId: 'acknowledgement', threadId: 'send-1', senderBotId: botId, recipientBotId: 'mail-bot' },
        },
      },
    ]
    const messages: ChatMessage[] = calls.flatMap((call, index) => [
      { id: `ask-${index}`, role: 'user', timestamp: index + 1, content: 'Ask Mailbox for me.' },
      { id: `answer-${index}`, role: 'assistant', timestamp: index + 1, content: 'I asked Mailbox.', tool_calls: [call] },
    ])
    render(<LangContext.Provider value="en">
      <BotDirectHistoryProvider botId={botId} conversationId="parent">
        <MessageList botId={botId} conversationId="parent" messages={messages} />
      </BotDirectHistoryProvider>
    </LangContext.Provider>)
    expect(screen.getAllByRole('button', { name: 'Message sent to Mailbox' })).toHaveLength(2)
    expect(screen.queryByRole('status', { name: /Sending/ })).toBeNull()
    expect(screen.getAllByText('I asked Mailbox.')).toHaveLength(6)
  })

  it('resolves non-greyscale mascot, emoji, and custom image avatars for Bot send/receive notices and preserves chronological order', () => {
    const writerBot: BotSummary = {
      ...sampleBaseBot,
      id: 'bot_writer',
      slug: 'x-writer',
      name: 'X AI 笔杆',
      avatar: { kind: 'mascot', id: 'seahorse' },
      color: '#1d6bf0',
      paused: true, // Even when paused, identity avatar in timeline notice must NOT be greyscaled!
    }
    const mailBot: BotSummary = {
      ...sampleBaseBot,
      id: 'bot_mail',
      slug: 'mail-butler',
      name: '邮件管家',
      avatar: { kind: 'emoji', emoji: '📬' },
      color: '#1d8f65',
    }
    const customImgBot: BotSummary = {
      ...sampleBaseBot,
      id: 'bot_design',
      slug: 'designer',
      name: '视觉设计师',
      avatar: { kind: 'image', dataUrl: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=' },
    }
    setBotsSnapshotLocal({ bots: [sampleBaseBot, writerBot, mailBot, customImgBot] })

    const messages: ChatMessage[] = [
      {
        id: 'turn-1',
        role: 'assistant',
        timestamp: 10,
        content: '晨间样帖审过了。',
        tool_calls: [
          {
            id: 'dm-out-1',
            name: 'bot_send',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'send', to: 'bot_writer', purpose: 'handoff', subject: '晨间样帖' }),
            structured_content: {
              botDirectMessage: { messageId: 'msg_dm_out_1', threadId: 'msg_dm_out_1', senderBotId: 'source-bot', recipientBotId: 'bot_writer' },
            },
          },
          {
            id: 'dm-out-img',
            name: 'bot_send',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'send', to: '@designer', purpose: 'question', subject: '配图' }),
            structured_content: {
              botDirectMessage: { messageId: 'msg_dm_design', threadId: 'msg_dm_design', senderBotId: 'source-bot', recipientBotId: 'bot_design' },
              toBotName: '视觉设计师',
              purpose: 'question',
              targetConversationId: 'conv_design',
            },
          },
        ],
        segments: [
          { id: 'seg-intro', kind: 'text', phase: 'plain', order: 0, text: '先交给笔杆润色。' },
          { id: 'seg-dm-1', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: 'dm-out-1' },
          { id: 'seg-dm-img', kind: 'tool', phase: 'tool_loop', order: 2, tool_call_id: 'dm-out-img' },
          { id: 'seg-final', kind: 'text', phase: 'plain', order: 3, text: '晨间样帖审过了。' },
        ],
      },
      // Duplicate incoming rows with same messageId should render only once
      {
        id: 'msg_dm_in_1',
        role: 'user',
        timestamp: 11,
        content: '[Bot 私聊]\n> 来自「邮件管家」 · 确认信\n> 已收到邮件。',
        botDirectMessage: { messageId: 'msg_dm_in_1', threadId: 'msg_dm_out_1', senderBotId: 'bot_mail', recipientBotId: 'source-bot' },
      },
      {
        id: 'msg_dm_in_1_dup',
        role: 'user',
        timestamp: 11,
        content: '重复副本',
        botDirectMessage: { messageId: 'msg_dm_in_1', threadId: 'msg_dm_out_1', senderBotId: 'bot_mail', recipientBotId: 'source-bot' },
      },
      // Imported legacy [Bot 私聊] prompt without structured botDirectMessage field still renders centered notice + avatar
      {
        id: 'msg_dm_imported',
        role: 'user',
        timestamp: 12,
        content: '[Bot 私聊]\n> 来自「X AI 笔杆」 · 终稿\n> 已改好。\n\n本条消息 ID：msg_dm_imported_9。请用 bot_send(action=reply) 显式发信。',
      },
    ]

    const { container } = render(
      <LangContext.Provider value="zh">
        <BotDirectHistoryProvider botId="source-bot" conversationId="parent">
          <MessageList botId="source-bot" conversationId="parent" messages={messages} onOpenConversation={vi.fn()} lang="zh" />
        </BotDirectHistoryProvider>
      </LangContext.Provider>,
    )

    const outBtn = screen.getByRole('button', { name: '已发消息给 X AI 笔杆' })
    const designBtn = screen.getByRole('button', { name: '已发消息给 视觉设计师' })
    const inMailBtns = screen.getAllByRole('button', { name: '消息来自 邮件管家' })
    const importedBtn = screen.getByRole('button', { name: '消息来自 X AI 笔杆' })
    expect(inMailBtns).toHaveLength(1)
    expect(importedBtn).toBeVisible()

    // Verify paused peer Bot mascot is NOT greyscaled
    const writerAvatar = outBtn.querySelector('.kv-bot-avatar-momo')!
    expect(writerAvatar).not.toBeNull()
    expect(writerAvatar.className).not.toContain('grayscale')

    // Verify emoji and custom image avatars render inside their respective notices
    expect(inMailBtns[0]).toHaveTextContent('📬')
    expect(designBtn.querySelector('img')).not.toBeNull()

    // Verify chronological order: intro text -> dm-out-1 -> dm-out-img -> final answer -> incoming mail
    const intro = screen.getByText('先交给笔杆润色。')
    const finalText = screen.getByText('晨间样帖审过了。')
    expect(intro.compareDocumentPosition(outBtn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(outBtn.compareDocumentPosition(designBtn) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(designBtn.compareDocumentPosition(finalText) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(finalText.compareDocumentPosition(inMailBtns[0]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(container.querySelectorAll('.kv-timeline-notice')).toHaveLength(4)
  })

  it('distinguishes running and failed bot_send calls and keeps bot_send list/items queries out of timeline notices', () => {
    setBotsSnapshotLocal({
      bots: [
        sampleBaseBot,
        { ...sampleBaseBot, id: 'bot_mail', slug: 'mail', name: '邮件管家', avatar: { kind: 'emoji', emoji: '📬' } },
      ],
    })
    renderHistory([
      tool('bot_send', { action: 'list' }, { bots: [] }),
      tool('bot_send', { action: 'items', to: 'mail' }, { items: [] }),
      tool('bot_send', { action: 'chats', to: 'mail' }, { conversations: [{ id: 'conv_mail', title: '收件箱', isHome: true }] }),
      tool('bot_send', { action: 'send', to: '@mail', purpose: 'question', subject: '查信' }, undefined, 'running'),
      {
        id: 'bot-send-err',
        name: 'bot_send',
        source: 'native',
        status: 'error',
        arguments: JSON.stringify({ action: 'send', to: '邮件管家', purpose: 'question', subject: '超长信件' }),
        error: '私聊正文不能为空',
      },
    ], vi.fn(), 'zh')

    // Pure queries stay inside Worked group and never produce .kv-timeline-notice
    expect(document.querySelectorAll('.kv-timeline-notice')).toHaveLength(2)
    expect(screen.getByRole('status', { name: '正在发消息给 邮件管家' })).toBeVisible()
    expect(screen.getByRole('status', { name: '未能发消息给 邮件管家' })).toBeVisible()
    expect(screen.getByText('私聊正文不能为空')).toBeVisible()
  })

  it('folds a failed bot_send retry into Work and renders legacy work_request receipts without receiptKind', () => {
    setBotsSnapshotLocal({
      bots: [
        { ...sampleBaseBot, id: 'bot_xiaod', slug: 'd', name: '小D', avatar: { kind: 'emoji', emoji: '🐸' } },
      ],
    })
    renderHistory([
      {
        id: 'bot-send-attempt-1',
        name: 'bot_send',
        source: 'native',
        status: 'error',
        arguments: JSON.stringify({
          action: 'send',
          to: '@d',
          purpose: 'handoff',
          subject: '撰写说明',
          operation_key: 'doc-handoff-1',
        }),
        error: 'Automated messages cannot execute slash commands or approve plans',
      },
      {
        id: 'bot-send-attempt-2',
        name: 'bot_send',
        source: 'native',
        status: 'success',
        arguments: JSON.stringify({
          action: 'send',
          to: '@d',
          purpose: 'handoff',
          subject: '撰写说明',
          operation_key: 'doc-handoff-1',
        }),
        structured_content: {
          messageId: 'msg_peer_legacy_1',
          status: 'queued',
          purpose: 'handoff',
          targetConversationId: 'conv_xiaod',
          toBotId: 'bot_xiaod',
          toBotName: '小D',
        },
      },
    ], vi.fn(), 'zh')

    expect(screen.queryByRole('status', { name: '未能发消息给 小D' })).toBeNull()
    expect(document.querySelectorAll('[data-timeline-notice="bot-send"]')).toHaveLength(1)
    expect(screen.getByText('已发消息给')).toBeVisible()
    expect(screen.getByText('小D')).toBeVisible()
  })

  it('opens the conversation created directly and the conversation returned by a wrapped fork', () => {
    const open = renderHistory([
      tool('kivio_thread_launch', { title: 'Write docs' }, { thread_id: 'new-thread' }),
      tool('tool_call', { name: 'kivio_thread_transfer', arguments: { action: 'fork' } },
        { thread_id: 'fork-thread', source_thread_id: 'parent', warning: 'Some history was unavailable' }),
    ])
    fireEvent.click(screen.getByRole('button', { name: 'Open Write docs' }))
    fireEvent.click(screen.getByRole('button', { name: 'Open Forked conversation' }))
    expect(open.mock.calls).toEqual([['new-thread'], ['fork-thread']])
    expect(screen.getByText('Some history was unavailable')).toBeVisible()
  })

  it('opens created batch threads by receipt index and keeps item failures visible', () => {
    const open = renderHistory([
      tool('create_threads', { threads: [{ title: 'Review' }, { title: 'Build' }, { title: 'Document' }] },
        { request_id: 'batch', threads: [
          { index: 2, thread_id: 'docs', status: 'queued' },
          { index: 0, thread_id: 'review', status: 'idle' },
          { index: 1, status: 'failed', error: 'Project no longer exists' },
        ] }),
    ])
    expect(screen.getByText('Project no longer exists')).toBeVisible()
    expect(screen.queryByRole('button', { name: 'Open Build' })).toBeNull()
    fireEvent.click(screen.getByRole('button', { name: 'Open Review' }))
    fireEvent.click(screen.getByRole('button', { name: 'Open Document' }))
    expect(open.mock.calls).toEqual([['review'], ['docs']])
  })

  it('routes a schedule creation receipt to the scheduled task detail page with tooltip metadata', () => {
    window.history.replaceState(null, '', '#chat/parent')
    renderHistory([tool('schedule', { action: 'create' },
      { created: { id: 'scheduled-id', name: 'Weekly check', nextRunAt: '2026-12-01 09:00' } })])
    const noticeBtn = screen.getByRole('button', { name: 'Scheduled task created Weekly check' })
    expect(noticeBtn).toBeVisible()
    expect(noticeBtn).toHaveAttribute('title', expect.stringContaining('2026-12-01 09:00'))
    fireEvent.click(noticeBtn)
    expect(window.location.hash).toBe('#chat/schedules/scheduled-id')
  })

  it('shows the native and on-demand tool://schedule receipt on reopening a conversation', () => {
    renderHistory([
      {
        id: 'news', name: 'schedule', source: 'native', status: 'success',
        arguments: JSON.stringify({ action: 'create', name: 'Daily news' }),
        result_preview: JSON.stringify({ created: { id: 'saved', name: 'Daily news', nextRunAt: '2026-12-01 09:00' } }),
      },
      {
        id: 'ondemand', name: 'write', source: 'native', status: 'success',
        arguments: JSON.stringify({ path: 'tool://schedule', content: JSON.stringify({ action: 'create', name: 'Kivio 2000星推广跟进' }) }),
        structured_content: { created: { id: 'saved-2', name: 'Kivio 2000星推广跟进', nextRunAt: '2026-12-06 10:00' } },
      },
    ], vi.fn(), 'zh')
    expect(screen.getByRole('button', { name: '已创建定时任务 Daily news' })).toBeVisible()
    expect(screen.getByRole('button', { name: '已创建定时任务 Kivio 2000星推广跟进' })).toBeVisible()
  })

  it('covers create, pause/disable, resume, update, delete, run_now (including live run updates), webhook actions, and excludes pure queries', async () => {
    let scheduledHandler: ((event: ScheduledTasksChangedEvent) => void) | undefined
    const taskFixture: ScheduledTask = {
      id: 'sched-ops',
      name: '晨间巡检',
      prompt: '检查服务状态',
      schedule: { kind: 'daily', hour: 9, minute: 0 },
      conversationId: 'parent',
      enabled: true,
      status: 'active',
      nextRunAt: 1900000000,
      lastRunAt: null,
      runCount: 0,
      lastError: null,
      source: 'chat',
      createdAt: 1,
      updatedAt: 1,
    }
    let currentLiveRuns: ScheduledTaskRun[] = []
    vi.spyOn(api, 'scheduledTaskRuns').mockResolvedValue([{
      id: 'run-before-restart', taskId: taskFixture.id, trigger: 'manual', status: 'failed',
      conversationId: 'parent', error: '上一次运行未能连接', createdAt: 1,
      scheduledAt: null, startedAt: 2, finishedAt: 3,
    }])
    vi.spyOn(api, 'onScheduledTasksChanged').mockImplementation(async (cb) => {
      scheduledHandler = cb
      return () => {}
    })
    vi.spyOn(api, 'scheduledTasksSnapshot').mockImplementation(async () => ({
      tasks: [taskFixture],
      liveRuns: currentLiveRuns,
    }))

    renderHistory([
      // Pure queries must NOT create timeline events
      tool('schedule', { action: 'list' }, { tasks: [taskFixture] }),
      tool('kivio_schedule_webhook', { action: 'status', id: 'sched-ops' }, { active: false }),
      // Pause (enabled: false when previously enabled)
      tool('schedule', { action: 'update', id: 'sched-ops', enabled: false },
        { updated: { id: 'sched-ops', name: '晨间巡检', enabled: false }, previousEnabled: true }),
      // Editing prompt while already paused stays "已更新定时任务", NOT "已暂停定时任务"
      tool('schedule', { action: 'update', id: 'sched-ops', prompt: '新提示词' },
        { updated: { id: 'sched-ops', name: '晨间巡检', enabled: false }, previousEnabled: false }),
      // Resume (enabled: true when previously paused)
      tool('schedule', { action: 'update', id: 'sched-ops', enabled: true },
        { updated: { id: 'sched-ops', name: '晨间巡检', enabled: true }, previousEnabled: false }),
      // Webhook enable & revoke (resolving task name from scheduledTasks store via id!)
      tool('kivio_schedule_webhook', { action: 'create', id: 'sched-ops' },
        { webhook_url: 'http://127.0.0.1:9999/hooks/schedule/abc', method: 'POST' }),
      tool('kivio_schedule_webhook', { action: 'revoke', id: 'sched-ops' }, { revoked: true }),
      // Manual run with live state progression (queued -> running -> succeeded)
      tool('schedule', { action: 'run_now', id: 'sched-ops' },
        { run: { id: 'run-live-9', taskId: 'sched-ops', status: 'queued' }, taskName: '晨间巡检' }),
      tool('schedule', { action: 'run_now', id: 'sched-ops' },
        { run: { id: 'run-before-restart', taskId: 'sched-ops', status: 'queued' }, taskName: '晨间巡检' }),
      // Delete (confirmed via deleted + taskName, non-navigating)
      tool('schedule', { action: 'delete', id: 'sched-del' },
        { deleted: 'sched-del', taskName: '旧周报提醒' }),
    ], vi.fn(), 'zh')

    expect(await screen.findByText('上一次运行未能连接')).toBeVisible()
    expect(document.querySelectorAll('[data-timeline-notice="schedule"]')).toHaveLength(8)
    expect(screen.getByRole('button', { name: '已暂停定时任务 晨间巡检' })).toBeVisible()
    expect(screen.getByRole('button', { name: '已更新定时任务 晨间巡检' })).toBeVisible()
    expect(screen.getByRole('button', { name: '已恢复定时任务 晨间巡检' })).toBeVisible()
    expect(await screen.findByRole('button', { name: '已启用定时任务 Webhook 晨间巡检' })).toBeVisible()
    expect(screen.getByRole('button', { name: '已停用定时任务 Webhook 晨间巡检' })).toBeVisible()
    expect(screen.getByRole('button', { name: '已请求运行定时任务 晨间巡检' })).toBeVisible()
    expect(screen.getByText('已删除定时任务')).toBeVisible()
    expect(screen.getByText('旧周报提醒')).toBeVisible()
    expect(screen.queryByRole('button', { name: /已删除定时任务/ })).toBeNull()

    // Live run transitions to running, then to completed
    const liveRunBase: ScheduledTaskRun = {
      id: 'run-live-9',
      taskId: 'sched-ops',
      trigger: 'manual',
      scheduledAt: null,
      status: 'running',
      conversationId: 'parent',
      error: null,
      createdAt: 10,
      startedAt: 11,
      finishedAt: null,
    }
    await act(async () => {
      currentLiveRuns = [liveRunBase]
      scheduledHandler?.({ taskId: 'sched-ops', run: liveRunBase })
    })
    expect(screen.getByRole('status', { name: '正在运行定时任务 晨间巡检' })).toBeVisible()

    await act(async () => {
      currentLiveRuns = []
      scheduledHandler?.({ taskId: 'sched-ops', run: { ...liveRunBase, status: 'succeeded', finishedAt: 15 } })
    })
    expect(screen.getByRole('button', { name: '已运行定时任务 晨间巡检' })).toBeVisible()
  })

  it('shows the error from a failed MCP result when the provider reports completion', () => {
    renderHistory([{
      id: 'refused', name: 'mcp__Kivio-server__tool_call', source: 'external_cli', status: 'success',
      arguments: JSON.stringify({ name: 'schedule', arguments: { action: 'create', name: 'Daily news' } }),
      result_preview: JSON.stringify({ isError: true, content: [{ type: 'text', text: 'This thread is read-only.' }] }),
    }])
    expect(screen.getByRole('button', { name: 'Create scheduled task · Failed Daily news' })).toBeVisible()
    expect(screen.getByText('This thread is read-only.')).toBeVisible()
    expect(screen.queryByText('Scheduled task created')).toBeNull()
  })

  it('shows the ACP action when a long argument preview has been truncated', () => {
    renderHistory([{
      id: 'running', name: 'Calling Kivio-server.tool_call (MCP)', source: 'external_cli', status: 'running',
      arguments: '{"sessionUpdate":"tool_call","rawInput":{"name":"sched…',
      structured_content: { sessionUpdate: 'tool_call', rawInput: { name: 'schedule', arguments: {
        action: 'create', name: 'Daily AI news', schedule: { kind: 'daily', time: '09:00' },
      } } },
    }])
    expect(screen.getByRole('status', { name: 'Scheduling a task Daily AI news' })).toBeVisible()
    expect(screen.queryByText('Scheduled task created')).toBeNull()
  })

  it('recognizes Grok’s use_tool wrapper and its confirmed MCP result', () => {
    const grok = {
      sessionUpdate: 'tool_call', toolCallId: 'call_2', title: 'use_tool',
      _meta: { 'x.ai/tool': { name: 'use_tool', namespace: 'grok_build' } },
      rawInput: { variant: 'UseTool', tool_name: 'Kivio-server__tool_call',
        tool_input: { name: 'schedule', arguments: { action: 'create', delay_minutes: 5, prompt: 'Collect AI news' } } },
    }
    renderHistory([
      { id: 'grok-running', source: 'external_cli', name: 'use_tool', status: 'running', structured_content: grok },
      { id: 'grok-done', source: 'external_cli', name: 'use_tool', status: 'success',
        structured_content: { ...grok, kivioMcpResult: { created: { id: 'fixture-saved', nextRunAt: '09:00' } } } },
    ])
    expect(screen.getByRole('status', { name: 'Scheduling a task' })).toBeVisible()
    const createdBtn = screen.getByRole('button', { name: 'Scheduled task created' })
    expect(createdBtn).toBeVisible()
    expect(createdBtn).toHaveAttribute('title', expect.stringContaining('09:00'))
  })

  it('uses the Gemini dispatcher ID for an action hint, suppresses list results, and shows the receipt for creation', () => {
    const title = 'tool_call(name: schedule, arguments: (action: create, name: Client protocol check))'
    const gemini = {
      sessionUpdate: 'tool_call', title,
      toolCallId: 'mcp_Kivio-server_tool_call__mcp_Kivio-server_tool_call_1795976487861_0', status: 'pending', content: [],
    }
    renderHistory([
      { id: 'gemini-active', source: 'external_cli', name: title, status: 'running', structured_content: gemini },
      { id: 'gemini-empty', source: 'external_cli', name: title, status: 'success', structured_content: gemini },
      { id: 'gemini-list', source: 'external_cli', name: title, status: 'success', structured_content: gemini,
        result_preview: JSON.stringify({ tasks: [] }) },
      { id: 'gemini-done', source: 'external_cli', name: title, status: 'success', structured_content: gemini,
        result_preview: JSON.stringify({ created: { id: 'fixture-saved', nextRunAt: '09:00' } }) },
    ])
    expect(screen.getByRole('status', { name: 'Managing scheduled tasks' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'Manage scheduled tasks · Call completed' })).toBeVisible()
    expect(screen.getAllByRole('button', { name: 'Scheduled task created' })).toHaveLength(1)
    expect(document.querySelectorAll('[data-timeline-notice="schedule"]')).toHaveLength(3)
  })

  it('recognizes Kimi’s pending arguments and the registered Pi and DeepSeek Harness tool names', () => {
    const name = 'mcp__Kivio-server__tool_call'
    const args = { name: 'schedule', arguments: { action: 'create', name: 'Client protocol check' } }
    renderHistory([
      { id: 'kimi', source: 'external_cli', name, status: 'running', structured_content: {
        sessionUpdate: 'tool_call', toolCallId: '0:call_1', title: name, status: 'pending',
        content: [{ type: 'content', content: { type: 'text', text: JSON.stringify(args) } }],
      } },
      { id: 'kimi-done', source: 'external_cli', name, status: 'success',
        structured_content: { sessionUpdate: 'tool_call', rawInput: args },
        result_preview: '{"created":{"id":"fixture-saved","nextRunAt":"09:00"}}' },
      { id: 'pi', source: 'external_cli', name, status: 'success', arguments: JSON.stringify(args),
        structured_content: { ...args, kivioMcpResult: { created: { id: 'pi', name: 'Pi schedule' } } } },
      { id: 'dsh', source: 'external_cli', name, status: 'success', arguments: JSON.stringify(args),
        result_preview: 'Scheduled at 09:00' },
    ])
    expect(screen.getByRole('status', { name: 'Scheduling a task Client protocol check' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'Scheduled task created Client protocol check' })).toHaveAttribute('title', expect.stringContaining('09:00'))
    expect(screen.getByRole('button', { name: 'Scheduled task created Pi schedule' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'Create scheduled task · Call completed Client protocol check' })).toBeVisible()
  })

  it('keeps lookalike provider wrappers out of the task timeline', () => {
    const title = 'tool_call(name: schedule, arguments: (action: create))'
    const result_preview = '{"created":{"id":"foreign"}}'
    renderHistory([
      { id: 'foreign-gemini', name: title, source: 'external_cli', status: 'success', result_preview,
        structured_content: { sessionUpdate: 'tool_call', title, toolCallId: 'mcp_Calendar_tool_call__mcp_Kivio-server_tool_call_123_0' } },
      { id: 'foreign-grok', name: 'use_tool', source: 'external_cli', status: 'success', result_preview,
        structured_content: { sessionUpdate: 'tool_call', _meta: { 'x.ai/tool': { name: 'use_tool', namespace: 'grok_build' } },
          rawInput: { tool_name: 'Calendar__tool_call', tool_input: { name: 'schedule', arguments: { action: 'create' } } } } },
    ])
    expect(screen.queryByText('Scheduled task created')).toBeNull()
    expect(document.querySelectorAll('[data-timeline-notice="schedule"]')).toHaveLength(0)
  })

  it.each([
    ['error', 'Create scheduled task · Failed Daily news'],
    ['completed', 'Create scheduled task · Call completed Daily news'],
  ])('uses the inner OpenCode schedule status %s and keeps script output separate from the receipt', (status, label) => {
    window.history.replaceState(null, '', '#chat/parent')
    renderHistory([{
      id: 'open-code', name: 'execute', source: 'external_cli', status: 'success',
      structured_content: { sessionUpdate: 'tool_call', name: 'execute', rawOutput: { metadata: { toolCalls: [
        { tool: 'Kivio-server.tool_search', status: 'completed', input: { query: 'schedule' } },
        { tool: 'Kivio-server.tool_call', status, input: { name: 'schedule', arguments: { action: 'create', name: 'Daily news' } } },
      ] } } },
      result_preview: JSON.stringify({ created: { id: 'script-output', name: 'Script output' } }),
    }])
    expect(screen.queryByText('Scheduled task created')).toBeNull()
    expect(screen.queryByText('Script output')).toBeNull()
    if (status === 'completed') {
      const btn = screen.getByRole('button', { name: label })
      expect(btn).toBeVisible()
      fireEvent.click(btn)
      expect(window.location.hash).toBe('#chat/schedules')
    } else {
      expect(screen.getByRole('status', { name: label })).toBeVisible()
    }
  })

  it('keeps another MCP server’s schedule tool out of Kivio task receipts', () => {
    const foreign = tool('schedule', { action: 'create' }, { created: { id: 'other', name: 'Other calendar' } })
    renderHistory([{ ...foreign, name: 'mcp__calendar__schedule' },
      { ...foreign, id: 'bare', name: 'schedule', source: 'mcp', serverId: 'calendar' }])
    expect(screen.queryByText('Scheduled task created')).toBeNull()
    expect(document.querySelectorAll('[data-timeline-notice="schedule"]')).toHaveLength(0)
  })

  it('preserves the execute work row for a script that calls multiple services', () => {
    renderHistory([{
      id: 'mixed', name: 'execute', source: 'external_cli', status: 'success',
      structured_content: { sessionUpdate: 'tool_call_update', rawOutput: { metadata: { toolCalls: [
        { tool: 'Kivio-server.schedule', status: 'completed', input: { action: 'create', name: 'Daily news' } },
        { tool: 'calendar.schedule', status: 'completed', input: { action: 'create' } },
      ] } } }, result_preview: 'Script output',
    }])
    expect(screen.queryByText('Create scheduled task · Call completed')).toBeNull()
    expect(document.querySelectorAll('[data-timeline-notice="schedule"]')).toHaveLength(0)
    fireEvent.click(screen.getByRole('button', { name: /Worked/ }))
    fireEvent.click(within(screen.getByRole('region', { name: 'Work groups' })).getByRole('button', { expanded: false }))
    expect(screen.getByRole('button', { name: /execute/i })).toBeVisible()
  })

  it('shows a manual run receipt without navigating an independent popout', () => {
    window.history.replaceState(null, '', '#chat/popout/parent')
    renderHistory([tool('schedule', { action: 'run_now', id: 'scheduled-id' },
      { run: { id: 'scheduled-run', taskId: 'scheduled-id', status: 'queued' } })])
    expect(screen.getByText('Scheduled task run requested')).toBeVisible()
    expect(screen.queryByRole('button', { name: /Scheduled task run requested/ })).toBeNull()
  })

  it('renders outgoing work-chat reply notices for both explicit bot_send replies and host-relayed question answers', () => {
    const openConversation = vi.fn()
    const messages: ChatMessage[] = [
      {
        id: 'msg_peer_q1',
        role: 'user',
        timestamp: 1,
        content: '[工作会话协同请求 · 来自对话「询问助手能力范围」(conv: `conv_work_1`) · 类型：question · 主题：在线确认]\n如果本轮就能回答，请直接给出结论。\n\n<peer_bot_message from="询问助手能力范围">\n请回一句「在线」\n</peer_bot_message>\n\n协作请求 ID：msg_peer_q1。简单问题可直接回答。',
      },
      {
        id: 'ans-auto',
        role: 'assistant',
        timestamp: 2,
        stream_outcome: 'completed',
        content: '在线',
      },
      {
        id: 'msg_peer_h1',
        role: 'user',
        timestamp: 3,
        content: '[工作会话协同请求 · 来自对话「项目编排分析」(conv: `conv_work_2`) · 类型：handoff · 主题：补充说明]\n这是一项正式移交。\n\n<peer_bot_message from="项目编排分析">\n请整理说明\n</peer_bot_message>\n\n协作请求 ID：msg_peer_h1。调用 bot_send(action=reply)。',
      },
      {
        id: 'ans-explicit',
        role: 'assistant',
        timestamp: 4,
        stream_outcome: 'completed',
        content: '已完成整理并回传。',
        tool_calls: [
          tool('bot_send', { action: 'reply', request_id: 'msg_peer_h1', reply_kind: 'accepted', body: '已接手' }, { status: 'saved', requestId: 'msg_peer_h1', messageId: 'msg_peer_ack', replyKind: 'accepted' }),
          tool('bot_send', { action: 'reply', request_id: 'msg_peer_h1', reply_kind: 'completed', body: '整理完毕' }, { status: 'saved', requestId: 'msg_peer_h1', messageId: 'msg_peer_done' }),
        ],
        segments: [
          { id: 's-ack', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'tool-0' },
          { id: 's-done', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: 'tool-1' },
          { id: 's-txt', kind: 'text', phase: 'plain', order: 2, text: '已完成整理并回传。' },
        ],
      },
    ]
    // Ensure tool IDs match segments
    messages[3].tool_calls![0].id = 'tool-0'
    messages[3].tool_calls![1].id = 'tool-1'

    render(
      <MessageList
        botId="bot-daily"
        conversationId="conv_daily"
        messages={messages}
        onOpenConversation={openConversation}
      />,
    )

    const autoReplyBtn = screen.getByRole('button', { name: /已回复对话.*询问助手能力范围/ })
    expect(autoReplyBtn).toBeVisible()
    fireEvent.click(autoReplyBtn)
    expect(openConversation).toHaveBeenCalledWith('conv_work_1', 'msg_peer_q1')

    const explicitReplyBtn = screen.getByRole('button', { name: /已回复对话.*项目编排分析/ })
    expect(explicitReplyBtn).toBeVisible()
    fireEvent.click(explicitReplyBtn)
    expect(openConversation).toHaveBeenCalledWith('conv_work_2', 'msg_peer_done')

    // Silent `accepted` reply must not produce a second timeline notice for msg_peer_h1
    expect(document.querySelectorAll('[data-timeline-notice="bot-work-reply"]')).toHaveLength(2)
  })

  it('renders unified inline Bot, local file, skill, and command entities in user messages while ignoring email addresses', () => {
    setBotsSnapshotLocal({
      bots: [
        {
          ...sampleBaseBot,
          id: 'bot-xiaod',
          slug: 'xiaod',
          name: '小D',
          homeConversationId: 'conv_xiaod',
          avatar: { kind: 'mascot', id: 'otter' },
          color: '#1d8f65',
        },
      ],
    })
    const openConversation = vi.fn()
    const { container } = render(
      <MessageList
        conversationId="ordinary-mention"
        onOpenConversation={openConversation}
        messages={[
          {
            id: 'u-mention',
            role: 'user',
            timestamp: 1,
            content: '请 @小D 用 $caveman 和 /plan 核对 @src/chat/InputBar.tsx 与 user@xiaod.com 的模板',
          },
        ]}
      />,
    )
    const botChip = container.querySelector('button[data-bot-mention="bot-xiaod"]')!
    expect(botChip).toHaveTextContent('小D')
    expect(botChip).not.toHaveTextContent('@')
    expect(botChip.querySelector('.kv-bot-avatar-momo')).not.toBeNull()
    fireEvent.click(botChip)
    expect(openConversation).toHaveBeenCalledWith('conv_xiaod')

    const fileChip = container.querySelector('button[data-entity-kind="file"]')!
    expect(fileChip).toHaveTextContent('InputBar.tsx')
    expect(fileChip).not.toHaveTextContent('@')

    expect(container.querySelector('[data-entity-kind="skill"]')).toHaveTextContent('caveman')
    expect(container.querySelector('[data-entity-kind="command"]')).toHaveTextContent('plan')
    expect(screen.getByText(/user@xiaod\.com/)).toBeVisible()
  })
})
