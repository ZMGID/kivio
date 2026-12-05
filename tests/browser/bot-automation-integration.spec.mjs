import { expect, test } from '@playwright/test'

test('Bot & Automation live browser E2E: list status badges, run-finished recovery, canvas Bot runtime slot, and RightDock integration', async ({
  page,
}, testInfo) => {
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
              liveRuns: [],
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
            return { bots: [structuredClone(botRecord), structuredClone(bot2Record)] }
          case 'bots_list_templates':
            return []
          case 'bots_list_items':
            return structuredClone(botItems)
          case 'bots_get_item_detail':
            return { item: structuredClone(botItems[0]), events: [] }
          case 'bots_mark_items_seen':
            return { success: true }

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
    await page.getByTitle('打开事项看板').click()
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
