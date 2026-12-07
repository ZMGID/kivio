import { expect, test } from '@playwright/test'

test('full Bot lifecycle in real browser: create from template, kickoff folding, Needs You wakeup, Soul/Memory CAS & Undo, and Settings', async ({
  page,
}, testInfo) => {
  await page.emulateMedia({ colorScheme: 'light', reducedMotion: 'reduce' })
  await page.setViewportSize({ width: 1360, height: 880 })

  await page.addInitScript(() => {
    localStorage.clear()
    localStorage.setItem('kivio-theme-mode', 'light')

    const callbacks = new Map()
    const eventListeners = new Map()
    const invokeCalls = []
    window.__botTestCalls = invokeCalls

    const emitEvent = (eventName, payload) => {
      const ids = eventListeners.get(eventName) || []
      for (const id of ids) {
        const fn = callbacks.get(id)
        if (fn) fn({ event: eventName, id, payload })
      }
    }

    const ordinaryConv = {
      id: 'conv_ordinary_weather',
      title: '今天查北京天气',
      preview: '北京今日晴，最高 18°C',
      created_at: 1700000000,
      updated_at: 1700000100,
      message_count: 2,
      revision: 1,
      bot_id: null,
      messages: [
        { id: 'm_w1', role: 'user', content: '查一下今天北京天气', timestamp: 1700000000 },
        { id: 'm_w2', role: 'assistant', content: '北京今日晴朗，气温 8~18°C。', timestamp: 1700000010 },
      ],
    }

    const conversations = new Map([[ordinaryConv.id, ordinaryConv]])
    const bots = []
    const runtimeGate = new Promise(resolve => { window.__releaseRuntimeUpdates = resolve })
    const itemsByBot = new Map()
    const docsByBot = new Map()
    const historyByBot = new Map()

    const templates = [
      {
        id: 'daily_chief',
        category: 'daily',
        name: '首席日常助理',
        line: '统筹日程、待办事项与跨天跟进',
        purpose: '统筹你的日常优先事项、跨天待办与信息简报，能自己动手查资料做表，也能派子任务并盯到闭环。',
        watches: '每日待办、跨天卡点与信息汇总',
        does: '拆解事项、跟进进度、生成亮色信息看板',
        reports: '结构化一页结论卡与下一步建议',
        firstChat: '先用一句话确认你平时最常让我接手哪类日常事务，再立刻接下第一件小事。',
        mascot: 'sunbird',
        color: '#fde68a',
        examples: [
          '早上好枳萌！昨天挂起的 2 项跟进已有结论，今天最值得优先拍板的是周报分发范围。',
        ],
        skills: [
          { id: 'daily-briefing', name: 'daily-briefing', line: '输出清爽亮色晨报与行动项卡片' },
        ],
        schedules: [
          {
            id: 'morning_brief',
            name: '每日晨间梳理',
            whenLabel: '每天 09:00',
            whatLabel: '汇总未完结事项并生成今日重点',
            schedule: { kind: 'daily', hour: 9, minute: 0 },
            prompt: '请梳理今日待办与挂起事项。',
          },
        ],
      },
      {
        id: 'code_steward',
        category: 'coding',
        name: '研发项目管家',
        line: '跨项目代码巡检、Worktree 派工与验收',
        purpose: '管理代码仓库研发事项，自动派独立 worktree 子代理改动并验收测试。',
        watches: '构建状态与代码改动验收',
        does: '拆解研发任务、委派子代理并汇总变更',
        reports: '简洁可点击文件链接的工程报告',
        firstChat: '询问主力仓库与验证命令偏好。',
        mascot: 'owl',
        color: '#ddd6fe',
        examples: ['已在独立 worktree 完成重构并通过全部测试。'],
        skills: [],
        schedules: [],
      },
    ]

    const buildSnapshot = () => ({
      bots: bots.map((b) => {
        const list = itemsByBot.get(b.id) || []
        return {
          ...b,
          soulSignature: docsByBot.get(`${b.id}:SOUL.md`)?.signature || '',
          memorySignature: docsByBot.get(`${b.id}:MEMORY.md`)?.signature || '',
          itemsLastEventId: list.reduce((m, i) => Math.max(m, i.lastEventId || 0), 0),
          needsYouCount: list.filter((i) => i.status === 'needs_you').length,
          workingCount: list.filter((i) => i.status === 'working').length,
          waitingCount: list.filter((i) => i.status === 'waiting').length,
        }
      }),
    })

    window.__pushNeedsYouItem = (botId) => {
      const item = {
        uid: 'item_uid_101',
        number: 1,
        ownerBotId: botId,
        conversationId: bots.find((b) => b.id === botId)?.homeConversationId || 'conv_bot_home_1',
        title: '确认周报分发范围与图表形式',
        description: '本周运营数据已用 Python 汇总完毕，准备发布看板。',
        doneMeans: '确认受众范围并完成发送',
        status: 'needs_you',
        question: {
          comment: '数据已核对无误，请拍板本次发送范围：',
          asks: [
            {
              id: 'audience',
              question: '本次周报同步给谁？',
              options: ['仅核心组', '全员同步（含亮色 HTML 看板）'],
              recommended: '仅核心组',
            },
          ],
        },
        version: 1,
        lastEventId: 2,
        lastActivityAt: 1700000500,
        createdAt: 1700000400,
        updatedAt: 1700000500,
        links: [],
      }
      itemsByBot.set(botId, [item])
      emitEvent('bots-changed', buildSnapshot())
    }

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
        invokeCalls.push({ command, args })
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
                  models: ['gpt-5.4'],
                },
              ],
              defaultModels: { chat: { providerId: 'openai', model: 'gpt-5.4' } },
              chatTools: {
                onDemand: true,
                approvalPolicy: 'on-request',
                nativeTools: { webSearch: true, workingDirectory: '/Users/zmair/ZM database/Kivio' },
                mcpServers: [],
                disabledSkills: [],
              },
            }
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
            return []
          case 'scheduled_tasks_snapshot':
            return { tasks: [], activeRuns: [] }
          case 'chat_detect_external_agents':
            return { success: true, agents: [
              {
                id: 'codex',
                name: 'Codex',
                available: true,
                disabled: false,
                capabilities: { steering: 'native', account: 'native' },
                sandboxOptions: [
                  { id: 'plan', label: '计划 (只读)' },
                  { id: 'workspace-write', label: '编辑' },
                ],
              },
              {
                id: 'claude',
                name: 'Claude Code',
                available: true,
                disabled: false,
                capabilities: { steering: 'none', account: 'none' },
              },
            ] }
          case 'chat_detect_external_agent_models':
            return {
              source: 'probed',
              models: [
                { id: 'gpt-5.4', label: 'GPT-5.4' },
                { id: 'gpt-5.4-mini', label: 'GPT-5.4 Mini' },
              ],
              reasoningOptions: [],
              currentModel: 'gpt-5.4',
            }
          case 'chat_dsh_custom_presets':
            return []
          case 'chat_tool_indicator_snapshot':
          case 'chat_get_tool_indicator':
            return {
              enabledTools: ['read', 'write', 'bash', 'html_render'],
              mcpServers: [],
              webSearchEnabled: true,
              providerApiFormats: { openai: 'openai' },
              providerOAuthTypes: {},
              providerBaseUrls: { openai: 'https://api.openai.com/v1' },
              enabledToolCount: 4,
              toolDiscoveryPending: false,
              toolsDisabledReason: '',
              toolsRequested: true,
              approvalPolicy: 'on-request',
              disabledSkillIds: [],
            }
          case 'chat_skills_list':
          case 'chat_session_skills':
            return { success: true, skills: [] }
          case 'chat_get_conversation_window': {
            const conv = conversations.get(args.id || args.conversationId)
            if (!conv) throw new Error('Conversation not found')
            return {
              success: true,
              conversation: conv,
              history_start: 0,
              history_source: 'memory',
              history_total: conv.messages.length,
              history_turn_count: 1,
              history_directory: { turns: [], totalTurns: 1 },
              read_ms: 0.2,
              prepare_ms: 0.1,
            }
          }
          case 'chat_get_conversation': {
            const conv = conversations.get(args.id || args.conversationId)
            if (!conv) throw new Error('Conversation not found')
            return {
              success: true,
              conversation: conv,
            }
          }
          case 'chat_get_context_stats':
            return {
              success: true,
              contextState: { usedTokens: 420, maxTokens: 128000 },
            }
          case 'chat_sync_protocol':
          case 'chat_sync_conversation':
            return {
              protocolVersion: 1,
              conversationRevision: 2,
              missingRunIds: [],
              runs: [],
            }
          case 'chat_subscribe_protocol':
            return null
          case 'chat_imported_history_stale':
            return false
          case 'chat_measure_conversation_context':
            return { usedTokens: 420, maxTokens: 128000 }
          case 'dock_resolve_cwd': {
            const conv = conversations.get(args.conversationId)
            if (conv?.bot_id) return `/Users/zmair/Library/Application Support/com.zmair.kivio/bots/daily-chief`
            return '/Users/zmair/ZM database/Kivio'
          }
          case 'dock_fs_list':
            return { entries: [], hasMore: false }
          case 'remember_chat_last_route':
            return null

          // ===== Bots IPC =====
          case 'bots_get_snapshot':
            return buildSnapshot()
          case 'bots_list_templates':
            return templates
          case 'bots_create': {
            const { input } = args
            const botId = 'bot_chief_1'
            const homeId = 'conv_bot_home_1'
            const homeConv = {
              id: homeId,
              title: input.name,
              preview: '你好枳萌！我是你的首席日常助理…',
              created_at: 1700000200,
              updated_at: 1700000210,
              revision: 2,
              bot_id: botId,
              agent_runtime: input.runtime?.agentRuntime || { kind: 'builtin' },
              provider_id: 'openai',
              model: 'gpt-5.4',
              messages: [
                {
                  id: 'm_kickoff',
                  role: 'user',
                  content: '[Kivio Bot: first-run setup]\nBot 刚创建完成，请用简短自然的一句话打招呼。',
                  timestamp: 1700000200,
                },
                {
                  id: 'm_greet',
                  role: 'assistant',
                  content:
                    '你好枳萌！我是你的**首席日常助理**，日常资料搜集、Python 统计和亮色 HTML 看板我都可以直接上手，跨项目大活也会帮你派子任务盯紧闭环。\n\n平时你最常希望我先接手哪一类日常事务？',
                  timestamp: 1700000205,
                },
              ],
            }
            conversations.set(homeId, homeConv)
            const newBot = {
              id: botId,
              slug: 'daily-chief',
              name: input.name,
              avatar: input.avatar || { kind: 'mascot', id: 'sunbird' },
              color: input.color || '#fde68a',
              homeConversationId: homeId,
              runtime: input.runtime || { followDefault: true, agentRuntime: { kind: 'builtin' } },
              inheritGlobalL1: input.inheritGlobalL1 ?? true,
              paused: false,
              firstRun: true,
              templateId: input.templateId ?? null,
              tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
              itemsStaleDays: 7,
              itemsSeenEventId: 0,
              connector: null,
              sortOrder: 0,
              createdAt: 1700000200,
              updatedAt: 1700000210,
              homePath: '/Users/zmair/Library/Application Support/com.zmair.kivio/bots/daily-chief',
              soulSummary: '统筹你的日常优先事项、跨天待办与信息简报',
              unseenItemActivity: false,
            }
            bots.unshift(newBot)
            docsByBot.set(`${botId}:SOUL.md`, {
              content: `# ${input.name}\n\n${input.purpose || ''}\n`,
              signature: 'sig_soul_1',
              lineCount: 4,
            })
            docsByBot.set(`${botId}:MEMORY.md`, {
              content: '- 永远使用清爽亮色主题展示看板\n- 2026-12-01 整理过月度复盘模板\n',
              signature: 'sig_mem_1',
              lineCount: 2,
            })
            historyByBot.set(botId, [
              {
                id: 'hist_demo_1',
                botId,
                actorKind: 'tidy_up',
                added: [{ line: '- 永远使用清爽亮色主题展示看板' }],
                removed: [{ line: '- 2026-10-01 过期临时会议提醒' }],
                undoable: true,
                createdAt: 1700000300,
              },
            ])
            emitEvent('bots-changed', buildSnapshot())
            emitEvent('chat-conversations-changed', null)
            return {
              bot: buildSnapshot().bots[0],
              homeConversation: homeConv,
            }
          }
          case 'bots_list_items':
            return structuredClone(itemsByBot.get(args.botId) || [])
          case 'bots_get_item_detail': {
            const list = itemsByBot.get(args.botId) || []
            const item = list.find((i) => i.number === args.number) || list[0]
            return {
              item: structuredClone(item),
              events: [
                {
                  id: 3,
                  itemUid: item?.uid || 'item_uid_101',
                  actor: { kind: 'owner', name: '你' },
                  kind: 'commented',
                  data: { resolvedLines: ['本次周报同步给谁？ -> 全员同步（含亮色 HTML 看板）'] },
                  createdAt: 1700000560,
                },
                {
                  id: 2,
                  itemUid: item?.uid || 'item_uid_101',
                  actor: { kind: 'bot', name: '首席日常助理' },
                  kind: 'status',
                  data: { from: 'planned', to: 'working' },
                  createdAt: 1700000520,
                },
                {
                  id: 1,
                  itemUid: item?.uid || 'item_uid_101',
                  actor: { kind: 'bot', name: '首席日常助理' },
                  kind: 'made',
                  data: { status: 'planned' },
                  createdAt: 1700000400,
                },
              ],
            }
          }
          case 'bots_mark_items_seen':
            return { success: true }
          case 'bots_answer_needs_you': {
            const list = itemsByBot.get(args.botId) || []
            const target = list.find((i) => i.number === args.number)
            if (target) {
              target.status = 'working'
              target.question = null
              target.version += 1
            }
            emitEvent('bots-changed', structuredClone(buildSnapshot()))
            return structuredClone(target)
          }
          case 'bots_read_home_doc':
            return structuredClone(docsByBot.get(`${args.botId}:${args.fileName}`))
          case 'bots_write_home_doc': {
            const key = `${args.botId}:${args.fileName}`
            const current = docsByBot.get(key)
            if (args.expectedSignature && current && current.signature !== args.expectedSignature) {
              throw new Error('disk_conflict: signature mismatch')
            }
            const next = {
              content: args.content,
              signature: `sig_updated_${Date.now()}`,
              lineCount: args.content.split('\n').length,
            }
            docsByBot.set(key, next)
            emitEvent('bots-changed', structuredClone(buildSnapshot()))
            return structuredClone(next)
          }
          case 'bots_list_memory_history':
            return structuredClone(historyByBot.get(args.botId) || [])
          case 'bots_undo_memory_change': {
            const list = historyByBot.get(args.botId) || []
            const hit = list.find((h) => h.id === args.historyId)
            if (hit) hit.undoneBy = 'hist_undo_1'
            return structuredClone(docsByBot.get(`${args.botId}:MEMORY.md`))
          }
          case 'bots_update': {
            if (args.patch.runtime) await runtimeGate
            const target = bots.find((b) => b.id === args.botId)
            if (target) Object.assign(target, args.patch)
            emitEvent('bots-changed', structuredClone(buildSnapshot()))
            return structuredClone(buildSnapshot().bots.find((b) => b.id === args.botId))
          }
          default:
            return null
        }
      },
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })

  await page.goto('/scripts/fixtures/chat-bots.html#chat')

  // 1. 验证侧栏一级 Bots 分区展示（三小动物空态卡片），且普通「最近」包含日常对话
  const botsSection = page.getByRole('region', { name: 'Bots' })
  await expect(botsSection).toBeVisible()
  await expect(botsSection.getByText('创建第一位数字员工')).toBeVisible()
  await expect(page.getByText('今天查北京天气')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('00-bot-sidebar-empty.png') })

  // 2. 点击「新建 Bot」打开弹窗 -> 预览空白灵感卡 -> 打开「模板」选择「首席日常助理」
  await botsSection.getByRole('button', { name: '新建 Bot' }).click()
  const createDialog = page.getByRole('dialog', { name: '新建 bot' })
  await expect(createDialog).toBeVisible()
  await expect(createDialog.getByPlaceholder('给它起个名字…')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('00b-new-bot-blank.png') })

  await createDialog.getByRole('button', { name: '模板' }).click()
  const tplDialog = page.getByRole('dialog', { name: 'Bot 模板库' })
  await expect(tplDialog).toBeVisible()
  await tplDialog.getByRole('button', { name: '日常与效率' }).click()
  await expect(tplDialog.getByText('默认关闭', { exact: true })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('01-bot-templates-modal.png') })

  await tplDialog.getByRole('button', { name: '使用此模板…' }).click()
  await expect(createDialog.getByLabel('Bot 名称')).toHaveValue('首席日常助理')
  await expect(createDialog.getByText('daily-briefing')).toBeVisible()
  await expect(createDialog.getByText('预置 1 项定时任务（默认关闭）')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('02-new-bot-modal.png') })

  // 3. 提交创建 -> 自动跳入主对话，验证已回复的首轮引导消息折叠为「已完成初始建档引导」，且不污染「最近」列表
  await createDialog.getByRole('button', { name: '智能体' }).click()
  await page.getByRole('radio', { name: 'Codex' }).click()
  await page.getByRole('button', { name: '权限' }).click()
  await page.getByRole('menuitemradio', { name: /编辑/ }).click()
  await page.getByRole('button', { name: 'GPT-5.4', exact: true }).click()
  await createDialog.getByRole('button', { name: /创建/ }).click()
  await expect(page.getByRole('status').filter({ hasText: '已完成初始建档引导' })).toBeVisible()
  await expect(page.getByText('[Kivio Bot: first-run setup]')).toHaveCount(0)
  await expect(page.getByText(/平时你最常希望我先接手哪一类日常事务/)).toBeVisible()

  // 验证侧栏 Bot 行支持右键打开操作菜单（含事项看板、重命名等），且 Bot 对话隐藏不支持的「换模型回答」
  await expect(page.getByRole('button', { name: '换模型回答' })).toHaveCount(0)
  await botsSection.getByText('首席日常助理').first().click({ button: 'right' })
  const ctxMenu = page.getByRole('menu')
  await expect(ctxMenu.getByRole('menuitem', { name: '事项看板' })).toBeVisible()
  await expect(ctxMenu.getByRole('menuitem', { name: '重命名' })).toBeVisible()
  await page.keyboard.press('Escape')

  // 验证普通「最近」分区绝不混入「首席日常助理」对话（严格互斥隔离）
  const recentSection = page.locator('section.group\\/conversations')
  await expect(recentSection.getByText('今天查北京天气')).toBeVisible()
  await expect(recentSection.getByText('首席日常助理')).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath('03-bot-home-kickoff.png') })

  // 3b. 打开右侧面板验证顶部四枚固定胶囊（主页 / 记忆 / 聊天 / 文件）、身份栏与「还没有事项」空态
  const titlebarItemsBtn = page.getByTitle('打开事项看板')
  await titlebarItemsBtn.click()
  await page.mouse.move(12, 12)
  await expect(page.getByText('还没有事项')).toBeVisible()
  await expect(page.getByText('定时与自动化', { exact: true })).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('03c-bot-home-panel-empty.png') })

  // 4. 推送 Needs You 事项 -> 验证侧栏与顶栏同时亮起琥珀色「1」徽标，且侧栏折叠态仍透出琥珀色头像胶囊条 -> 拍板唤醒
  await page.evaluate(() => window.__pushNeedsYouItem('bot_chief_1'))
  await expect(botsSection.getByTitle('有事项等待你拍板')).toHaveText('1')
  const botsToggleBtn = botsSection.getByRole('button', { name: 'Bots', exact: true })
  await botsToggleBtn.click()
  await page.screenshot({ path: testInfo.outputPath('03b-bot-sidebar-collapsed.png') })
  await botsToggleBtn.click()
  await expect(titlebarItemsBtn).toContainText('1')

  await expect(page.getByText('确认周报分发范围与图表形式')).toBeVisible()
  const fullSyncOption = page.getByRole('button', { name: /全员同步（含亮色 HTML 看板）/ })
  await fullSyncOption.click()
  await expect(fullSyncOption).toHaveClass(/border-amber-500/)
  // 单选项支持再次点击取消选中，再重新选中
  await fullSyncOption.click()
  await expect(fullSyncOption).not.toHaveClass(/border-amber-500/)
  await fullSyncOption.click()
  await expect(fullSyncOption).toHaveClass(/border-amber-500/)
  await page.getByPlaceholder('补充说明或直接输入指令…').fill('顺便附上上周对比曲线')
  await page.screenshot({ path: testInfo.outputPath('04-bot-items-needs-you.png') })

  await page.getByRole('button', { name: '提交拍板并唤醒' }).click()
  // 拍板后状态流转为「进行中」，待拍板徽标清零；展开事项查看串联动态时间线
  await expect(page.getByText('进行中')).toBeVisible()
  await expect(botsSection.getByTitle('有事项等待你拍板')).toHaveCount(0)
  await page.getByText('确认周报分发范围与图表形式').click()
  await expect(page.getByText('动态记录')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('04b-bot-item-timeline.png') })

  // 5. 切到「记忆」标签 -> CAS 保存 SOUL.md -> 预览 MEMORY 容量条与单行快速追加 -> 查看变更历史并执行「一键撤销」
  const dock = page.locator('.chat-dock-shell')
  // 工具栏在 Windows/Linux 布局下会 portal 到标题栏带，不在 .chat-dock-shell 内，故按页签条定位。
  const dockTabs = page.locator('.chat-dock-shell, .chat-titlebar-dock-tools')
  await dockTabs.getByRole('button', { name: '记忆', exact: true }).click()
  const soulTextarea = dock.locator('textarea').first()
  await expect(soulTextarea).toHaveValue(/首席日常助理/)
  await soulTextarea.fill('# 首席日常助理\n\n统筹日常优先事项、周报与亮色看板交付。\n')
  await dock.getByRole('button', { name: '保存' }).click()
  await expect(dock.getByText('已保存')).toBeVisible()

  await dock.getByRole('button', { name: '记忆 MEMORY', exact: true }).click()
  const quickInput = dock.getByPlaceholder('+ 快速记住一条新偏好或事实，按 Enter 追加…')
  await expect(quickInput).toBeVisible()
  await quickInput.fill('偏好结构化一页结论卡')
  await quickInput.press('Enter')
  await expect(dock.locator('textarea').first()).toHaveValue(/偏好结构化一页结论卡/)
  await page.screenshot({ path: testInfo.outputPath('05a-bot-memory-editor.png') })

  await dock.getByRole('button', { name: '变更历史', exact: true }).click()
  await expect(dock.getByText('夜间整理 (Tidy-Up)')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('05-bot-memory-history.png') })
  await dock.getByRole('button', { name: '一键撤销' }).click()
  await expect(dock.getByText('已撤销', { exact: true })).toBeVisible()

  // 6. 从主页进入 Bot 设置，验证大脑、记忆与外部渠道配置。
  await dockTabs.getByRole('button', { name: '主页', exact: true }).click()
  await dock.getByRole('button', { name: 'Bot 设置', exact: true }).click()
  await expect(dock.getByRole('button', { name: '复制路径' })).toBeVisible()
  await expect(dock.getByText('继承全局个人偏好（L1 只读）')).toBeVisible()
  await expect(dock.getByText('夜间无工具记忆整理（Tidy-Up）')).toBeVisible()
  await expect(dock.getByText('外部渠道连接器（单槽位）')).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('06-bot-settings.png') })

  const runtimeTrigger = dock.getByRole('button', { name: '代理', exact: true })
  await expect(runtimeTrigger).toHaveText(/Codex.*编辑/)
  await runtimeTrigger.click()
  const runtime = page.getByRole('dialog', { name: '代理', exact: true })
  await runtime.getByRole('button', { name: '权限' }).click()
  await page.getByRole('menuitemradio', { name: /计划 \(只读\)/ }).click()
  await runtime.getByRole('button', { name: 'GPT-5.4 Mini' }).click()
  const writtenModes = () => page.evaluate(() => window.__botTestCalls
    .filter(call => call.command === 'bots_update' && call.args.patch.runtime)
    .map(call => call.args.patch.runtime.agentRuntime.externalSandbox))
  expect(await writtenModes()).toEqual(['plan'])
  await page.evaluate(() => window.__releaseRuntimeUpdates())
  await expect.poll(writtenModes).toEqual(['plan', 'plan'])
  await expect(runtimeTrigger).toHaveText(/GPT-5.4 Mini.*计划/)

  // 校验关键 IPC 载荷完整性
  const calls = await page.evaluate(() => window.__botTestCalls)
  const createCall = calls.find((c) => c.command === 'bots_create')
  expect(createCall.args.input).toMatchObject({
    name: '首席日常助理',
    templateId: 'daily_chief',
    selectedSkills: ['daily-briefing'],
    includeSchedules: true,
    inheritGlobalL1: true,
  })
  const answerCall = calls.find((c) => c.command === 'bots_answer_needs_you')
  expect(answerCall.args).toMatchObject({
    botId: 'bot_chief_1',
    number: 1,
    expectedVersion: 1,
    answers: { audience: '全员同步（含亮色 HTML 看板）' },
    note: '顺便附上上周对比曲线',
  })
  expect(answerCall.args.requestId).toMatch(/^ny_item_uid_101_v1_/)
})
