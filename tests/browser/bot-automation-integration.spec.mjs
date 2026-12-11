import { expect, test } from '@playwright/test'

test.beforeEach(async ({ page }) => {
  page.on('pageerror', (err) => console.error('PAGEERROR:', err))
  await page.emulateMedia({ colorScheme: 'light', reducedMotion: 'reduce' })
  await page.setViewportSize({ width: 1380, height: 900 })

  await page.addInitScript(() => {
    localStorage.clear()
    localStorage.setItem('kivio-theme-mode', 'light')

    const callbacks = new Map()
    const eventListeners = new Map()
    const emitEvent = (eventName, payload) => {
      const ids = eventListeners.get(eventName) || []
      for (const id of ids) {
        const fn = callbacks.get(id)
        if (fn) fn({ event: eventName, id, payload })
      }
    }
    window.__emitTauriEvent = emitEvent

    const botId = 'bot_chief_1'
    const homeConvId = 'conv_bot_home_1'
    const topicConvId = 'conv_bot_topic_2'
    const peerId = 'bot_ops_2'
    const outgoing = { messageId: 'msg_dm_question', threadId: 'msg_dm_question', senderBotId: botId, recipientBotId: peerId }
    const incoming = { messageId: 'msg_dm_answer', threadId: outgoing.threadId, senderBotId: peerId, recipientBotId: botId }
    const emails = [
      { ...outgoing, sequence: 1, targetConversationId: 'peer_inbox', subject: '确认注册邮件', body: '今天的注册邮件到了吗？', createdAt: 1700000200, deliveryState: 'delivered', hasReply: true },
      { ...incoming, sequence: 2, targetConversationId: homeConvId, replyTo: outgoing.messageId, subject: '确认注册邮件', body: '工作邮箱十点收到确认信。', createdAt: 1700000201, deliveryState: 'delivered' },
      { ...outgoing, messageId: 'msg_dm_weekly', threadId: 'msg_dm_weekly', sequence: 3, subject: '核对周报', body: '周报草稿也需要确认。', createdAt: 1700000202, deliveryState: 'failed' },
      { ...outgoing, messageId: 'msg_dm_archived', threadId: 'msg_dm_archived', sequence: 4, subject: '已归档的话题', body: '请更新这件事的接收话题。', createdAt: 1700000203, deliveryState: 'needs_topic', targetConversationId: 'archived_target', bindingVersion: 1 },
    ]

    const homeConv = {
      id: homeConvId,
      title: '首席日常助理',
      preview: '今日重点与巡检结果已就绪',
      created_at: 1700000100,
      updated_at: 1700000200,
      revision: 2,
      bot_id: botId,
      agent_runtime: { kind: 'builtin' },
      provider_id: 'openai',
      model: 'gpt-5.4',
      messages: [
        {
          id: 'm1',
          role: 'assistant',
          content: '你好枳萌！早间数据抓取流已关联到待办看板，随时可以运行或查看。',
          timestamp: 1700000200,
        },
        { id: 'human_request', role: 'user', content: '问一下执行跟进专员。', timestamp: 1700000200 },
        { id: 'outbound', role: 'assistant', content: '我去问问。', timestamp: 1700000200, tool_calls: [{
          id: 'outbound_call', name: 'bot_send', source: 'native', status: 'completed',
          arguments: JSON.stringify({ action: 'send', purpose: 'question', to: peerId, subject: '确认注册邮件' }),
          structured_content: { messageId: outgoing.messageId, botDirectMessage: outgoing, toBotName: '执行跟进专员' },
        }] },
        { id: incoming.messageId, role: 'user', content: '工作邮箱十点收到确认信。', botDirectMessage: incoming, timestamp: 1700000201 },
        { id: 'summary', role: 'assistant', content: '确认信已到。', timestamp: 1700000202 },
      ],
    }

    const topicConv = {
      id: topicConvId,
      title: '专项周报子话题',
      preview: '周报汇总',
      created_at: 1700000150,
      updated_at: 1700000250,
      revision: 1,
      bot_id: botId,
      agent_runtime: { kind: 'builtin' },
      provider_id: 'openai',
      model: 'gpt-5.4',
      messages: [],
    }

    const conversations = new Map([
      [homeConv.id, homeConv],
      [topicConv.id, topicConv],
      ['peer_inbox', {
        ...topicConv, id: 'peer_inbox', bot_id: peerId, title: '接收新话题',
        messages: [{
          id: outgoing.messageId, role: 'user', content: '今天的注册邮件到了吗？',
          botDirectMessage: outgoing, timestamp: 1700000200,
        }, { id: 'peer_handled', role: 'assistant', content: '已在接收话题核对注册邮件。', timestamp: 1700000201 }],
      }],
    ])

    const botRecord = {
      id: botId,
      slug: 'daily-chief',
      name: '首席日常助理',
      avatar: { kind: 'mascot', id: 'sunbird' },
      color: '#fde68a',
      homeConversationId: homeConvId,
      runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
      inheritGlobalL1: true,
      paused: false,
      firstRun: false,
      templateId: 'daily_chief',
      tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
      itemsStaleDays: 7,
      itemsSeenEventId: 2,
      connector: null,
      sortOrder: 0,
      createdAt: 1700000100,
      updatedAt: 1700000200,
      homePath: '/Users/zmair/Library/Application Support/com.zmair.kivio/bots/daily-chief',
      soulSummary: '统筹日常待办与跨系统信息汇总',
      soulSignature: 'sig_s1',
      memorySignature: 'sig_m1',
      itemsLastEventId: 2,
      needsYouCount: 0,
      workingCount: 0,
      waitingCount: 1,
      unseenItemActivity: false,
    }

    const bot2Record = {
      id: 'bot_ops_2',
      slug: 'ops-specialist',
      name: '执行跟进专员',
      avatar: { kind: 'emoji', emoji: '🚀' },
      color: '#bbf7d0',
      homeConversationId: 'conv_bot_home_2',
      runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
      inheritGlobalL1: true,
      paused: false,
      firstRun: false,
      templateId: 'daily_chief',
      tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
      itemsStaleDays: 7,
      itemsSeenEventId: 0,
      connector: null,
      sortOrder: 1,
      createdAt: 1700000120,
      updatedAt: 1700000220,
      homePath: '/Users/zmair/Library/Application Support/com.zmair.kivio/bots/ops-specialist',
      soulSummary: '承接上游分析结论并推进落地',
      soulSignature: 'sig_s2',
      memorySignature: 'sig_m2',
      itemsLastEventId: 0,
      needsYouCount: 0,
      workingCount: 0,
      waitingCount: 0,
      unseenItemActivity: false,
    }

    const bot3Record = {
      ...bot2Record,
      id: 'bot_writer_3',
      slug: 'x-writer',
      name: 'X AI 笔杆',
      avatar: { kind: 'mascot', id: 'seahorse' },
      color: '#1d6bf0',
      homeConversationId: 'conv_bot_home_3',
      paused: true,
      sortOrder: 2,
    }

    const bot4Record = {
      ...bot2Record,
      id: 'bot_design_4',
      slug: 'visual-designer',
      name: '视觉设计师',
      avatar: {
        kind: 'image',
        dataUrl: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAYAAADED76LAAAAFElEQVQYV2NkYGD4z4AHMP7//x8AF6gH/e4nS2oAAAAASUVORK5CYII=',
      },
      color: '#6d48e5',
      homeConversationId: 'conv_bot_home_4',
      paused: false,
      sortOrder: 3,
    }

    topicConv.messages = [
      {
        id: 'topic_u1',
        role: 'user',
        content: '好了，我要去睡觉了，过几天我要查看一下成果。你这几天就搞这个事吧。',
        timestamp: 1700000300,
      },
      {
        id: 'topic_a1',
        role: 'assistant',
        content: '好，你去睡。这几天我自己推进，有实质性进展再短报你。',
        timestamp: 1700000301,
        tool_calls: [
          {
            id: 'tc_query_sched_list',
            name: 'schedule',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'list' }),
            structured_content: { tasks: [] },
          },
          {
            id: 'tc_query_bot_list',
            name: 'bot_send',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'list' }),
            structured_content: { bots: [] },
          },
          {
            id: 'tc_dm_writer',
            name: 'bot_send',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'send', purpose: 'handoff', to: 'bot_writer_3', subject: '晨间样帖' }),
            structured_content: {
              messageId: 'msg_dm_topic_writer',
              botDirectMessage: {
                messageId: 'msg_dm_topic_writer',
                threadId: 'msg_dm_topic_writer',
                senderBotId: botId,
                recipientBotId: 'bot_writer_3',
              },
            },
          },
          {
            id: 'tc_dm_design',
            name: 'bot_send',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'send', purpose: 'question', to: '@visual-designer', subject: '海报尺寸' }),
            structured_content: {
              botDirectMessage: { messageId: 'msg_dm_design', threadId: 'msg_dm_design', senderBotId: botId, recipientBotId: 'bot_design_4' },
              toBotName: '视觉设计师',
              purpose: 'question',
              targetConversationId: 'conv_bot_home_4',
            },
          },
          {
            id: 'tc_sched_create',
            name: 'schedule',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'create', name: 'Kivio 2000星推广跟进', prompt: '推进推广' }),
            structured_content: {
              created: { id: 'sched_topic_weekly', name: 'Kivio 2000星推广跟进', nextRunAt: '2026-12-06 10:00' },
            },
          },
        ],
        segments: [
          { id: 'seg_q1', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'tc_query_sched_list' },
          { id: 'seg_q2', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: 'tc_query_bot_list' },
          { id: 'seg_t1', kind: 'text', phase: 'plain', order: 2, text: '好，你去睡。这几天我自己推进，有实质性进展再短报你。' },
          { id: 'seg_dm_w', kind: 'tool', phase: 'tool_loop', order: 3, tool_call_id: 'tc_dm_writer' },
          { id: 'seg_dm_d', kind: 'tool', phase: 'tool_loop', order: 4, tool_call_id: 'tc_dm_design' },
          { id: 'seg_sc_c', kind: 'tool', phase: 'tool_loop', order: 5, tool_call_id: 'tc_sched_create' },
        ],
      },
      {
        id: 'msg_dm_topic_incoming',
        role: 'user',
        content: '[Bot 私聊]\n> 来自「执行跟进专员」 · 推广排期\n> 已同步排期表。',
        botDirectMessage: {
          messageId: 'msg_dm_topic_incoming',
          threadId: 'msg_dm_topic_writer',
          senderBotId: peerId,
          recipientBotId: botId,
        },
        timestamp: 1700000302,
      },
      {
        id: 'topic_u2',
        role: 'user',
        content: '现在就开工，先暂停旧任务再手动跑一次巡检。',
        timestamp: 1700000303,
      },
      {
        id: 'topic_a2',
        role: 'assistant',
        content: '推广小队和群已经建好，最新代码已拉到本地，正在干。',
        timestamp: 1700000304,
        tool_calls: [
          {
            id: 'tc_sched_pause',
            name: 'schedule',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'update', id: 'sched_topic_weekly', enabled: false }),
            structured_content: {
              updated: { id: 'sched_topic_weekly', name: 'Kivio 2000星推广跟进', enabled: false },
              previousEnabled: true,
            },
          },
          {
            id: 'tc_sched_resume',
            name: 'schedule',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'update', id: 'sched_topic_weekly', enabled: true }),
            structured_content: {
              updated: { id: 'sched_topic_weekly', name: 'Kivio 2000星推广跟进', enabled: true },
              previousEnabled: false,
            },
          },
          {
            id: 'tc_sched_run',
            name: 'schedule',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'run_now', id: 'sched_topic_weekly' }),
            structured_content: {
              run: { id: 'run_topic_manual_1', taskId: 'sched_topic_weekly', status: 'queued' },
              taskName: 'Kivio 2000星推广跟进',
            },
          },
          {
            id: 'tc_sched_delete',
            name: 'schedule',
            source: 'native',
            status: 'completed',
            arguments: JSON.stringify({ action: 'delete', id: 'sched_old_daily' }),
            structured_content: { deleted: 'sched_old_daily', taskName: '旧版晨报提醒' },
          },
          {
            id: 'tc_sched_running',
            name: 'schedule',
            source: 'native',
            status: 'running',
            arguments: JSON.stringify({ action: 'create', name: '晚间数据复盘', prompt: '复盘数据' }),
          },
          {
            id: 'tc_sched_failed',
            name: 'schedule',
            source: 'native',
            status: 'error',
            arguments: JSON.stringify({ action: 'create', name: '越权测试任务', prompt: '/compact' }),
            error: '提示词不能包含斜杠命令',
          },
        ],
        segments: [
          { id: 'seg_p', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'tc_sched_pause' },
          { id: 'seg_r', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: 'tc_sched_resume' },
          { id: 'seg_rn', kind: 'tool', phase: 'tool_loop', order: 2, tool_call_id: 'tc_sched_run' },
          { id: 'seg_del', kind: 'tool', phase: 'tool_loop', order: 3, tool_call_id: 'tc_sched_delete' },
          { id: 'seg_ing', kind: 'tool', phase: 'tool_loop', order: 4, tool_call_id: 'tc_sched_running' },
          { id: 'seg_err', kind: 'tool', phase: 'tool_loop', order: 5, tool_call_id: 'tc_sched_failed' },
          { id: 'seg_t2', kind: 'text', phase: 'plain', order: 6, text: '推广小队和群已经建好，最新代码已拉到本地，正在干。' },
        ],
      },
    ]

    let scheduledLiveRuns = []
    window.__setScheduledLiveRuns = (runs) => {
      scheduledLiveRuns = runs
    }

    const botItems = [
      {
        uid: 'item_wait_auto_1',
        number: 1,
        ownerBotId: botId,
        conversationId: homeConvId,
        title: '等待早间情报自动化产出',
        description: '自动化跑完后唤醒本员工生成亮色晨报',
        doneMeans: '确认情报无遗漏并发送摘要',
        status: 'waiting',
        waitSummary: '等待「早间情报抓取工作流」执行完成',
        version: 1,
        lastEventId: 2,
        lastActivityAt: 1700000300,
        createdAt: 1700000250,
        updatedAt: 1700000300,
        links: [
          {
            kind: 'automation',
            ref: 'auto_brief_1',
            label: '早间情报抓取工作流',
            addedEventId: 2,
          },
        ],
      },
    ]

    const automations = new Map([
      [
        'auto_brief_1',
        {
          schemaVersion: 1,
          id: 'auto_brief_1',
          name: '早间情报抓取工作流',
          enabled: true,
          viewport: { x: 80, y: 80, zoom: 0.95 },
          createdAt: '2026-12-04T08:00:00Z',
          updatedAt: '2026-12-05T01:00:00Z',
          lastRunStatus: 'success',
          lastRunAt: '2026-12-05T01:30:00Z',
          nodes: [
            {
              id: 'n_trig',
              type: 'trigger.schedule',
              position: { x: 80, y: 120 },
              data: {
                label: '定时间隔触发',
                schedule: { kind: 'interval', hour: 9, minute: 0, intervalMinutes: 15 },
              },
            },
            {
              id: 'n_agent',
              type: 'action.agent',
              position: { x: 420, y: 120 },
              data: { label: '汇总情报步骤' },
            },
            {
              id: 'n_rt',
              type: 'agent.runtime',
              position: { x: 260, y: 360 },
              data: {
                label: 'Kivio Agent',
                agent: { prompt: '', runtimeKind: 'builtin', toolIds: [], skillIds: [] },
              },
            },
            {
              id: 'n_ctx',
              type: 'agent.context',
              position: { x: 476, y: 360 },
              data: {
                label: '提示词',
                agent: { prompt: '整理今日重点并同步到事项看板：{{output}}' },
              },
            },
            {
              id: 'n_tool',
              type: 'agent.tool',
              position: { x: 692, y: 360 },
              data: {
                label: '工具权限',
                agent: { prompt: '', toolIds: [] },
              },
            },
            {
              id: 'n_notify',
              type: 'action.notify',
              position: { x: 800, y: 120 },
              data: { label: '桌面通知', notify: { body: '{{output}}' } },
            },
          ],
          edges: [
            { id: 'e1', source: 'n_trig', target: 'n_agent' },
            { id: 'e2', source: 'n_agent', target: 'n_notify' },
            { id: 'er', source: 'n_rt', target: 'n_agent', sourceHandle: 'slot', targetHandle: 'runtime' },
            { id: 'ec', source: 'n_ctx', target: 'n_agent', sourceHandle: 'slot', targetHandle: 'context' },
            { id: 'et', source: 'n_tool', target: 'n_agent', sourceHandle: 'slot', targetHandle: 'tool' },
          ],
        },
      ],
      [
        'auto_err_2',
        {
          schemaVersion: 1,
          id: 'auto_err_2',
          name: '接口健康检查流',
          enabled: false,
          viewport: { x: 0, y: 0, zoom: 1 },
          createdAt: '2026-12-04T08:00:00Z',
          updatedAt: '2026-12-04T20:00:00Z',
          lastRunStatus: 'error',
          lastRunAt: '2026-12-04T20:05:00Z',
          nodes: [{ id: 't1', type: 'trigger.manual', position: { x: 80, y: 120 }, data: { label: '手动触发' } }],
          edges: [],
        },
      ],
    ])

    const computeBotIds = (auto) => {
      const ids = []
      for (const n of auto.nodes || []) {
        if (n.data?.disabled) continue
        if (n.type === 'action.bot' && n.data?.bot?.botId) {
          const bid = n.data.bot.botId
          if (bid && !ids.includes(bid)) ids.push(bid)
        } else if ((n.type === 'agent.runtime' || n.type === 'action.agent') && n.data?.agent?.runtimeKind === 'bot') {
          const bid = n.data.agent.botId
          if (bid && !ids.includes(bid)) ids.push(bid)
        }
      }
      return ids
    }

    const computeTriggerDetail = (auto) => {
      const trig = (auto.nodes || []).find((n) => n.type.startsWith('trigger.') && !n.data?.disabled)
        || (auto.nodes || []).find((n) => n.type.startsWith('trigger.'))
      if (!trig) return null
      if (trig.type === 'trigger.schedule' && trig.data?.schedule) {
        const s = trig.data.schedule
        if (s.kind === 'interval') return `interval:${s.intervalMinutes ?? 60}`
        return `${s.kind ?? 'daily'}:${String(s.hour ?? 9).padStart(2, '0')}:${String(s.minute ?? 0).padStart(2, '0')}`
      }
      if (trig.type === 'trigger.hotkey') return trig.data?.hotkey?.accelerator || null
      return null
    }

    const toMeta = (auto) => ({
      id: auto.id,
      name: auto.name,
      enabled: auto.enabled,
      triggerType: auto.nodes.find((n) => n.type.startsWith('trigger.'))?.type || null,
      triggerDetail: computeTriggerDetail(auto),
      botIds: computeBotIds(auto),
      updatedAt: auto.updatedAt,
      lastRunStatus: auto.lastRunStatus ?? null,
      lastRunAt: auto.lastRunAt ?? null,
    })

    window.__TAURI_INTERNALS__ = {
      metadata: {
        currentWindow: { label: 'chat' },
        currentWebview: { label: 'chat', windowLabel: 'chat' },
      },
      transformCallback(callback) {
        const id = callbacks.size + 1
        callbacks.set(id, callback)
        return id
      },
      async invoke(command, args = {}) {
        if (command === 'plugin:event|listen') {
          const list = eventListeners.get(args.event) || []
          list.push(args.handler)
          eventListeners.set(args.event, list)
          return args.handler
        }
        if (command === 'plugin:event|unlisten') return null

        switch (command) {
          case 'get_settings':
            return {
              settingsLanguage: 'zh',
              onboardingStatus: 'completed',
              autoCheckUpdate: false,
              theme: { mode: 'light' },
              chat: { userDisplayName: '枳萌', userAvatar: '' },
              providers: [
                {
                  id: 'openai',
                  name: 'OpenAI',
                  enabled: true,
                  apiFormat: 'openai',
                  baseUrl: 'https://api.openai.com/v1',
                  availableModels: ['gpt-5.4'],
                  enabledModels: ['gpt-5.4'],
                },
              ],
              defaultModels: { chat: { providerId: 'openai', model: 'gpt-5.4' } },
              chatTools: {
                onDemand: true,
                approvalPolicy: 'on-request',
                nativeTools: { webSearch: true, automation: true, workingDirectory: '/Users/zmair/ZM database/Kivio' },
                mcpServers: [],
                disabledSkills: [],
              },
            }
          case 'chat_sidebar_conversations':
          case 'chat_get_conversations':
            if (args?.botId === peerId) return { success: true, conversations: [
              { id: 'peer_inbox', title: '接收新话题', bot_id: peerId, archived: false },
            ] }
            return {
              success: true,
              conversations: [...conversations.values()].map((c) => ({
                id: c.id,
                title: c.title,
                preview: c.preview,
                created_at: c.created_at,
                updated_at: c.updated_at,
                message_count: c.messages.length,
                bot_id: c.bot_id ?? null,
              })),
              delegatedParents: {},
            }
          case 'chat_get_projects':
            return { success: true, projects: [] }
          case 'chat_get_sets':
            return { success: true, sets: [] }
          case 'chat_get_assistants':
            return { success: true, assistants: [] }
          case 'chat_get_conversation_pins':
            return { success: true, pins: {} }
          case 'chat_take_external_sends':
            return { success: true, requests: [], pendingLeased: false }
          case 'chat_list_popouts':
          case 'chat_list_background_tasks':
          case 'chat_pending_delegation_parents':
          case 'chat_dsh_custom_presets':
            return []
          case 'scheduled_task_runs':
            return []
          case 'scheduled_task_webhook_status':
            return { active: false, url: null, method: 'POST' }
          case 'scheduled_tasks_snapshot':
            return {
              tasks: [
                {
                  id: 'sched_topic_weekly',
                  conversationId: topicConvId,
                  name: '子话题每周五复盘',
                  prompt: '输出本周复盘',
                  schedule: { kind: 'daily', hour: 18, minute: 0 },
                  enabled: true,
                  status: 'active',
                  nextRunAt: 1800000000,
                  lastRunAt: null,
                  lastRunStatus: null,
                  lastError: null,
                  runCount: 0,
                  source: 'user',
                  createdAt: 1700000100,
                  updatedAt: 1700000100,
                },
              ],
              liveRuns: structuredClone(scheduledLiveRuns),
            }
          case 'chat_detect_external_agents':
            return {
              success: true,
              agents: [
                {
                  id: 'codex',
                  name: 'Codex',
                  available: true,
                  disabled: false,
                  capabilities: { steering: 'native', account: 'native' },
                },
              ],
            }
          case 'chat_detect_external_agent_models':
            return { models: [{ id: 'gpt-5.4-codex', label: 'GPT-5.4 Codex' }], currentModel: 'gpt-5.4-codex' }
          case 'chat_mcp_list_tools':
            return {
              tools: [
                { id: 'native__write_file', name: 'write', source: 'native', readOnly: false },
                { id: 'native__run_command', name: 'bash', source: 'native', readOnly: false },
              ],
            }
          case 'chat_tool_indicator_snapshot':
          case 'chat_get_tool_indicator':
            return {
              enabledTools: ['read', 'write', 'bash'],
              mcpServers: [],
              webSearchEnabled: true,
              providerApiFormats: { openai: 'openai' },
              providerOAuthTypes: {},
              providerBaseUrls: { openai: 'https://api.openai.com/v1' },
              enabledToolCount: 3,
              toolDiscoveryPending: false,
              toolsDisabledReason: '',
              toolsRequested: true,
              approvalPolicy: 'on-request',
              disabledSkillIds: [],
            }
          case 'chat_skills_list':
          case 'chat_session_skills':
            return { success: true, skills: [{ id: 'daily-briefing', name: 'daily-briefing', description: '亮色晨报模板' }] }
          case 'chat_get_conversation_window': {
            const conv = conversations.get(args.id || args.conversationId)
            return {
              success: true,
              conversation: conv,
              history_start: 0,
              history_source: 'memory',
              history_total: conv.messages.length,
              history_turn_count: 1,
              history_directory: { turns: [], totalTurns: 1 },
              read_ms: 0.1,
              prepare_ms: 0.1,
            }
          }
          case 'chat_get_conversation':
            return { success: true, conversation: conversations.get(args.id || args.conversationId) }
          case 'chat_get_context_stats':
            return { success: true, contextState: { usedTokens: 320, maxTokens: 128000 } }
          case 'chat_sync_state':
          case 'chat_sync_protocol':
          case 'chat_sync_conversation':
            return { protocolVersion: 1, conversationRevision: 2, missingRunIds: [], runs: [] }
          case 'chat_subscribe_protocol':
          case 'remember_chat_last_route':
            return null
          case 'chat_imported_history_stale':
            return false
          case 'dock_resolve_cwd':
            return '/Users/zmair/Library/Application Support/com.zmair.kivio/bots/daily-chief'
          case 'dock_fs_list':
            return { entries: [], hasMore: false }

          // ===== Bots IPC =====
          case 'bots_get_snapshot':
            return {
              bots: [
                structuredClone(botRecord),
                structuredClone(bot2Record),
                structuredClone(bot3Record),
                structuredClone(bot4Record),
              ],
            }
          case 'bot_dm_receiving_topics':
            return args.botId === peerId ? [
              { id: 'peer_home', title: '执行跟进专员', isHome: true },
              { id: 'peer_inbox', title: '接收新话题', isHome: false },
            ] : []
          case 'bot_dm_contacts':
            return [{ botId: peerId, name: '执行跟进专员' }]
          case 'bot_dm_rebind': {
            const row = emails.find(m => m.messageId === args.messageId && m.senderBotId === args.botId)
            if (row?.deliveryState !== 'needs_topic' || row.bindingVersion !== args.bindingVersion || args.conversationId !== 'peer_inbox') {
              throw new Error('Invalid receiving topic or binding version')
            }
            row.targetConversationId = args.conversationId
            row.bindingVersion++
            row.deliveryState = 'pending'
            return null
          }
          case 'bot_dm_retry': {
            const row = emails.find(m => m.messageId === args.messageId && m.senderBotId === args.botId)
            if (!row || row.deliveryState !== 'failed') throw new Error('No failed message for this sender')
            row.deliveryState = 'delivered'
            return null
          }
          case 'bot_dm_page': {
            const rows = args.limit === 1 ? emails.filter(m => m.messageId === args.messageId)
              : emails.filter(m => !args.threadId || m.threadId === args.threadId)
            return { messages: rows, hasEarlier: false, hasLater: false }
          }
          case 'bots_list_templates':
            return []
          case 'bots_list_items':
            return structuredClone(botItems)
          case 'bots_get_item_detail':
            return { item: structuredClone(botItems[0]), events: [] }
          case 'bots_mark_items_seen': {
            window.__markedItemsSeen = (window.__markedItemsSeen || []).concat([args])
            for (const rec of [botRecord, bot2Record, bot3Record, bot4Record]) {
              if (rec.id === args.botId) {
                rec.unseenItemActivity = false
                if (args.seenEventId) rec.itemsSeenEventId = args.seenEventId
              }
            }
            return { success: true }
          }

          // ===== Automation IPC =====
          case 'automation_list':
            return [...automations.values()].map(toMeta)
          case 'automation_get':
            return structuredClone(automations.get(args.id))
          case 'automation_save': {
            const incoming = structuredClone(args.automation)
            const prev = automations.get(incoming.id)
            incoming.updatedAt = new Date().toISOString()
            incoming.lastRunStatus = prev?.lastRunStatus ?? null
            incoming.lastRunAt = prev?.lastRunAt ?? null
            automations.set(incoming.id, incoming)
            emitEvent('automation-changed', { kind: 'saved', id: incoming.id, updatedAt: incoming.updatedAt })
            return structuredClone(incoming)
          }
          case 'automation_validate':
            return []
          case 'automation_active_run':
            return null
          case 'automation_runs_list':
          case 'automation_runs':
            return []
          case 'automation_run': {
            const target = automations.get(args.id)
            if (target) {
              target.lastRunStatus = 'running'
              target.lastRunAt = new Date().toISOString()
            }
            emitEvent('automation-run', { kind: 'run_started', automationId: args.id, runId: 'run_live_1' })
            // Finish asynchronously via `automation-run` ONLY (no `automation-changed`!) to test Bug 2 fix!
            setTimeout(() => {
              if (target) {
                target.lastRunStatus = 'success'
                target.lastRunAt = new Date().toISOString()
              }
              emitEvent('automation-run', {
                kind: 'run_finished',
                automationId: args.id,
                runId: 'run_live_1',
                status: 'success',
              })
            }, 250)
            return { runId: 'run_live_1' }
          }
          default:
            return null
        }
      },
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
})

test('Bot chat receipts open the exact original message and preserve the main chat draft', async ({ page }, testInfo) => {
  await page.goto('/scripts/fixtures/chat-bots.html#chat/automations')
  await page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first().click()
  const editor = page.locator('.ProseMirror[contenteditable=true]').first()
  await editor.fill('请顺便查一下明天的安排')
  const privateChat = page.getByRole('region', { name: '首席日常助理 ⇄ 执行跟进专员' })
  for (const [direction, text] of [['已发消息给', '今天的注册邮件到了吗？'], ['消息来自', '工作邮箱十点收到确认信。']]) {
    const receipt = page.getByRole('button', { name: new RegExp(direction + '.*执行跟进专员') })
    await receipt.scrollIntoViewIfNeeded()
    const viewport = page.locator('.chat-scroll-viewport').first()
    const before = await viewport.evaluate(node => node.scrollTop)
    const route = page.url()
    await receipt.click()
    expect(page.url()).toBe(route)
    await expect(page.getByRole('dialog')).toHaveCount(0)
    await expect(page.getByRole('heading', { name: '首席日常助理 ⇄ 执行跟进专员' })).toBeVisible()
    expect(await editor.evaluate(node => Boolean(node.closest('[inert]')))).toBe(true)
    await expect(page.getByRole('region', { name: 'Bots' })).toBeVisible()
    expect(await privateChat.evaluate(node => Boolean(node.closest('.chat-main-pane')))).toBe(true)
    await expect(privateChat.locator('article[aria-current=true]')).toContainText(text)
    await expect(privateChat.getByRole('button', { name: '查看全部往来' })).toHaveCount(0)
    for (const [body, outgoing] of [['今天的注册邮件到了吗？', true], ['工作邮箱十点收到确认信。', false]]) {
      const row = privateChat.getByRole('article').filter({ hasText: body })
      const bounds = await row.evaluate(node => {
        const bubble = node.querySelector('.kv-bot-direct-bubble').getBoundingClientRect()
        const avatar = node.querySelector('.kv-bot-direct-avatar').getBoundingClientRect()
        const name = node.querySelector('.kv-bot-direct-meta > span').getBoundingClientRect()
        const { left, width } = node.getBoundingClientRect()
        return {
          bubbleLeft: bubble.left, bubbleRight: bubble.right, avatarLeft: avatar.left, avatarRight: avatar.right, middle: left + width / 2,
          avatarCenterY: avatar.top + avatar.height / 2, nameTop: name.top, nameBottom: name.bottom,
        }
      })
      expect(bounds.avatarCenterY).toBeGreaterThanOrEqual(bounds.nameTop)
      expect(bounds.avatarCenterY).toBeLessThanOrEqual(bounds.nameBottom)
      if (outgoing) {
        expect(bounds.avatarLeft).toBeGreaterThan(bounds.bubbleRight)
        expect(bounds.avatarLeft).toBeGreaterThan(bounds.middle)
      } else {
        expect(bounds.avatarRight).toBeLessThan(bounds.bubbleLeft)
        expect(bounds.avatarRight).toBeLessThan(bounds.middle)
      }
    }
    if (direction === '已发消息给') await page.screenshot({ path: testInfo.outputPath('bot-direct-history.png') })
    await expect(privateChat.getByText('周报草稿也需要确认。')).toBeVisible()
    const weekly = privateChat.getByRole('article').filter({ hasText: '周报草稿也需要确认。' })
    if (direction === '已发消息给') await weekly.getByRole('button', { name: '重试', exact: true }).click()
    await expect(weekly.getByRole('button', { name: '重试', exact: true })).toHaveCount(0)
    await expect(weekly).toContainText('已送达')
    if (direction === '已发消息给') await privateChat.getByRole('button', { name: '关闭聊天' }).click()
    else await page.keyboard.press('Escape')
    await expect(editor).toHaveText('请顺便查一下明天的安排')
    await expect(receipt).toBeFocused()
    await expect.poll(() => viewport.evaluate(node => node.scrollTop)).toBe(before)
    await page.setViewportSize({ width: 1041, height: 450 })
  }
  await page.getByRole('button', { name: /消息来自.*执行跟进专员/ }).click()
  await page.getByRole('region', { name: 'Bots' }).getByText('执行跟进专员').first().click()
  await expect(privateChat).toHaveCount(0)
  await page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first().click()
  await expect(editor).toHaveText('请顺便查一下明天的安排')
  await expect(privateChat).toHaveCount(0)

  await page.getByRole('button', { name: /已发消息给.*执行跟进专员/ }).click()
  await privateChat.getByRole('button', { name: '打开接收话题' }).click()
  await expect(privateChat).toHaveCount(0)
  await expect(page.getByText('已在接收话题核对注册邮件。')).toBeVisible()
})

test('Bots sharing the same mascot get distinct, consistent avatars in private chat', async ({ page }, testInfo) => {
  await page.goto('/scripts/fixtures/chat-bots.html#chat/automations')
  await page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first().click()
  await page.getByRole('button', { name: /消息来自.*执行跟进专员/ }).click()

  // Reproduce the legacy pastel and current blue that render identically.
  await page.evaluate(async () => {
    const { bots } = await window.__TAURI_INTERNALS__.invoke('bots_get_snapshot')
    for (const [index, bot] of bots.slice(0, 2).entries()) {
      bot.avatar = { kind: 'mascot', id: 'seahorse' }
      bot.color = index ? '#1d6bf0' : '#bae6fd'
    }
    window.__emitTauriEvent('bots-changed', { bots: bots.reverse() })
  })
  const heading = page.getByRole('heading', { name: '首席日常助理 ⇄ 执行跟进专员' })
  const bodies = heading.locator('.kv-bot-momo-rig > path:first-child')
  await expect(bodies).toHaveCount(2)
  const privateChat = page.getByRole('region', { name: '首席日常助理 ⇄ 执行跟进专员' })
  const shapes = await bodies.evaluateAll(paths => paths.map(path => path.getAttribute('d')))
  expect(shapes[0]).not.toBe(shapes[1])
  for (const [index, text] of ['今天的注册邮件到了吗？', '工作邮箱十点收到确认信。'].entries()) {
    const row = privateChat.getByRole('article').filter({ hasText: text })
    await expect(row.locator('.kv-bot-momo-rig > path:first-child')).toHaveAttribute('d', shapes[index])
  }
  await page.screenshot({ path: testInfo.outputPath('distinct-bot-avatars.png') })
})

test('An archived receiving topic can be replaced from the original private message', async ({ page }) => {
  await page.goto('/scripts/fixtures/chat-bots.html#chat/automations')
  await page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first().click()

  // Open RightDock Chats panel and enter All exchanges from the private chat contact entry
  await page.locator('[data-bot-titlebar-pill]').click()
  await page.getByRole('button', { name: '聊天', exact: true }).click()
  await page.locator('.chat-dock-shell').getByRole('button', { name: '执行跟进专员', exact: true }).click()

  const privateChat = page.getByRole('region', { name: '首席日常助理 ⇄ 执行跟进专员' })
  const row = privateChat.getByRole('article').filter({ hasText: '请更新这件事的接收话题。' })
  await expect(row).toContainText('接收话题已失效')

  // Verify narrow viewport responsiveness (no horizontal overflow) and Select menu positioning and Escape in the chat pane
  await page.setViewportSize({ width: 480, height: 620 })
  await row.getByRole('button', { name: '选择接收话题' }).click()
  const topicTrigger = row.getByRole('button', { name: '接收话题', exact: true })
  await expect(topicTrigger).toBeFocused()
  await topicTrigger.click()

  const listbox = page.getByRole('listbox')
  await expect(listbox).toBeVisible()
  const geometry = await page.evaluate(() => {
    const dlg = document.querySelector('.kv-bot-direct-chat')
    const scroller = dlg?.querySelector('.kv-bot-direct-transcript')
    const menu = document.querySelector('[role="listbox"]')
    const mr = menu.getBoundingClientRect()
    return {
      menuWidth: mr.width,
      insideWindow: mr.left >= 0 && mr.right <= innerWidth + 1 && mr.top >= 0 && mr.bottom <= innerHeight + 1,
      noOverflow: dlg.scrollWidth <= dlg.clientWidth && scroller.scrollWidth <= scroller.clientWidth,
    }
  })
  expect(geometry.insideWindow).toBe(true)
  expect(geometry.noOverflow).toBe(true)
  expect(geometry.menuWidth).toBeGreaterThanOrEqual(200)

  // First Escape closes only the Select menu and keeps the chat open with focus on the trigger
  await page.keyboard.press('Escape')
  await expect(listbox).toHaveCount(0)
  await expect(privateChat).toBeVisible()
  await expect(topicTrigger).toBeFocused()

  await topicTrigger.click()
  await page.getByRole('option', { name: '接收新话题' }).click()
  await row.getByRole('button', { name: '重新投递' }).click()
  await expect(row).toContainText('等待投递')
  await expect(row.getByRole('button', { name: '重新投递' })).toHaveCount(0)
})

test('Bot & Automation live browser E2E: list status badges, run-finished recovery, canvas Bot runtime slot, and RightDock integration', async ({ page }, testInfo) => {

  // 1. 打开「任务 → 自动化」列表：验证「上次成功」与「上次失败」徽标真实渲染（修复 Bug 1）
  await page.goto('/scripts/fixtures/chat-bots.html#chat/automations')
  await expect(page.getByText('早间情报抓取工作流')).toBeVisible()
  await expect(page.getByText('每隔 15 分钟')).toBeVisible()
  await expect(page.getByText('接口健康检查流')).toBeVisible()
  await expect(page.getByText('上次成功')).toBeVisible()
  await expect(page.getByText('上次失败')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('01-automation-list-badges.png') })

  // 2. 点击「接口健康检查流」的「立即运行」：验证先进入「运行中」，250ms 后仅靠 `automation-run` 事件自动恢复为「上次成功」（修复 Bug 2）
  const errRow = page.locator('.kv-task-card', { hasText: '接口健康检查流' })
  await errRow.getByRole('button', { name: '立即运行' }).click()
  await expect(errRow.getByText('上次成功')).toBeVisible({ timeout: 5000 })
  await expect(errRow.getByRole('button', { name: '立即运行' })).toBeEnabled()

  // 3. 进入画布编辑器：验证定时间隔支持 1 分钟、Runtime 插槽可绑定「首席日常助理」Bot、Tool 插槽感知父运行环境
  await page.locator('.kv-task-card-main', { hasText: '早间情报抓取工作流' }).click()
  await expect(page.locator('.kv-automation-node', { hasText: '汇总情报步骤' })).toBeVisible({ timeout: 15000 })

  // 3a. 检查定时间隔节点允许 1 分钟（不跳回 5 分钟）
  await page.locator('.kv-automation-node', { hasText: '定时间隔触发' }).click()
  const intervalInput = page.locator('.kv-automation-inspector input[type="number"]')
  await intervalInput.fill('1')
  await expect(intervalInput).toHaveValue('1')

  // 3b. 点击 Runtime 插槽节点，选择数字员工「首席日常助理」
  await page.locator('.kv-automation-node', { hasText: 'Kivio Agent' }).click()
  const botChip = page.getByRole('radio', { name: /首席日常助理/ })
  await expect(botChip).toBeVisible()
  await botChip.click()
  await expect(botChip).toHaveAttribute('aria-checked', 'true')
  await expect(page.getByText(/以数字员工「首席日常助理」的身份在其家目录无头运行/)).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('02-automation-editor-bot-runtime.png') })

  // 3c. 点击 Tool 插槽节点：验证显示 Bot 默认已挂载 bot_items / bot_memory_forget / bot_send 的说明
  await page.locator('.kv-automation-node', { hasText: '工具权限' }).click()
  await expect(page.getByText(/事项看板（bot_items）/)).toBeVisible()

  // 3d. 切回 Runtime 插槽测试选择外部 CLI（Codex），再点 Tool 插槽：验证隐藏无效复选框并提示 CLI 自管工具（修复 Bug 4a）
  await page.locator('.kv-automation-node', { hasText: '首席日常助理' }).click()
  await page.getByRole('radio', { name: /Codex/ }).click()
  await page.locator('.kv-automation-node', { hasText: '工具权限' }).click()
  await expect(page.locator('.kv-automation-inspector input[type="checkbox"]')).toHaveCount(0)

  // 恢复选择「首席日常助理」并等待 400ms 防抖保存完成
  await page.locator('.kv-automation-node', { hasText: 'Codex' }).click()
  await page.getByRole('radio', { name: /首席日常助理/ }).click()
  await page.waitForTimeout(550)

  // 4. 导航至该 Bot 的主对话，打开右侧栏「主页」（BotItemsPanel）：验证「定时与自动化」同时展示子话题定时任务 + 自动化，以及事项的自动化链接跳转
  await expect(page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first()).toBeVisible()
  await page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first().click()
  if (!(await page.getByText('等待早间情报自动化产出').isVisible())) {
    await page.locator('[data-bot-titlebar-pill]').click()
  }
  await expect(page.getByText('等待早间情报自动化产出')).toBeVisible()

  const schedAutoSection = page.getByRole('button', { name: /定时与自动化/ })
  await expect(schedAutoSection).toBeVisible()
  await expect(schedAutoSection).toContainText('2')
  await schedAutoSection.click()
  await expect(page.getByText('子话题每周五复盘')).toBeVisible()
  await expect(page.getByRole('button', { name: '早间情报抓取工作流 已启用' })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('03-bot-rightdock-schedules-and-automations.png') })

  // 展开事项并点击 `automation` 关联胶囊 -> 直接跳转到画布 `#chat/automations/auto_brief_1`
  await page.getByText('等待早间情报自动化产出').click()
  await page.getByRole('button', { name: '早间情报抓取工作流', exact: true }).click()
  await expect(page).toHaveURL(/#chat\/automations\/auto_brief_1$/)

  // 5. 返回自动化列表，新建一条「双数字员工接力流程」：验证独立 `action.bot` 节点、头像渲染、单面板接力/移交切换、热键录制与画布撤销重做！
  await page.getByRole('button', { name: '返回' }).click()
  await expect(page.getByText('每隔 1 分钟')).toBeVisible()
  await page.getByRole('button', { name: '手动创建' }).click()

  // 5a. 选择「热键」触发器并测试录制控件
  await page.locator('.kv-automation-empty-trigger', { hasText: '热键' }).click()
  await page.getByRole('button', { name: '录制' }).click()
  await page.keyboard.press('Control+Shift+B')
  await expect(page.locator('.kv-hotkey')).toBeVisible()

  // 5b. 点击触发器节点右侧 `+`（快速追加）-> 选择「数字员工」(#1 自动绑定第一位员工「首席日常助理」)
  await page.locator('.kv-automation-node-plus').first().click()
  await page.locator('.kv-automation-picker-item', { hasText: '数字员工' }).click()
  await expect(page.locator('.kv-automation-node.is-bot', { hasText: '首席日常助理' })).toBeVisible()
  await page.locator('.kv-automation-inspector textarea').fill('先搜集重点数据并形成结构化初稿。')

  // 5c. 再点顶栏「添加节点」-> 选择「数字员工」(#2 自动选择第二位员工「执行跟进专员」并自动填入 {{output}} 交接提示词！)
  await page.getByText('添加节点').click()
  await page.locator('.kv-automation-picker-item', { hasText: '数字员工' }).click()
  await expect(page.locator('.kv-automation-node.is-bot', { hasText: '执行跟进专员' })).toBeVisible()
  await page.getByRole('radio', { name: '移交到对话跟进' }).click()
  await expect(page.locator('.kv-automation-node.is-bot', { hasText: '移交对话' })).toBeVisible()

  // 5d. 修改流程名称并截图浅色主题下的双 Bot 串联画布
  await page.locator('.kv-automation-title-input').fill('晨间调研交接流水线')
  await page.getByRole('button', { name: '适应画布' }).click()
  await page.waitForTimeout(300)
  await page.screenshot({ path: testInfo.outputPath('04-bot-relay-canvas-light.png') })

  // 5e. 测试底栏「撤销」与「重做」按钮
  await page.getByRole('button', { name: /撤销/ }).click()
  await page.getByRole('button', { name: /重做/ }).click()
  await expect(page.locator('.kv-automation-node.is-bot', { hasText: '执行跟进专员' })).toBeVisible()

  // 5f. 返回列表，验证新流程行直接展示两位参与数字员工（首席日常助理、执行跟进专员）与热键触发详情
  await page.getByRole('button', { name: '返回' }).click()
  const relayRow = page.locator('.kv-task-card', { hasText: '晨间调研交接流水线' })
  await expect(relayRow).toBeVisible()
  await expect(relayRow.getByText('首席日常助理')).toBeVisible()
  await expect(relayRow.getByText('执行跟进专员')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('05-automation-list-bot-pills.png') })
})

test('Centered timeline notices verify exact column centering, Bot avatar identities, and scheduled task states', async ({ page }, testInfo) => {
  await page.goto('/scripts/fixtures/chat-bots.html#chat/automations')
  await page.getByRole('region', { name: 'Bots' }).getByText('首席日常助理').first().click()

  // Switch to the topic conversation via RightDock -> 聊天 -> 专项周报子话题
  await page.locator('[data-bot-titlebar-pill]').click()
  await page.getByRole('button', { name: '聊天', exact: true }).click()
  await page.locator('.chat-dock-shell').getByText('专项周报子话题').click()
  // Close RightDock so main chat column occupies full center stage
  await page.getByRole('button', { name: /^(面板|关闭面板)$/, expanded: true }).click()

  const dmWriterBtn = page.getByRole('button', { name: '已发消息给 X AI 笔杆' })
  const designBtn = page.getByRole('button', { name: '已发消息给 视觉设计师' })
  const incomingOpsBtn = page.getByRole('button', { name: '消息来自 执行跟进专员' })
  const createdSchedBtn = page.getByRole('button', { name: '已创建定时任务 Kivio 2000星推广跟进' })
  const pausedSchedBtn = page.getByRole('button', { name: '已暂停定时任务 Kivio 2000星推广跟进' })
  const resumedSchedBtn = page.getByRole('button', { name: '已恢复定时任务 Kivio 2000星推广跟进' })
  const runReqSchedBtn = page.getByRole('button', { name: '已请求运行定时任务 Kivio 2000星推广跟进' })
  const runningSchedStatus = page.getByRole('status', { name: '正在创建定时任务 晚间数据复盘' })
  const failedSchedBtn = page.getByRole('button', { name: '创建定时任务失败 越权测试任务' })

  await expect(dmWriterBtn).toBeVisible()
  await expect(designBtn).toBeVisible()
  await expect(incomingOpsBtn).toBeVisible()
  await expect(createdSchedBtn).toBeVisible()
  await expect(pausedSchedBtn).toBeVisible()
  await expect(resumedSchedBtn).toBeVisible()
  await expect(runReqSchedBtn).toBeVisible()
  await expect(page.getByText('已删除定时任务')).toBeVisible()
  await expect(page.getByText('旧版晨报提醒')).toBeVisible()
  await expect(runningSchedStatus).toBeVisible()
  await expect(failedSchedBtn).toBeVisible()
  await expect(page.getByText('提示词不能包含斜杠命令')).toBeVisible()

  // Pure queries (schedule list, bot_send list) must NOT produce timeline notices; normal notices have no '已送达' clutter
  await expect(page.locator('.kv-timeline-notice')).toHaveCount(10)
  await expect(page.locator('.chat-message-list').getByText('已送达')).toHaveCount(0)

  // Verify real browser geometry (horizontal centering across .chat-reading-content & vertical chronological order) + avatar identities
  const inspection = await page.evaluate(() => {
    const readingCol = document.querySelector('.chat-message-list .chat-reading-content')
    const colRect = readingCol.getBoundingClientRect()
    const colCenterX = colRect.left + colRect.width / 2

    const pills = [...document.querySelectorAll('.kv-timeline-notice .kv-timeline-notice-pill')]
    const pillOffsets = pills.map((pill) => {
      const r = pill.getBoundingClientRect()
      return {
        text: pill.textContent.trim(),
        deltaX: Math.abs(r.left + r.width / 2 - colCenterX),
        top: r.top,
        bottom: r.bottom,
      }
    })

    // Avatar 1: paused mascot Bot (X AI 笔杆) -> real colored SVG (#1d6bf0), NOT greyscale!
    const writerMomo = [...document.querySelectorAll('[data-timeline-notice="bot-outgoing"] .kv-bot-avatar-momo')][0]
    const writerFilter = writerMomo ? getComputedStyle(writerMomo).filter : 'missing'
    const writerBodyFill = writerMomo?.querySelector('.kv-bot-momo-rig > path')?.getAttribute('fill')

    // Avatar 2: emoji Bot (执行跟进专员 -> 🚀)
    const incomingEmoji = document.querySelector('[data-timeline-notice="bot-incoming"] .kv-bot-avatar-tile')?.textContent?.trim()

    // Avatar 3: custom uploaded image Bot (视觉设计师 -> <img>)
    const designImg = document.querySelector('[data-timeline-notice="bot-outgoing"] .kv-bot-avatar-tile img')
    const designImgRect = designImg ? designImg.getBoundingClientRect() : null

    // Chronological vertical order check
    const findRect = (substr) => {
      const walker = document.createTreeWalker(document.querySelector('.chat-message-list'), NodeFilter.SHOW_TEXT)
      while (walker.nextNode()) {
        if (walker.currentNode.nodeValue?.includes(substr)) {
          return walker.currentNode.parentElement.getBoundingClientRect()
        }
      }
      return null
    }
    const rA1Text = findRect('好，你去睡。这几天我自己推进')
    const rWriter = pillOffsets.find((p) => p.text.includes('X AI 笔杆'))
    const rCreated = pillOffsets.find((p) => p.text.includes('已创建定时任务'))
    const rIncoming = pillOffsets.find((p) => p.text.includes('消息来自'))
    const rU2Text = findRect('现在就开工，先暂停旧任务')
    const rPaused = pillOffsets.find((p) => p.text.includes('已暂停定时任务'))
    const rA2Text = findRect('推广小队和群已经建好')

    return {
      colWidth: colRect.width,
      pillOffsets,
      writerFilter,
      writerBodyFill,
      incomingEmoji,
      designImgSize: designImgRect ? { w: designImgRect.width, h: designImgRect.height } : null,
      ordered:
        rA1Text.bottom <= rWriter.top + 2 &&
        rWriter.bottom <= rCreated.top + 2 &&
        rCreated.bottom <= rIncoming.top + 2 &&
        rIncoming.bottom <= rU2Text.top + 2 &&
        rU2Text.bottom <= rPaused.top + 2 &&
        rPaused.bottom <= rA2Text.top + 2,
    }
  })

  expect(inspection.colWidth).toBeGreaterThan(400)
  for (const item of inspection.pillOffsets) {
    expect(item.deltaX, `Pill "${item.text}" should be centered across the chat column`).toBeLessThanOrEqual(2)
  }
  expect(inspection.writerFilter).toBe('none')
  expect(inspection.writerBodyFill).toBe('#1d6bf0')
  expect(inspection.incomingEmoji).toBe('🚀')
  expect(inspection.designImgSize?.w).toBeGreaterThanOrEqual(15)
  expect(inspection.designImgSize?.h).toBeGreaterThanOrEqual(15)
  expect(inspection.ordered).toBe(true)

  await page.screenshot({ path: testInfo.outputPath('06-centered-timeline-notices-light.png') })

  // Verify live scheduled task run_now state progression via scheduled-tasks-changed IPC events
  await page.evaluate(() => {
    const liveRun = {
      id: 'run_topic_manual_1',
      taskId: 'sched_topic_weekly',
      trigger: 'manual',
      scheduledAt: null,
      status: 'running',
      conversationId: 'conv_bot_topic_2',
      error: null,
      createdAt: 1700000310,
      startedAt: 1700000311,
      finishedAt: null,
    }
    window.__setScheduledLiveRuns([liveRun])
    window.__emitTauriEvent('scheduled-tasks-changed', { taskId: 'sched_topic_weekly', run: liveRun })
  })
  await expect(page.getByRole('status', { name: '正在运行定时任务 Kivio 2000星推广跟进' })).toBeVisible()

  await page.evaluate(() => {
    window.__setScheduledLiveRuns([])
    window.__emitTauriEvent('scheduled-tasks-changed', {
      taskId: 'sched_topic_weekly',
      run: {
        id: 'run_topic_manual_1',
        taskId: 'sched_topic_weekly',
        trigger: 'manual',
        scheduledAt: null,
        status: 'succeeded',
        conversationId: 'conv_bot_topic_2',
        error: null,
        createdAt: 1700000310,
        startedAt: 1700000311,
        finishedAt: 1700000315,
      },
    })
  })
  await expect(page.getByRole('button', { name: '已运行定时任务 Kivio 2000星推广跟进' })).toBeVisible()

  // Clicking a confirmed schedule notice navigates to its detail page (#chat/schedules/sched_topic_weekly)
  await createdSchedBtn.click()
  await expect(page).toHaveURL(/#chat\/schedules\/sched_topic_weekly$/)
})

test('Sidebar Bots trailing status slots share one vertical center axis and clear unread blue dot on click', async ({ page }, testInfo) => {
  await page.addInitScript(() => {
    window.__extraConvs = [
      { id: 'conv_sched_home', title: '模型库巡检', preview: '', created_at: 1700000100, updated_at: 1700000200, revision: 1, bot_id: 'bot_sched', messages: [] },
      { id: 'conv_work_home', title: '日常全能助理', preview: '', created_at: 1700000100, updated_at: 1700000200, revision: 1, bot_id: 'bot_work', messages: [] },
      { id: 'conv_xiaod_home', title: '小D', preview: '已完成日报汇总', created_at: 1700000100, updated_at: 1700000200, revision: 1, bot_id: 'bot_xiaod', messages: [{ id: 'xd_1', role: 'assistant', content: '你好枳萌，已完成日报汇总。', timestamp: 1700000200 }] },
    ]
    const origInvoke = window.__TAURI_INTERNALS__.invoke
    window.__TAURI_INTERNALS__.invoke = async function (command, args = {}) {
      if (command === 'chat_get_conversation_window' || command === 'chat_get_conversation') {
        const hit = window.__extraConvs.find((c) => c.id === (args.id || args.conversationId))
        if (hit) {
          return {
            success: true,
            conversation: hit,
            history_start: 0,
            history_source: 'memory',
            history_total: hit.messages.length,
            history_turn_count: 1,
            history_directory: { turns: [], totalTurns: 1 },
            read_ms: 0.1,
            prepare_ms: 0.1,
          }
        }
      }
      if (command === 'scheduled_tasks_snapshot') {
        const res = await origInvoke.call(this, command, args)
        res.tasks.push({
          id: 'sched_inspector_daily',
          conversationId: 'conv_sched_home',
          name: '每日模型库巡检',
          prompt: '巡检模型库',
          schedule: { kind: 'daily', hour: 9, minute: 0 },
          enabled: true,
          status: 'active',
          nextRunAt: 1800000000,
          lastRunAt: null,
          lastRunStatus: null,
          lastError: null,
          runCount: 0,
          source: 'user',
          createdAt: 1700000100,
          updatedAt: 1700000100,
        })
        return res
      }
      return origInvoke.call(this, command, args)
    }
  })

  await page.goto('/scripts/fixtures/chat-bots.html#chat')
  const botsSection = page.getByRole('region', { name: 'Bots' })
  await expect(botsSection).toBeVisible()

  await page.evaluate(() => {
    const base = {
      runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
      inheritGlobalL1: true,
      paused: false,
      firstRun: false,
      templateId: null,
      tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
      itemsStaleDays: 5,
      itemsSeenEventId: 0,
      connector: null,
      createdAt: 1700000100,
      updatedAt: 1700000200,
      homePath: '/tmp/bots',
      soulSummary: '数字员工',
      soulSignature: 's1',
      memorySignature: 'm1',
      itemsLastEventId: 0,
      needsYouCount: 0,
      workingCount: 0,
      waitingCount: 0,
      unseenItemActivity: false,
    }
    window.__emitTauriEvent('bots-changed', {
      bots: [
        { ...base, id: 'bot_sched', slug: 'inspector', name: '模型库巡检', avatar: { kind: 'mascot', id: 'sunbird' }, color: '#e07b18', homeConversationId: 'conv_sched_home', sortOrder: 0 },
        { ...base, id: 'bot_work', slug: 'daily', name: '日常全能助理', avatar: { kind: 'mascot', id: 'seahorse' }, color: '#1d6bf0', homeConversationId: 'conv_work_home', workingCount: 3, sortOrder: 1 },
        { ...base, id: 'bot_xiaod', slug: 'xiaod', name: '小D', avatar: { kind: 'mascot', id: 'otter' }, color: '#1d8f65', homeConversationId: 'conv_xiaod_home', itemsLastEventId: 8, unseenItemActivity: true, sortOrder: 2 },
      ],
    })
  })

  await expect(botsSection.getByLabel('有新进展或回复')).toBeVisible()

  const alignment = await botsSection.evaluate((section) => {
    const centerX = (el) => {
      const r = el.getBoundingClientRect()
      return r.left + r.width / 2
    }
    const plusBtn = section.querySelector('button[aria-label="新建 Bot"]')
    const metas = [...section.querySelectorAll('.kv-bot-row-meta')]
    const clockSvg = metas[0]?.querySelector('svg')
    const countPill = metas[1]?.querySelector('.kv-bot-count-pill')
    const unreadDot = metas[2]?.querySelector('[aria-label="有新进展或回复"]')
    return {
      plusX: centerX(plusBtn),
      clockX: centerX(clockSvg),
      pillX: centerX(countPill),
      dotX: centerX(unreadDot),
    }
  })

  expect(Math.abs(alignment.clockX - alignment.plusX)).toBeLessThanOrEqual(0.5)
  expect(Math.abs(alignment.pillX - alignment.plusX)).toBeLessThanOrEqual(0.5)
  expect(Math.abs(alignment.dotX - alignment.plusX)).toBeLessThanOrEqual(0.5)

  const screenshotPath = testInfo.outputPath('sidebar-bots-aligned.png')
  await botsSection.screenshot({ path: screenshotPath })

  // Clicking `小D` opens its Home Chat, calls `bots_mark_items_seen`, and keeps the blue dot gone after switching away!
  await botsSection.getByRole('button', { name: '小D' }).click()
  await expect(botsSection.getByLabel('有新进展或回复')).toHaveCount(0)

  await botsSection.getByRole('button', { name: '日常全能助理' }).click()
  await expect(botsSection.getByLabel('有新进展或回复')).toHaveCount(0)

  const marked = await page.evaluate(() => window.__markedItemsSeen || [])
  expect(marked).toContainEqual({ botId: 'bot_xiaod', seenEventId: 8 })

  // Verify all Bot rows keep a uniform 32px height across normal and double-click rename states (0px jump)
  const beforeRename = await botsSection.evaluate((section) => {
    const rows = [...section.querySelectorAll('.kv-bot-sidebar-row')]
    const xiaodRow = rows[2]
    const avatar = xiaodRow.querySelector('svg')
    return {
      heights: rows.map((r) => r.getBoundingClientRect().height),
      avatarTop: avatar.getBoundingClientRect().top,
    }
  })
  expect(beforeRename.heights).toEqual([32, 32, 32])

  await botsSection.getByRole('button', { name: '小D' }).dblclick()
  await expect(botsSection.locator('input[type="text"]')).toBeVisible()

  const duringRename = await botsSection.evaluate((section) => {
    const rows = [...section.querySelectorAll('.kv-bot-sidebar-row')]
    const xiaodRow = rows[2]
    const avatar = xiaodRow.querySelector('svg')
    return {
      heights: rows.map((r) => r.getBoundingClientRect().height),
      avatarTop: avatar.getBoundingClientRect().top,
    }
  })
  expect(duringRename.heights).toEqual([32, 32, 32])
  expect(Math.abs(duringRename.avatarTop - beforeRename.avatarTop)).toBeLessThanOrEqual(0.5)
})
