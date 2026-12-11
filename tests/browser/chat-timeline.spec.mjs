import { expect, test } from '@playwright/test'

const fixture = '/scripts/fixtures/chat-timeline.html'
const viewport = '.chat-scroll-viewport'

test('shows Grok subagents during a live chat reply', async ({ page }) => {
  await page.clock.setFixedTime(new Date('2026-11-30T08:00:00Z'))
  await open(page)
  const input = { provider: 'grok', description: 'Review project structure', prompt: 'Find the entry points.' }
  await page.evaluate(input => {
    const startedAt = Date.now() / 1000 - 12
    chatTimeline.beginTool({ name: 'subagent', startedAt, argumentsPreview: JSON.stringify(input), structuredContent: input })
    const second = { ...input, description: 'Review tests', prompt: 'Find missing coverage.' }
    chatTimeline.updateTool({ id: 'tool-2', toolCallId: 'tool-2', name: 'subagent',
      argumentsPreview: JSON.stringify(second), structuredContent: second })
  }, input)
  const group = page.getByRole('button', { name: /2 subagents|2 个子代理/ })
  await expect(group).toBeVisible()
  await group.click()
  const running = page.getByRole('button', { name: /Review project structure running/i })
  await expect(running).toBeVisible()
  await expect(running.getByText('12s', { exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: /Review tests running/i })).toBeVisible()
  await running.click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByText(input.prompt, { exact: true })).toBeVisible()
  await page.evaluate(input => chatTimeline.updateTool({
    name: 'subagent', status: 'success', resultPreview: 'Found three entry points.',
    startedAt: Date.now() / 1000 - 12, completedAt: Date.now() / 1000 - 2,
    argumentsPreview: JSON.stringify(input), structuredContent: input,
  }), input)
  const completed = page.getByRole('button', { name: /Review project structure completed/i })
  await expect(completed).toBeVisible()
  await expect(completed.getByText('10s', { exact: true })).toBeVisible()
  await expect(dialog.getByText('Found three entry points.', { exact: true })).toBeVisible()
})

for (const [provider, name, args, rawResult, expectedReply] of [
  ['grok', 'subagent', { provider: 'grok', description: 'reviewer' }, 'All examples are current.', 'All examples are current.'],
  ['gemini', "Running subagent 'reviewer' with inputs: { task: review public examples }", { sessionUpdate: 'tool_call', kind: 'think', rawInput: { objective: 'review public examples' } }, 'All examples are current.', 'All examples are current.'],
  ['antigravity', 'Run invoke_subagent', { sessionUpdate: 'tool_call', name: 'invoke_subagent', kind: 'other', rawInput: { TypeName: 'research', Role: 'reviewer', Prompt: 'review public examples' } }, 'Run invoke_subagent', 'review public examples'],
  ['opencode', 'reviewer', { sessionUpdate: 'tool_call', kind: 'think', rawInput: { description: 'reviewer', subagent_type: 'explore', prompt: 'review public examples' }, rawOutput: { metadata: { sessionId: 'ses_oc', model: { providerID: 'anthropic', modelID: 'claude-sonnet-4-6' } } } }, 'task_id: ses_oc (for resuming)\n\n<task_result>\nAll examples are current.\n</task_result>', 'All examples are current.'],
  ['kimi', 'Launching reviewer agent: reviewer', { sessionUpdate: 'tool_call', kind: 'other', rawInput: { subagent_type: 'reviewer', prompt: 'review public examples' } }, 'agent_id: km_1\nactual_subagent_type: reviewer\nstatus: completed\n\n[summary]\nAll examples are current.\n\nresume_hint: Call Agent(resume="km_1")', 'All examples are current.'],
  ['hermes', 'delegate_task: reviewer', { sessionUpdate: 'tool_call', kind: 'execute', rawInput: { goal: 'review public examples' } }, 'All examples are current.', 'All examples are current.'],
  ['pi', 'subagent', { agent: 'reviewer', task: 'review public examples', details: { mode: 'single', results: [{ agent: 'reviewer', task: 'review public examples', model: 'anthropic/claude-haiku-4-5', exitCode: 0, output: 'All examples are current.' }] } }, '', 'All examples are current.'],
]) {
  test(`shows a saved ${provider} subagent in the workspace panel`, async ({ page }) => {
    await page.addInitScript(({ provider, name, args, rawResult }) => {
      localStorage.setItem('kivio-chat-workspace-panel', 'true')
      localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([{
        id: 'cli-workspace', title: 'CLI workspace example', created_at: 1, updated_at: 2,
        provider_id: '', model: '', agent_runtime: { kind: 'external', externalAgentId: provider },
        messages: [
          { id: 'question', role: 'user', timestamp: 1, content: 'Review the public examples.' },
          { id: 'answer', role: 'assistant', timestamp: 2, content: 'The examples are reviewed.', tool_calls: [{
            id: 'review', name, source: 'external_cli', status: 'success',
            arguments: JSON.stringify(provider === 'pi' ? args : { title: name, ...args }),
            started_at: 1796030000, completed_at: 1796030124,
            result_preview: rawResult,
          }] },
        ],
      }]))
    }, { provider, name, args, rawResult })
    await page.goto('/#chat')
    await page.getByRole('button', { name: 'CLI workspace example', exact: true }).click()
    const workspace = page.locator('[data-workspace-panel]')
    if (!await workspace.isVisible()) await page.getByRole('button', { name: /^(工作区|Workspace)/ }).click()
    await expect(workspace.getByText(/^(子代理|Subagents)$/)).toBeVisible()
    await workspace.getByText(/^(已结束|Finished) · 1$/).click()
    const task = workspace.getByRole('button', { name: /reviewer/ })
    await expect(task.getByText('2m 4s', { exact: true })).toBeVisible()
    await task.click()
    await expect(page.getByRole('dialog', { name: 'reviewer' }).getByText(expectedReply)).toBeVisible()
  })
}

test('renders all external CLI subagent cards, brand icons, dialogs, and stopped states on chat timeline', async ({ page }) => {
  const cases = [
    {
      provider: 'codex',
      title: 'Codex 子代理对话',
      stream_outcome: 'completed',
      calls: [
        {
          id: 'codex-spawn',
          name: 'subagent',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030018,
          arguments: JSON.stringify({ provider: 'codex', description: 'Codebase Scout', prompt: 'Inspect session adapters', model: 'gpt-5.6-luna', receiverThreadId: 'thr_1' }),
          structured_content: { provider: 'codex', description: 'Codebase Scout', prompt: 'Inspect session adapters', model: 'gpt-5.6-luna', backgroundTaskId: 'thr_1', subagentProgress: { status: 'completed', steps: ['Bash rg UnifiedAgentEvent src-tauri'] } },
          result_preview: 'Codex child verified 6 session adapters.',
        },
        {
          id: 'codex-continue',
          name: 'subagent',
          source: 'external_cli',
          status: 'running',
          started_at: 1796030020,
          arguments: JSON.stringify({ provider: 'codex', description: 'Continue check', prompt: 'Verify sendInput continuation', model: 'gpt-5.6-luna', receiverThreadId: 'thr_1' }),
          structured_content: { provider: 'codex', description: 'Continue check', prompt: 'Verify sendInput continuation', model: 'gpt-5.6-luna', backgroundTaskId: 'thr_1', subagentProgress: { status: 'running', preview: 'Checking Turn 2 state…', steps: ['Edit codex_app_server.rs'] } },
        },
      ],
      verifyDialog: { button: /Codebase Scout completed/i, heading: 'Codebase Scout', model: 'gpt-5.6-luna', text: 'Codex child verified 6 session adapters.', step: 'Bash rg UnifiedAgentEvent src-tauri' },
    },
    {
      provider: 'dsh',
      title: 'DSH 子代理对话',
      stream_outcome: 'completed',
      calls: [
        {
          id: 'dsh-named',
          name: 'subagent',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030031,
          arguments: JSON.stringify({ description: 'Security Auditor', prompt: 'Audit bridge RPC methods', provider: 'anthropic', model: 'claude-sonnet-4-6', agent_preset: 'standard' }),
          structured_content: { backgroundTaskId: 'agent-1', subagentProgress: { taskId: 'agent-1', status: 'completed', steps: ['read_file kivio-dsh-bridge.mjs'] } },
          result_preview: 'DSH named subagent agent-1 completed cleanly.',
        },
      ],
      verifyDialog: { button: /Security Auditor completed/i, heading: 'Security Auditor', model: 'standard · anthropic/claude-sonnet-4-6', text: 'DSH named subagent agent-1 completed cleanly.', step: 'read_file kivio-dsh-bridge.mjs' },
    },
    {
      provider: 'claude',
      title: 'Claude 子代理对话',
      stream_outcome: 'completed',
      calls: [
        {
          id: 'claude-fg',
          name: 'Agent',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030015,
          arguments: JSON.stringify({ description: 'Protocol Reviewer', prompt: 'Verify stream-json hand-back', model: 'claude-sonnet-4-6' }),
          structured_content: { subagentProgress: { status: 'running', steps: ['Read src/stream/claude.rs'] } },
          result_preview: 'Claude hand-back report preserved unindented code blocks.',
        },
        {
          id: 'claude-resume',
          name: 'SendMessage',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030016,
          completed_at: 1796030025,
          arguments: JSON.stringify({ to: 'a457ca', message: 'Check import_history.rs too' }),
          structured_content: { resumedSubagent: { taskId: 'a457ca', name: 'Protocol Reviewer (resumed)' } },
          result_preview: 'Imported Claude history also strips trailers.',
        },
      ],
      verifyDialog: { button: /Protocol Reviewer \(resumed\) completed/i, heading: 'Protocol Reviewer (resumed)', text: 'Imported Claude history also strips trailers.' },
    },
    {
      provider: 'opencode',
      title: 'OpenCode 子代理对话',
      stream_outcome: 'cancelled',
      calls: [
        {
          id: 'oc-done',
          name: 'Explore Architecture',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030014,
          arguments: JSON.stringify({
            sessionUpdate: 'tool_call',
            title: 'Explore Architecture',
            kind: 'think',
            rawInput: { description: 'Explore Architecture', subagent_type: 'explore', prompt: 'Map ACP child session updates' },
            rawOutput: { metadata: { sessionId: 'ses_1', model: { providerID: 'anthropic', modelID: 'claude-sonnet-4-6' } } },
          }),
          result_preview: 'task_id: ses_1 (for resuming)\n\n<task_result>\nOpenCode 1.18 child session mapped.\n</task_result>',
        },
        {
          id: 'oc-stopped',
          name: 'Stopped Worker',
          source: 'external_cli',
          status: 'running',
          started_at: 1796030015,
          arguments: JSON.stringify({
            sessionUpdate: 'tool_call',
            title: 'Stopped Worker',
            kind: 'think',
            rawInput: { description: 'Stopped Worker', subagent_type: 'general', prompt: 'Long check interrupted by user' },
          }),
        },
      ],
      verifyDialog: { button: /Explore Architecture completed/i, heading: 'Explore Architecture', model: 'anthropic/claude-sonnet-4-6', text: 'OpenCode 1.18 child session mapped.' },
      expectCancelled: /Stopped Worker cancelled/i,
    },
    {
      provider: 'kimi',
      title: 'Kimi 子代理对话',
      stream_outcome: 'completed',
      calls: [
        {
          id: 'kimi-fg',
          name: 'Launching coder agent: Parser Check',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030019,
          arguments: JSON.stringify({ sessionUpdate: 'tool_call', title: 'Launching coder agent: Parser Check', kind: 'other', rawInput: { subagent_type: 'coder', prompt: 'Audit Kimi ACP output' } }),
          result_preview: 'agent_id: k1\nactual_subagent_type: coder\nstatus: completed\n\n[summary]\nKimi summary unwrapped cleanly.\n\nresume_hint: Call Agent(resume="k1")',
        },
        {
          id: 'kimi-swarm',
          name: 'Launching agent swarm: Batch Audit',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030002,
          completed_at: 1796030022,
          arguments: JSON.stringify({ sessionUpdate: 'tool_call', title: 'Launching agent swarm: Batch Audit', kind: 'other', rawInput: { prompt_template: 'Check {item}', resume_agent_ids: { parser: 'ag_1', lexer: 'ag_2' } } }),
          result_preview: 'Swarm finished 2 modules.',
        },
      ],
      verifyDialog: { button: /Parser Check completed/i, heading: 'Parser Check', text: 'Kimi summary unwrapped cleanly.' },
    },
    {
      provider: 'pi',
      title: 'Pi 子代理对话',
      stream_outcome: 'completed',
      calls: [
        {
          id: 'pi-fg',
          name: 'subagent',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030009,
          arguments: JSON.stringify({
            agent: 'scout',
            task: 'Check Pi RPC details',
            model: 'anthropic/claude-haiku-4-5',
            details: { mode: 'single', results: [{ agent: 'scout', task: 'Check Pi RPC details', model: 'anthropic/claude-haiku-4-5', exitCode: 0, output: 'Pi details.results rendered.' }] },
          }),
          result_preview: 'Pi details.results rendered.',
        },
      ],
      verifyDialog: { button: /scout completed/i, heading: 'scout', model: 'anthropic/claude-haiku-4-5', text: 'Pi details.results rendered.' },
    },
    {
      provider: 'hermes',
      title: 'Hermes 子代理对话',
      stream_outcome: 'completed',
      calls: [
        {
          id: 'hermes-del',
          name: 'delegate_task: Research API',
          source: 'external_cli',
          status: 'success',
          started_at: 1796030000,
          completed_at: 1796030017,
          arguments: JSON.stringify({
            sessionUpdate: 'tool_call',
            title: 'delegate_task: Research API',
            kind: 'execute',
            content: [{ type: 'content', content: { type: 'text', text: 'Delegating task:\nInspect Hermes delegation flow' } }],
          }),
          result_preview: 'Hermes delegation completed.',
        },
      ],
      verifyDialog: { button: /Research API completed/i, heading: 'Research API', text: 'Hermes delegation completed.' },
    },
  ]

  await page.addInitScript(cases => {
    localStorage.setItem('kivio-lang', 'zh')
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify(cases.map((entry, idx) => ({
      id: `conv-sub-${entry.provider}`,
      title: entry.title,
      created_at: 10 + idx,
      updated_at: 100 - idx,
      provider_id: '',
      model: '',
      agent_runtime: { kind: 'external', externalAgentId: entry.provider },
      messages: [
        { id: `u-${entry.provider}`, role: 'user', timestamp: 1, content: `测试 ${entry.provider} 子代理展示` },
        {
          id: `a-${entry.provider}`,
          role: 'assistant',
          timestamp: 2,
          content: `${entry.provider} 子代理执行完毕。`,
          stream_outcome: entry.stream_outcome,
          run_duration_ms: 20000,
          tool_calls: entry.calls,
          segments: [
            ...entry.calls.map((call, order) => ({ id: `seg-${call.id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: call.id })),
            { id: `ans-${entry.provider}`, kind: 'text', phase: 'answer', order: entry.calls.length, text: `${entry.provider} 子代理执行完毕。` },
          ],
        },
      ],
    }))))
  }, cases)

  for (const entry of cases) {
    await page.goto(`/#chat/conv-sub-${entry.provider}`)
    const work = page.getByRole('button', { name: /^Worked/ })
    await expect(work).toBeVisible()
    if (await work.getAttribute('aria-expanded') === 'false') await work.click()

    if (entry.calls.length > 1) {
      const group = page.getByRole('button', { name: `${entry.calls.length} 个子代理` })
      await expect(group).toBeVisible()
      if (await group.getAttribute('aria-expanded') === 'false') await group.click()
    }

    if (entry.expectCancelled) {
      await expect(page.getByRole('button', { name: entry.expectCancelled })).toBeVisible()
    }

    const row = page.getByRole('button', { name: entry.verifyDialog.button })
    await expect(row).toBeVisible()

    // Verify brand icon actually loaded (either <img> with naturalWidth > 0 or CSS mask icon with non-zero box).
    const iconHolder = row.locator(`[title="${entry.provider}"]`)
    await expect(iconHolder).toBeVisible()
    const iconLoaded = await iconHolder.evaluate(el => {
      const img = el.querySelector('img')
      if (img) return img.complete && img.naturalWidth > 0
      const mono = el.querySelector('.agent-icon-mono')
      if (mono) {
        const rect = mono.getBoundingClientRect()
        const style = getComputedStyle(mono)
        return rect.width > 0 && rect.height > 0 && (style.maskImage !== 'none' || style.webkitMaskImage !== 'none')
      }
      return false
    })
    expect(iconLoaded, `${entry.provider} icon should load cleanly`).toBe(true)

    await row.click()
    const dialog = page.getByRole('dialog', { name: entry.verifyDialog.heading })
    await expect(dialog).toBeVisible()
    if (entry.verifyDialog.model) {
      await expect(dialog.getByText(entry.verifyDialog.model, { exact: true })).toBeVisible()
    }
    if (entry.verifyDialog.step) {
      await expect(dialog.getByText(entry.verifyDialog.step, { exact: true })).toBeVisible()
    }
    await expect(dialog.getByText(entry.verifyDialog.text, { exact: true })).toBeVisible()
    await dialog.getByRole('button', { name: /^(关闭|Close)$/ }).click()
    await expect(dialog).toHaveCount(0)
  }
})

for (const provider of ['Codex', 'Antigravity']) {
  test(`shows the ${provider} schedule call during creation and its reported result`, async ({ page }) => {
    await open(page)
    const args = { action: 'create', name: 'Daily news', prompt: 'Collect the latest AI news',
      schedule: { kind: 'daily', time: '09:00' } }
    const input = { name: 'schedule', arguments: args }
    const call = provider === 'Codex'
      ? { name: 'mcp__Kivio-server__tool_call', structuredContent: input }
      : { name: 'Run mcp_Kivio-server_tool_call', structuredContent: {
        sessionUpdate: 'tool_call', name: 'mcp_Kivio-server_tool_call', rawInput: input, args: input,
      } }
    await page.evaluate(call => chatTimeline.beginTool({
      ...call, argumentsPreview: JSON.stringify(call.structuredContent),
    }), call)
    const creating = page.getByRole('status', { name: '正在创建定时任务 Daily news' })
    await expect(creating).toBeVisible()
    await page.evaluate(({ call, provider }) => {
      const receipt = { created: { id: 'daily-news', name: 'Daily news', nextRunAt: '2026-12-01 09:00 +08:00 (Tue)' } }
      const wire = JSON.stringify({ content: [{ type: 'text', text: JSON.stringify(receipt) }], structuredContent: receipt })
      chatTimeline.updateTool({ ...call, argumentsPreview: JSON.stringify(call.structuredContent), status: 'success',
        resultPreview: provider === 'Codex' ? wire.slice(0, -10) + '...' : call.name,
        structuredContent: provider === 'Codex' ? { ...call.structuredContent, kivioMcpResult: receipt }
          : { ...call.structuredContent, kivioMcpText: call.name },
      })
    }, { call, provider })
    await expect(creating).toHaveCount(0)
    const completed = page.getByRole('button', {
      name: provider === 'Codex' ? '已创建定时任务 Daily news' : '创建定时任务 · 调用已结束 Daily news',
    })
    if (provider === 'Codex') {
      await expect(completed).toHaveAttribute('title', /下次执行 2026-12-01 09:00 \+08:00 \(Tue\)$/)
    } else {
      await expect(page.getByText('已创建定时任务', { exact: true })).toHaveCount(0)
    }
    await completed.click()
    await expect(page).toHaveURL(
      provider === 'Codex' ? /#chat\/schedules\/daily-news$/ : /#chat\/schedules$/,
    )
  })
}

test('shows Antigravity scheduled wakes as waiting and keeps the prompt readable', async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 640 })
  await open(page)
  const prompt = '检查 Kivio Dev 是否编译完成。'
  const name = 'Run schedule'
  const input = { DurationSeconds: 90, Prompt: prompt }
  const argumentsPreview = JSON.stringify({ title: name, rawInput: input, args: input })
  await page.evaluate(tool => chatTimeline.beginTool(tool), { name, argumentsPreview })

  const waiting = page.getByRole('button', { name: 'Waiting for scheduled wake', exact: true })
  await expect(waiting).toBeInViewport()
  await expect(page.getByText('90 秒后', { exact: false })).toBeInViewport()
  await expect(page.getByText('DurationSeconds', { exact: false })).toHaveCount(0)
  await page.locator('[data-tool-call-cluster] > button').click()
  await page.getByRole('button', { name: /定时唤醒 90 秒后/ }).click()
  await expect(page.getByText(prompt, { exact: true })).toBeVisible()

  await page.evaluate(() => chatTimeline.updateTool({ status: 'success' }))
  await expect(waiting).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Working' })).toBeVisible()
})

test('reopens a stopped Antigravity timer without showing it as running', async ({ page }) => {
  await open(page)
  await page.evaluate(() => chatTimeline.showConversation({
    id: 'alpha', title: 'Reopened', created_at: 1, updated_at: 2, messages: [
      { id: 'question', role: 'user', timestamp: 1, content: 'Check the build later.' },
      { id: 'stopped', role: 'assistant', timestamp: 2, content: 'Timer set.',
        stream_outcome: 'cancelled', run_duration_ms: 22000,
        tool_calls: [{ id: 'timer', name: 'Run schedule', source: 'external_cli', status: 'running',
          arguments: JSON.stringify({ rawInput: { DurationSeconds: 60, Prompt: 'Check the build.' } }) }],
        segments: [
          { id: 'timer-segment', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'timer' },
          { id: 'answer', kind: 'text', phase: 'answer', order: 1, text: 'Timer set.' },
        ] },
    ],
  }))
  const work = page.getByRole('button', { name: /Worked for 22s/ })
  await expect(work).toBeVisible()
  if (await work.getAttribute('aria-expanded') === 'false') await work.click()
  const activity = page.locator('[data-tool-call-cluster] > button')
  if (await activity.getAttribute('aria-expanded') === 'false') await activity.click()
  const timer = page.getByRole('button', { name: /定时唤醒 60 秒后/ })
  await expect(timer.locator('svg.lucide-circle-x')).toBeVisible()
  await expect(page.getByRole('button', { name: 'Waiting for scheduled wake', exact: true })).toHaveCount(0)
})

test('renders saved web searches at the same height as command rows', async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 640 })
  await open(page)
  await page.evaluate(() => {
    const tools = [
      { id: 'search', name: 'web_search', arguments: { query: 'release notes' }, structured_content: {
        citations: [{ title: 'Kivio releases', url: 'https://example.test/releases' }],
      } },
      { id: 'shell', name: 'bash', arguments: { command: 'git status' }, result_preview: 'Clean' },
    ]
    chatTimeline.showConversation({ id: 'search-history', messages: [
      { id: 'answer', role: 'assistant', timestamp: 1, content: '',
        tool_calls: tools.map(tool => ({ ...tool, source: 'native', status: 'success' })),
        segments: tools.map(({ id }, order) => ({ id: `segment-${id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: id })),
      },
    ] })
  })
  await page.getByRole('button', { name: 'Worked', exact: true, expanded: false }).click()
  const activity = page.locator('[data-tool-call-cluster] > button')
  if (await activity.getAttribute('aria-expanded') === 'false') await activity.click()
  const group = page.locator('[data-work-scroll]')
  const search = group.getByRole('button', { name: /web search/i })
  const run = group.getByRole('button', { name: 'Run git status' })
  const rowHeight = button => button.evaluate(el => el.closest('.not-prose').getBoundingClientRect().height)
  expect(await rowHeight(search)).toEqual(await rowHeight(run))
  await expect(search).toHaveAccessibleName('Web search release notes')
  await search.click()
  await expect(group.getByRole('button', { name: /Kivio releases/ })).toBeVisible()
})

test('renders Antigravity native CI commands, background tasks, and truncated logs cleanly', async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 480, height: 720 })
  await open(page)
  await page.evaluate(() => {
    const mkExec = (id, title, toolSummary, command, status, preview, exitCode) => {
      const structured_content = {
        sessionUpdate: 'tool_call',
        kind: 'execute',
        name: 'run_command',
        title,
        rawInput: { CommandLine: command, WaitMsBeforeAsync: 5000, toolSummary },
        ...(exitCode !== undefined ? { rawOutput: { exit_code: exitCode } } : {}),
      }
      return {
        id,
        name: title,
        status,
        source: 'external_cli',
        arguments: JSON.stringify(structured_content),
        structured_content,
        result_preview: preview,
      }
    }
    const tools = [
      mkExec(
        'ci-jobs',
        'gh run view 48740289610 --json jobs',
        'Check CI run 48740289610 jobs status',
        'gh run view 48740289610 --json jobs',
        'success',
        [
          "The tool's output was truncated due to being too long. You can find the full output in a file at file:///Users/zmair/.gemini/antigravity-cli/brain/demo/.system_generated/steps/304/output.txt.",
          '',
          'Here is a preview with the middle of the output truncated:',
          'Duration: 19s',
          'Command exited with code 0.',
          '',
          'Command output:',
          '\r\r⣾\r\r⣽\r149830584227 browser-tests: completed/success',
          '149830584502 Rust (windows-latest): completed / failure | Run cargo test',
          '149830584512 quality: in_progress/',
          'long-diagnostic-line-' + 'x'.repeat(160),
        ].join('\n'),
        0,
      ),
      mkExec(
        'ci-watch',
        'gh run watch 48740289610 --exit-status --compact',
        'Watch main CI run 48740289610',
        'gh run watch 48740289610 --exit-status --compact',
        'success',
        [
          'Created At: 2026-12-11T15:55:22+08:00',
          'Tool is running as a background task with task id: 613bd736-f29f-4198-8b63-b8e31af2aa8d/task-400',
          'Task Description: gh run watch 48740289610 --exit-status --compact',
          'Task logs are available at: file:///Users/zmair/.gemini/antigravity-cli/brain/demo/.system_generated/tasks/task-400.log',
          'Log output:',
          'Watching CI run 48740289610',
        ].join('\n'),
      ),
      mkExec(
        'pr-fail',
        'gh pr view 999',
        'Check PR #999',
        'gh pr view 999',
        'error',
        'Duration: 4s\nCommand exited with code 1.\n\nCommand output:\n[Earlier output truncated]\nno pull requests found for branch "main"',
        1,
      ),
      {
        id: 'swarm-add',
        name: 'Run swarm',
        status: 'success',
        source: 'external_cli',
        arguments: JSON.stringify({
          sessionUpdate: 'tool_call',
          title: 'Run swarm',
          kind: 'other',
          rawInput: { action: 'add', name: 'ci-watcher', tasks: ['macos', 'win'], model: 'gemini-4-neon' },
        }),
        structured_content: {
          sessionUpdate: 'tool_call',
          title: 'Run swarm',
          kind: 'other',
          rawInput: { action: 'add', name: 'ci-watcher', tasks: ['macos', 'win'], model: 'gemini-4-neon' },
        },
        result_preview: 'Started',
      },
      {
        id: 'swarm-post',
        name: 'Run post_message',
        status: 'success',
        source: 'external_cli',
        arguments: JSON.stringify({
          sessionUpdate: 'tool_call',
          title: 'Run post_message',
          kind: 'other',
          rawInput: { channel: '#ci', message: 'macOS build passed' },
        }),
        structured_content: {
          sessionUpdate: 'tool_call',
          title: 'Run post_message',
          kind: 'other',
          rawInput: { channel: '#ci', message: 'macOS build passed' },
        },
        result_preview: 'Posted',
      },
    ]
    chatTimeline.showConversation({
      id: 'agy-native-ci',
      messages: [
        {
          id: 'agy-ci-answer',
          role: 'assistant',
          timestamp: 1,
          content: '已核对最新 CI 运行状态。',
          tool_calls: tools,
          segments: [
            ...tools.map(({ id }, order) => ({ id: `segment-${id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: id })),
            { id: 'answer', kind: 'text', phase: 'answer', order: tools.length, text: '已核对最新 CI 运行状态。' },
          ],
        },
      ],
    })
  })
  const work = page.locator('[data-message-id="agy-ci-answer"]')
  await work.getByRole('button', { name: /^Worked/, expanded: false }).click()
  const cluster = work.locator('[data-tool-call-cluster]')
  const summary = cluster.locator(':scope > button')
  if (await summary.getAttribute('aria-expanded') === 'false') await summary.click()
  const activity = cluster.locator('[data-work-scroll]')

  await activity.getByRole('button', { name: /Check CI run 48740289610 jobs status/ }).click()
  await expect(activity.getByText('退出码 0')).toBeVisible()
  await expect(activity.getByText('19s')).toBeVisible()
  await expect(activity.getByText('browser-tests', { exact: true })).toBeVisible()
  await expect(activity.getByText('Rust (windows-latest)', { exact: true })).toBeVisible()
  await expect(activity.getByRole('button', { name: '查看完整输出' })).toBeVisible()
  await expect(activity).not.toContainText('WaitMsBeforeAsync')
  await expect(activity).not.toContainText('⣾')
  const pre = activity.locator('pre.custom-scrollbar').first()
  expect(await pre.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true)
  expect(await activity.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await page.screenshot({ path: testInfo.outputPath('antigravity-native-ci-output.png'), animations: 'disabled' })

  await activity.getByRole('button', { name: /Check CI run 48740289610 jobs status/ }).click()
  await activity.getByRole('button', { name: /Watch main CI run 48740289610/ }).click()
  await expect(activity.getByText('后台任务 · task-400')).toBeVisible()
  await expect(activity.getByRole('button', { name: '查看任务日志' })).toBeVisible()

  await activity.getByRole('button', { name: /Check PR #999/ }).click()
  await expect(activity.getByText('退出码 1')).toBeVisible()
  await expect(activity.getByText('已省略前段输出')).toBeVisible()
  await expect(activity.getByText('no pull requests found for branch "main"')).toBeVisible()
  await expect(activity.getByRole('button', { name: /Add swarm worker @ci-watcher-1\.\.2 · gemini-4-neon/ })).toBeVisible()
  await expect(activity.getByRole('button', { name: /Post to swarm board #ci · macOS build passed/ })).toBeVisible()
  expect(await activity.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await activity.evaluate(el => { el.scrollTop = el.scrollHeight })
  await page.screenshot({ path: testInfo.outputPath('antigravity-native-bg-and-error.png'), animations: 'disabled' })
})

test('renders multi-CLI Codex/Pi/OpenCode outputs, diffs, and Codex directives cleanly', async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 960, height: 640 })
  await open(page)
  await page.evaluate(() => {
    const tools = [
      {
        id: 'codex-cmd',
        name: 'Bash',
        status: 'error',
        source: 'external_cli',
        arguments: JSON.stringify({
          command: 'cargo test --lib',
          commandActions: [{ type: 'unknown', command: 'cargo test --lib' }, { type: 'unknown', command: 'echo done' }],
        }),
        structured_content: { exitCode: 101 },
        result_preview: '[Earlier output truncated]\nrunning 4 tests\ntest auth::rejects_expired ... FAILED\nfailures:\n    auth::rejects_expired',
      },
      {
        id: 'pi-edit',
        name: 'edit',
        status: 'completed',
        source: 'external_cli',
        arguments: JSON.stringify({
          path: '@src/auth.ts',
          edits: [{ oldText: 'return true', newText: 'if (!token) return false\nreturn verify(token)' }],
        }),
        structured_content: {
          diff: '--- a/src/auth.ts\n+++ b/src/auth.ts\n@@ -1 +1,2 @@\n-return true\n+if (!token) return false\n+return verify(token)',
        },
        result_preview: 'Edited src/auth.ts',
      },
      {
        id: 'oc-read',
        name: 'read',
        status: 'completed',
        source: 'external_cli',
        arguments: JSON.stringify({ filePath: '/repo/src/index.ts' }),
        result_preview: '<path>/repo/src/index.ts</path>\n<type>file</type>\n<content>export const version = "4.0.7"\nexport const ok = true</content>\n(End of file)',
      },
    ]
    const answer = [
      '请先检查 :codex-file-citation{path="sandbox:/repo/src/auth.ts" line_range_start=12 line_range_end=24} 的校验逻辑。',
      '',
      ':codex-followup[重跑鉴权单测]{prompt="重新运行鉴权单元测试"}',
    ].join('\n')
    chatTimeline.showConversation({
      id: 'multi-cli-adapt',
      messages: [
        {
          id: 'multi-cli-answer',
          role: 'assistant',
          timestamp: 1,
          content: answer,
          tool_calls: tools,
          segments: [
            ...tools.map(({ id }, order) => ({ id: `seg-${id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: id })),
            { id: 'answer', kind: 'text', phase: 'answer', order: tools.length, text: answer },
          ],
        },
      ],
    })
  })
  const msg = page.locator('[data-message-id="multi-cli-answer"]')
  await expect(msg.getByRole('link', { name: /auth\.ts:12-24/ })).toBeVisible()
  await expect(msg.getByRole('button', { name: '重跑鉴权单测' })).toBeVisible()
  await expect(msg).not.toContainText(':codex-file-citation')
  await expect(msg).not.toContainText(':codex-followup')

  await msg.getByRole('button', { name: /^Worked/, expanded: false }).click()
  const cluster = msg.locator('[data-tool-call-cluster]')
  const summary = cluster.locator(':scope > button')
  if (await summary.getAttribute('aria-expanded') === 'false') await summary.click()
  const activity = cluster.locator('[data-work-scroll]')

  await activity.getByRole('button', { name: /cargo test --lib/ }).click()
  await expect(activity.getByText('退出码 101')).toBeVisible()
  await expect(activity.getByText('已省略前段输出')).toBeVisible()
  await expect(activity.getByText(/test auth::rejects_expired/)).toBeVisible()
  await expect(activity).not.toContainText('commandActions')

  await activity.getByRole('button', { name: /Edit/ }).click()
  await expect(activity.getByText('+2').first()).toBeVisible()
  await expect(activity.getByText('-1').first()).toBeVisible()

  await activity.getByRole('button', { name: /Read/ }).click()
  await expect(activity.getByText(/export const version/)).toBeVisible()
  await expect(activity).not.toContainText('<path>')
  await expect(msg).not.toContainText('@src')

  await page.screenshot({ path: testInfo.outputPath('multi-cli-frontend-adaptation.png'), animations: 'disabled' })
})

test('shows Antigravity file actions and command targets in saved activity', async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 960, height: 480 })
  await open(page)
  const conversationPath = 'C:/Users/Example/AppData/Roaming/com.zmair.kivio/conversations/conv_example.json'
  const projectPath = 'C:/Work/Kivio/src/chat/scheduledTasks/ScheduledTasksCenter.tsx'
  await page.evaluate(({ conversationPath, projectPath }) => {
    const tools = [
      { title: 'File ../../../Users/Example/AppData/Roaming/com.zmair.kivio/conversations/conv_example.json',
        kind: 'read', name: 'read_file', path: conversationPath, rawInput: { Path: conversationPath } },
      { title: 'File src/chat/scheduledTasks/ScheduledTasksCenter.tsx', kind: 'edit', name: 'edit_file',
        path: projectPath, rawInput: { Path: projectPath, Target: 'old value', Replacement: 'new value' } },
      { title: 'File src/chat/automation/AutomationList.tsx', kind: 'edit', name: 'write_file',
        rawInput: { Path: 'src/chat/automation/AutomationList.tsx', Content: 'updated list' } },
      { title: 'Search project', kind: 'search', rawInput: { Pattern: 'schedule' } },
      { title: 'cmd /c "npx vitest run src/chat/scheduledTasks"', kind: 'execute', name: 'run_command',
        rawInput: { CommandLine: 'cmd /c "npx vitest run src/chat/scheduledTasks"' } },
    ].map(({ path, ...event }, order) => {
      const structured_content = { sessionUpdate: 'tool_call', ...event,
        ...(path ? { locations: [{ path }] } : {}),
      }
      return { id: `agy-${order}`, source: 'external_cli', status: 'success', name: event.title,
        arguments: JSON.stringify({ args: event.rawInput, ...structured_content }), structured_content,
        result_preview: 'Tool completed.',
      }
    })
    chatTimeline.showConversation({ id: 'antigravity-activity', messages: [
      { id: 'q', role: 'user', timestamp: 1, content: '检查任务列表并运行测试。' },
      { id: 'agy-work', role: 'assistant', timestamp: 2, stream_outcome: 'completed', run_duration_ms: 14000,
        content: '已检查任务列表并运行测试。',
        tool_calls: tools,
        segments: [
          ...tools.map(({ id }, order) => ({ id: `segment-${id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: id })),
          { id: 'agy-answer', kind: 'text', phase: 'answer', order: tools.length, text: '已检查任务列表并运行测试。' },
        ],
      },
    ] })
  }, { conversationPath, projectPath })
  const work = page.locator('[data-message-id="agy-work"]')
  await work.getByRole('button', { name: /^Worked/, expanded: false }).click()
  const cluster = work.locator('[data-tool-call-cluster]')
  const summary = cluster.locator(':scope > button')
  if (await summary.getAttribute('aria-expanded') === 'false') await summary.click()
  const activity = cluster.locator('[data-work-scroll]')
  await expect(activity).toBeVisible()
  await page.screenshot({ path: testInfo.outputPath('antigravity-activity.png'), animations: 'disabled' })

  await expect(activity.getByRole('button', { name: 'Read', exact: true })).toBeVisible()
  await expect(activity.getByTitle(conversationPath)).toHaveText('conv_example.json')
  await expect(activity.getByRole('button', { name: 'Edit', exact: true })).toBeVisible()
  await expect(activity.getByTitle(projectPath)).toHaveText('src/chat/scheduledTasks/ScheduledTasksCenter.tsx')
  await expect(activity.getByRole('button', { name: 'Write', exact: true })).toBeVisible()
  await expect(activity.getByRole('button', { name: 'Grep schedule', exact: true })).toBeVisible()
  await expect(activity.getByRole('button', { name: 'Run npx vitest run src/chat/scheduledTasks', exact: true })).toBeVisible()
  await expect(activity.getByRole('button', { name: 'Read', exact: true }).locator('svg[data-tool-icon="read"]')).toBeVisible()
  await expect(activity.getByRole('button', { name: 'Edit', exact: true }).locator('svg[data-tool-icon="edit"]')).toBeVisible()
  await expect(activity.getByRole('button', { name: 'Write', exact: true }).locator('svg[data-tool-icon="write"]')).toBeVisible()
  await expect(activity.getByRole('button', { name: /^Run npx vitest/ }).locator('svg[data-tool-icon="terminal"]')).toBeVisible()
  await expect(activity).not.toContainText('"Path"')
  await activity.getByRole('button', { name: 'Read', exact: true }).click()
  await expect(activity.getByText(conversationPath, { exact: true })).toBeVisible()
  await expect(activity.getByText('Tool completed.', { exact: true })).toBeVisible()
  await activity.getByRole('button', { name: 'Edit', exact: true }).click()
  await expect(activity.getByText(/"Target":\s*"old value"/)).toBeVisible()
  await summary.click()
  await expect(summary).toContainText('Edit 2 files · Run 1 command')

  await page.evaluate(path => {
    chatTimeline.switchTo('alpha')
    chatTimeline.beginTool({
      name: 'File src/chat/scheduledTasks/ScheduledTasksCenter.tsx',
      argumentsPreview: '{"args":{"Path":',
      structuredContent: { sessionUpdate: 'tool_call', kind: 'read',
        locations: [{ path }], rawInput: { Path: path, StartLine: 5, EndLine: 12 },
      },
    })
  }, projectPath)
  const running = page.locator('[data-tool-call-cluster]')
  await expect(running.getByText('Read', { exact: true })).toBeVisible()
  if (await running.locator(':scope > button').getAttribute('aria-expanded') === 'false') {
    await running.locator(':scope > button').click()
  }
  await expect(running.getByTitle(projectPath)).toHaveText('src/chat/scheduledTasks/ScheduledTasksCenter.tsx L5-12')
})

test('shows an agent message once during delivery and after reopening its turn', async ({ page }) => {
  await open(page)
  const name = 'mcp__Kivio-server__tool_call'
  const text = 'Read the **full report** before continuing.'
  const rich = { id: 'deliver-1', name: 'send_to_user', source: 'mcp', server_id: 'Kivio-server',
    status: 'success', arguments: '{}', structured_content: { kivioMessage: text } }
  await page.evaluate(({ name, text, rich }) => {
    const args = JSON.stringify({ name: 'send_to_user', arguments: { message: text } })
    chatTimeline.beginTool({ name, argumentsPreview: args })
    chatTimeline.updateTool({ id: rich.id, toolCallId: rich.id, name: rich.name, source: rich.source,
      serverId: rich.server_id, status: rich.status, structuredContent: rich.structured_content })
    chatTimeline.updateTool({ name, argumentsPreview: args, status: 'success',
      structuredContent: { kivioMcpResult: { sent: true, message_id: rich.id } } })
  }, { name, text, rich })
  const markdown = page.getByText('full report', { exact: true })
  await expect(markdown).toHaveCount(1)
  await expect(markdown).toBeVisible()
  await expect(page.getByText('Send to user', { exact: true })).toHaveCount(0)

  await page.reload()
  await page.waitForFunction(() => window.chatTimeline)
  await page.evaluate(rich => chatTimeline.showConversation({
    id: 'alpha', title: 'Reopened', created_at: 1, updated_at: 2,
    messages: [{ id: 'prompt', role: 'user', content: 'Send the report', timestamp: 1 }, {
      id: 'saved', role: 'assistant', content: 'Final answer.', timestamp: 2, stream_outcome: 'completed',
      tool_calls: [{ ...rich, id: 'tool-1' }], segments: [
        { id: 'before-answer', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'tool-1' },
        { id: 'after-delivery', kind: 'text', phase: 'answer', order: 1, text: 'Final answer.' },
      ],
    }],
  }), rich)
  const answer = page.getByText('Final answer.', { exact: true })
  await expect(markdown).toHaveCount(1)
  await expect(markdown).toBeVisible()
  await expect(answer).toBeVisible()
  expect((await markdown.boundingBox()).y).toBeLessThan((await answer.boundingBox()).y)
})

test('places a live delegation under Working and replaces its tool row', async ({ page }, testInfo) => {
  await page.setViewportSize({ width: 952, height: 439 })
  await page.addInitScript(() => {
    window.delegatedChildren = []
    window.__TAURI_INTERNALS__ = {
      transformCallback: callback => { window.delegationChanged = callback; return 1 },
      invoke: async command => command === 'chat_get_delegation_projection'
        ? { children: structuredClone(window.delegatedChildren), parent: null } : null,
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await open(page)
  await page.evaluate(() => chatTimeline.showConversation({
    id: 'alpha', title: 'Parent', created_at: 1, updated_at: 2,
    messages: [{ id: 'question', role: 'user', content: '你派codex去查一下最新的ai新闻', timestamp: 1 }],
  }))
  const dispatch = {
    name: 'mcp__Kivio-server__delegate_task',
    argumentsPreview: JSON.stringify({ agent: 'codex', title: '查询最新AI新闻', task: '查询最新AI新闻' }),
  }
  await page.evaluate(tool => chatTimeline.beginTool(tool), dispatch)
  const working = page.getByRole('button', { name: 'Working', exact: true })
  const rawCall = page.getByText('Delegate task', { exact: true })
  await expect(rawCall).toBeVisible()
  await page.evaluate(() => {
    window.delegatedChildren = [{
      taskId: 'news-task', threadId: 'news-chat', parentMessageId: 'active-assistant',
      title: '查询最新AI新闻', runtime: 'codex', model: null, status: 'running', waitingForInput: false,
      activity: null, result: null, error: null, createdAt: Date.now(), startedAt: Date.now(), finishedAt: null,
    }]
    window.delegationChanged({ event: 'chat-delegation-changed', id: 1, payload: null })
  })
  const child = page.locator('[data-subagent-group]').getByRole('button', { name: '查询最新AI新闻', exact: true })
  await expect(child).toBeVisible()
  await expect(working).toBeVisible()
  expect((await child.boundingBox()).y).toBeGreaterThan((await working.boundingBox()).y)
  await expect(rawCall).toHaveCount(0)
  await page.screenshot({ path: testInfo.outputPath('live-delegation.png'), animations: 'disabled' })

  await page.evaluate(tool => {
    chatTimeline.updateTool({ ...tool, status: 'success', structuredContent: {
      kivioMcpResult: { id: 'news-task', thread_id: 'news-chat', status: 'running' },
    } })
    chatTimeline.updateTool({ ...tool, id: 'rejected', toolCallId: 'rejected', status: 'error',
      resultPreview: 'Target rejected a separate dispatch' })
  }, dispatch)
  await expect(rawCall).toHaveCount(1)
  await expect(child).toHaveCount(1)
  expect((await rawCall.boundingBox()).y).toBeGreaterThan((await child.boundingBox()).y)
  await expect(rawCall).toBeVisible()
})

test('groups parallel Kivio subagents before any CLI tool receipt arrives', async ({ page }) => {
  await page.addInitScript(() => {
    const child = {
      parentMessageId: 'dispatch', status: 'running', waitingForInput: false,
      activity: null, result: null, error: null, model: null, createdAt: 1,
      startedAt: Date.now(), finishedAt: null,
    }
    window.delegatedChildren = [
      { ...child, taskId: 'review', threadId: 'review-chat', title: 'Review with Pi', runtime: 'pi', activity: 'Reading sources' },
      { ...child, taskId: 'verify', threadId: 'verify-chat', title: 'Verify with Codex', runtime: 'codex', waitingForInput: true },
    ]
    window.__TAURI_INTERNALS__ = {
      transformCallback: callback => { window.delegationChanged = callback; return 1 },
      invoke: async (command, { conversationId } = {}) =>
        command === 'chat_get_delegation_projection' && conversationId === 'alpha'
          ? { children: structuredClone(window.delegatedChildren), parent: null } : null,
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await page.goto(fixture)
  await page.evaluate(() => window.chatTimeline.showConversation({
    id: 'alpha', title: 'Parent', created_at: 1, updated_at: 2,
    messages: [
      { id: 'question', role: 'user', content: 'Review and verify in parallel', timestamp: 1 },
      { id: 'dispatch', role: 'assistant', content: 'Both checks have started.', timestamp: 2 },
      { id: 'wake', role: 'user', delegation_task_id: 'review', content: 'Kivio task completion notification. Delegated task review has ended. Read task_status for the result.', timestamp: 3 },
      { id: 'next-reply', role: 'assistant', content: 'I can continue here.', timestamp: 3 },
    ],
  }))
  const origin = page.locator('[data-message-id="dispatch"] [data-subagent-group]')
  const group = origin.getByRole('button', { name: /2 subagents|2 个子代理/ })
  await expect(group).toHaveAttribute('aria-expanded', 'false')
  await expect(group).toContainText(/awaiting input/i)
  await expect(origin).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)')
  await expect(origin).toHaveCSS('border-width', '0px')
  await group.hover()
  await expect(group).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)')
  await group.press('Enter')
  await expect(origin.getByText('Reading sources')).toBeVisible()
  await expect(origin.getByText('Verify with Codex')).toBeVisible()
  const rows = origin.getByRole('list')
  await expect(rows).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)')
  await expect(rows).toHaveCSS('border-width', '0px')
  const heading = await group.boundingBox()
  const child = await rows.getByRole('listitem').first().boundingBox()
  expect(child.x).toBeGreaterThan(heading.x)
  await rows.getByRole('listitem').first().hover()
  const preview = origin.locator('.kv-subagent-hover')
  await expect(preview).toHaveCSS('opacity', '1')
  await expect(preview).toContainText('Reading sources')
  await page.keyboard.press('Escape')
  await expect(preview).toHaveCount(0)
  await expect(page.locator('[data-message-id="next-reply"] [data-subagent-group]')).toHaveCount(0)
  await page.evaluate(() => {
    Object.assign(window.delegatedChildren[0], {
      status: 'completed', activity: null, result: 'Pi verified the sources.', finishedAt: Date.now(),
    })
    Object.assign(window.delegatedChildren[1], {
      status: 'interrupted', waitingForInput: false, error: 'The chat turn stopped', finishedAt: Date.now(),
    })
  })
  await expect(origin.getByText('Pi verified the sources.')).toBeVisible()
  const notice = page.locator('[data-message-id="wake"]')
  await expect(notice.getByText(/task_status/)).toHaveCount(0)
  await expect(notice).toContainText('Review with Pi')
  await expect(notice.getByText('Pi verified the sources.')).toBeVisible()
  await expect(notice.locator('time')).toHaveAttribute('datetime', new Date(3000).toISOString())
  const status = await notice.getByText(/^Completed$/i).boundingBox()
  const titleEnd = await notice.getByText('Review with Pi', { exact: true }).evaluate(element => {
    const range = document.createRange()
    range.selectNodeContents(element)
    return range.getBoundingClientRect().right
  })
  expect(status.x - titleEnd).toBeGreaterThanOrEqual(0)
  expect(status.x - titleEnd).toBeLessThan(16)
  expect((await notice.boundingBox()).height).toBeLessThan(56)
  await expect(page.getByText('I can continue here.', { exact: true })).toBeVisible()

  await page.evaluate(() => {
    const review = window.delegatedChildren[0]
    const { status, result, error, startedAt, finishedAt } = review
    Object.assign(review, {
      currentTaskId: 'review-followup', status: 'running', activity: 'Checking updated sources',
      result: null, startedAt: Date.now(), finishedAt: null,
      originalTurn: { status, result, error, startedAt, finishedAt },
    })
    window.delegationChanged({ event: 'chat-delegation-changed', id: 1, payload: ['alpha'] })
  })
  await expect(origin.getByText('Checking updated sources')).toBeVisible()
  await expect(origin.getByText('Pi verified the sources.')).toHaveCount(0)
  await expect(notice.getByText('Pi verified the sources.')).toBeVisible()
})

test('keeps a batch delegation expanded after its message is recycled', async ({ page }) => {
  await page.addInitScript(() => {
    const children = ['Review with Pi', 'Verify with Codex'].map((title, index) => ({
      taskId: `task-${index}`, threadId: `child-${index}`, parentMessageId: 'dispatch',
      title, status: 'completed', waitingForInput: false, activity: null, result: 'Task complete',
      error: null, model: null, runtime: index === 0 ? 'pi' : 'codex', createdAt: 1, startedAt: 1, finishedAt: 2,
    }))
    window.__TAURI_INTERNALS__ = {
      transformCallback: () => 1,
      invoke: async command => command === 'chat_get_delegation_projection' ? { children, parent: null } : null,
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await page.goto(fixture)
  await page.waitForFunction(() => window.chatTimeline)
  await page.evaluate(() => {
    const batch = {
      id: 'batch', name: 'mcp__Kivio-server__create_threads', source: 'external_cli', status: 'success',
      arguments: JSON.stringify({ threads: [
        { title: 'Review with Pi', prompt: 'Review' }, { title: 'Verify with Codex', prompt: 'Verify' },
      ] }),
      result_preview: JSON.stringify({ structuredContent: { threads: [0, 1].map(index => ({
        id: `task-${index}`, thread_id: `child-${index}`, status: 'queued', index,
      })) } }),
    }
    const history = Array.from({ length: 48 }, (_, index) => ({
      id: `history-${index}`, role: index % 2 === 0 ? 'user' : 'assistant', timestamp: index + 20,
      content: Array.from({ length: 10 }, (_, line) => `Historical paragraph ${index}-${line}`).join('\n\n'),
    }))
    window.chatTimeline.showConversation({ id: 'alpha', title: 'Parent', created_at: 1, updated_at: 2, messages: [
      { id: 'question', role: 'user', content: 'Review and verify in parallel', timestamp: 1 },
      { id: 'dispatch', role: 'assistant', content: 'Both checks have started.', timestamp: 2,
        stream_outcome: 'completed', tool_calls: [batch], segments: [
          { id: 'batch-step', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'batch' },
          { id: 'final', kind: 'text', phase: 'answer', order: 1, text: 'Both checks have started.' },
        ],
      },
      ...history,
    ] })
  })
  await page.locator(viewport).evaluate(node => { node.scrollTop = 0 })
  const origin = page.locator('[data-message-id="dispatch"]')
  const group = origin.getByRole('button', { name: /2 subagents|2 个子代理/ })
  await expect(group).toHaveAttribute('aria-expanded', 'false')
  await group.click()
  await expect(group).toHaveAttribute('aria-expanded', 'true')
  await expect(origin.getByText('Review with Pi', { exact: true })).toHaveCount(1)
  await expect(origin.getByText('Verify with Codex', { exact: true })).toHaveCount(1)
  await page.getByRole('button', { name: /第 25 轮|Turn 25\b/ }).click()
  await expect(origin).toHaveCount(0)
  await page.getByRole('button', { name: /第 1 轮|Turn 1\b/ }).click()
  await expect(group).toHaveAttribute('aria-expanded', 'true')
  await expect(origin.getByText('Review with Pi', { exact: true })).toBeVisible()
})

test('opens a child conversation from its Kivio MCP receipt in the chat timeline', async ({ page }) => {
  await page.addInitScript(() => {
    const runtime = { kind: 'external', externalAgentId: 'codex' }
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify([
      {
        id: 'conv_parent', title: 'Kivio parent', created_at: 1, updated_at: 2, revision: 1,
        provider_id: '', model: '', agent_runtime: runtime,
        messages: [
          { id: 'parent-prompt', role: 'user', content: 'Open a separate conversation for the release notes', timestamp: 1 },
          {
            id: 'parent-answer', role: 'assistant', content: 'The release notes conversation is ready.', timestamp: 2,
            stream_outcome: 'completed',
            tool_calls: [{
              id: 'create', name: 'mcp__Kivio-server__tool_call', source: 'external_cli', status: 'success',
              arguments: JSON.stringify({ name: 'kivio_thread_launch', arguments: { title: 'Release notes' } }),
              result_preview: JSON.stringify({ structuredContent: { thread_id: 'conv_release_notes' } }),
            }],
            segments: [
              { id: 'create-step', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: 'create' },
              { id: 'final', kind: 'text', phase: 'answer', order: 1, text: 'The release notes conversation is ready.' },
            ],
          },
        ],
      },
      {
        id: 'conv_release_notes', title: 'Release notes', created_at: 1, updated_at: 1, revision: 1,
        provider_id: '', model: '', agent_runtime: runtime,
        messages: [{ id: 'child-prompt', role: 'user', content: 'Review the release notes draft', timestamp: 1 }],
      },
    ]))
  })
  await page.goto('/#chat')
  await page.getByRole('button', { name: 'Kivio parent', exact: true }).click()
  const child = page.locator(viewport).getByRole('button', { name: /打开 Release notes|Open Release notes/ })
  await expect(child).toBeVisible()
  await child.click()
  await expect(page).toHaveURL(/#chat\/conv_release_notes$/)
  await expect(page.getByText('Review the release notes draft', { exact: true })).toBeVisible()
})

test('keeps the chat column and workspace panel steady while restoring a project conversation', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'no-preference' })
  await page.setViewportSize({ width: 1440, height: 900 })
  await page.addInitScript(() => {
    localStorage.setItem('kivio-chat-workspace-panel', 'true')
    localStorage.setItem('kivio-chat-dev-projects', JSON.stringify([
      { id: 'project', name: 'Project', root_path: 'C:/project', created_at: 1, updated_at: 1 },
    ]))
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify(['alpha', 'bravo'].map(id => ({
      id, title: id, revision: 1, created_at: 1, updated_at: 2, project_id: 'project', folder: 'Project', provider_id: '', model: '',
      agent_runtime: { kind: 'external', externalAgentId: 'codex', externalModel: 'gpt-5.5' },
      messages: [{ id: id + '-question', role: 'user', content: id + ' question', timestamp: 1 }],
    }))))
  })
  await page.goto('/#chat')
  const select = id => page.getByRole('button', { name: id, exact: true }).click()
  const workspace = page.locator('[data-workspace-panel][data-inline]')
  await page.evaluate(async () => {
    const { dockApi } = await import('/src/chat/dock/api.ts')
    dockApi.resolveCwd = async conversationId => {
      if (conversationId === 'alpha' && window.pauseWorkspaceCwd) {
        await new Promise(resolve => { window.finishWorkspaceCwd = resolve })
      }
      return 'C:/project'
    }
    dockApi.availableEditors = async () => ['vscode']
    dockApi.gitBranches = async () => ({ branches: [], remotes: ['origin'], remoteBranches: [], defaultBranch: 'main' })
    dockApi.gitSnapshot = async workdir => ({
      state: { status: 'ready', repoRoot: workdir, head: 'main', upstream: 'origin/main', ahead: 15, behind: 0, stashCount: 0, entries: [] },
      diffStat: { filesChanged: 1, additions: 28, deletions: 0, files: [] },
    })
  })
  const chatLayout = () => page.locator('.chat-main-pane').evaluate(pane => {
    const bounds = selector => {
      const { left, width } = pane.querySelector(selector).getBoundingClientRect()
      return { left, width }
    }
    return { timeline: bounds('.chat-message-list'), composer: bounds('.chat-composer-footer > div') }
  })
  await select('alpha')
  await expect(page.getByText('alpha question', { exact: true })).toBeVisible()
  await select('bravo')
  await expect(page.getByText('bravo question', { exact: true })).toBeVisible()
  const editor = workspace.getByText('用 VS Code 打开', { exact: true })
  const branch = workspace.getByText('main', { exact: true })
  const diff = workspace.getByText('+28', { exact: true })
  await expect(editor).toBeVisible()
  await expect(branch).toBeVisible()
  await expect(diff).toBeVisible()
  await diff.evaluate(stat => Promise.all(
    stat.parentElement.getAnimations().map(animation => animation.finished),
  ))
  const settledLayout = await chatLayout()

  await page.evaluate(async () => {
    window.pauseWorkspaceCwd = true
    window.workspaceAnimations = []
    document.addEventListener('animationstart', event => {
      if (event.target.closest('[data-workspace-panel][data-inline]')) {
        window.workspaceAnimations.push(event.animationName)
      }
    })
    const { chatApi } = await import('/src/chat/api.ts')
    const sync = chatApi.syncConversation
    chatApi.syncConversation = async (...args) => {
      if (args[0] === 'alpha') await new Promise(resolve => { window.finishWorkspaceReplay = resolve })
      return sync(...args)
    }
  })
  await select('alpha')
  await page.waitForFunction(() => window.finishWorkspaceReplay)
  await page.waitForFunction(() => window.finishWorkspaceCwd)
  await expect(page.getByText('alpha question', { exact: true })).toBeVisible()
  expect(await chatLayout()).toEqual(settledLayout)
  await expect(editor).toBeVisible()
  await expect(branch).toBeVisible()
  await expect(diff).toBeVisible()
  await expect(workspace).toHaveAttribute('inert', '')
  await page.evaluate(() => window.finishWorkspaceReplay())
  await expect(page.getByRole('button', { name: '在新窗口打开', exact: true })).toBeEnabled()
  await expect(workspace).toHaveAttribute('inert', '')
  await page.evaluate(() => window.finishWorkspaceCwd())
  await expect(page.getByRole('button', { name: '工作区', exact: true })).toBeEnabled()
  await expect(workspace).not.toHaveAttribute('inert')
  expect(await chatLayout()).toEqual(settledLayout)
  expect(await page.evaluate(() => new Promise(resolve => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve(window.workspaceAnimations)))
  }))).toEqual([])
})

test('keeps the target model and effort visible throughout a conversation switch', async ({ page }) => {
  await page.addInitScript(() => {
    localStorage.setItem('kivio-chat-dev-conversations', JSON.stringify(['alpha', 'bravo'].map(id => ({
      id, title: id, revision: 1, created_at: 1, updated_at: 2, provider_id: '', model: '',
      agent_runtime: { kind: 'external', externalAgentId: 'codex', externalModel: id, externalReasoning: 'high' },
      messages: [{ id: id + '-question', role: 'user', content: id + ' question', timestamp: 1 }],
    }))))
  })
  await page.goto('/#chat')
  await page.getByRole('button', { name: 'alpha', exact: true }).waitFor()
  await page.evaluate(async () => {
    const { chatApi } = await import('/src/chat/api.ts')
    const { externalCliSettingsApi } = await import('/src/api/externalCliSettings.ts')
    const ready = new Promise(resolve => { window.finishDetection = resolve })
    chatApi.detectExternalAgents = async () => {
      if (window.pauseReturn) await ready
      return [{
        id: 'codex', name: 'Codex', available: true, models: [], capabilities: { account: 'native' },
        sandboxOptions: [{ id: 'workspace-write', label: 'Workspace write' }],
      }]
    }
    externalCliSettingsApi.getExternalCliAccount = async () => ({
      agentId: 'codex', checkedAt: 1, windows: [{ name: 'five_hour', usedPercent: 25 }],
    })
    const sync = chatApi.syncConversation
    chatApi.syncConversation = async (...args) => {
      if (window.pauseReturn && args[0] === 'alpha') await new Promise(resolve => { window.finishReplay = resolve })
      return sync(...args)
    }
    chatApi.detectExternalAgentModels = async (_agent, id) => {
      if (window.pauseReturn && id === 'alpha') await new Promise(resolve => { window.finishCatalog = resolve })
      return { models: [{ id, label: 'Model ' + id }], reasoningOptions: [{ id: 'high', label: 'High' }], source: 'probed' }
    }
  })
  const pill = page.locator('.kv-agent-picker > button')
  const select = id => page.getByRole('button', { name: id, exact: true }).click()
  for (const id of ['alpha', 'bravo']) {
    await select(id)
    await expect(pill).toContainText('Model ' + id)
    await expect(pill).toContainText('High')
  }
  await page.evaluate(() => { window.pauseReturn = true })
  await select('alpha')
  await page.waitForFunction(() => window.finishReplay)
  await expect(page.getByText('alpha question', { exact: true })).toBeVisible()
  await expect(pill).toContainText('Model alpha')
  await expect(pill).toContainText('High')
  await expect(page.locator('button[title*="Workspace write"]')).toBeVisible()
  await expect(page.locator('button[title="剩余 75%"]')).toBeVisible()
  await page.evaluate(() => window.finishReplay())
  await page.waitForFunction(() => window.finishCatalog)
  await expect(pill).toContainText('Model alpha')
  await expect(pill).toContainText('High')
  await expect(pill.locator('.reasoning-shimmer-text')).toHaveCount(0)
  await page.evaluate(() => { window.finishCatalog(); window.finishDetection() })
  await expect(pill).toContainText('Model alpha')
})

async function open(page) {
  await page.goto(fixture)
  await page.waitForFunction(() => window.chatTimeline)
}

test('keeps the two most recently visited published HTML pages alive within their conversation', async ({ page }) => {
  await page.addInitScript(() => {
    window.__TAURI_INTERNALS__ = {
      convertFileSrc: path => '/published-page/' + path,
      transformCallback: () => 1,
      unregisterCallback() {},
      invoke: async () => null,
    }
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
  })
  await page.route('**/published-page/**', route => route.fulfill({
    contentType: 'text/html',
    body: '<input aria-label="Notes"><script>parent.postMessage({kivioHtmlPreview:"height",value:200},"*")</script>',
  }))
  await open(page)
  const messages = Array.from({ length: 80 }, (_, i) => {
    const answer = { id: 'reply-' + i, role: 'assistant', timestamp: 2, content: 'Answer ' + i }
    if ([15, 40, 65].includes(i)) {
      answer.tool_calls = [{
        id: 'page', name: 'mcp__Kivio-server__html_render', source: 'external_cli', status: 'completed',
        structured_content: { type: 'html_render', title: 'Page ' + i, height: 200,
          attachmentId: 'htmlrender-12345678-1234-1234-1234-1234567890' + i },
      }]
      answer.segments = [
        { kind: 'tool', phase: 'tool_loop', id: 'page-segment', order: 0, tool_call_id: 'page' },
        { kind: 'text', phase: 'answer', id: 'answer', order: 1, text: answer.content },
      ]
    }
    return [{ id: 'question-' + i, role: 'user', timestamp: 1, content: 'Question ' + i }, answer]
  }).flat()
  const show = (id, messages) => page.evaluate(conversation => chatTimeline.showConversation(conversation), { id, messages })
  await show('conv_html_retention', messages)
  const visit = async i => {
    await page.evaluate(i => chatTimeline.sameSearch('reply-' + i), i)
    await expect(page.locator(`[data-message-id="reply-${i}"]`)).toBeInViewport()
  }
  const frame = i => page.locator(`iframe[title="Page ${i}"]`)
  const notes = i => frame(i).contentFrame().getByRole('textbox', { name: 'Notes' })
  await visit(15)
  await notes(15).fill('first draft')
  await visit(40)
  await notes(40).fill('saved draft')
  await visit(65)
  await notes(65).fill('latest draft')
  await visit(79)
  await expect(frame(15)).toHaveCount(0)
  await show('conv_html_retention', [{ id: 'earlier', role: 'user', timestamp: 0, content: 'Earlier turn' }, ...messages])
  await expect(notes(40)).toHaveValue('saved draft')
  await expect(notes(65)).toHaveValue('latest draft')
  await show('conv_html_fork', messages)
  await expect(page.locator('iframe')).toHaveCount(0)
})

test('keeps the running tool name readable beside a long argument preview', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 })
  await open(page)
  await page.evaluate(() => chatTimeline.beginTool({
    name: 'Check dependencies', argumentsPreview: `{"path":"${'directory/'.repeat(80)}"}`,
  }))
  const header = page.locator('[data-tool-call-cluster] > button')
  const name = header.getByText('Check dependencies', { exact: true })
  await expect(name).toBeInViewport()
  expect(await name.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0)
  await header.click()
  await expect(header).toHaveAttribute('aria-expanded', 'true')
  await expect(page.getByText('Check dependencies', { exact: true })).toBeVisible()
})

test('shows the full command in details when the live JSON preview is truncated', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 })
  await open(page)
  const command = `"C:\\Users\\Test\\pwsh.exe" -Command "Get-Content ${'directory/'.repeat(100)}last-file.txt\nGet-Date"`
  await page.evaluate(command => chatTimeline.beginTool({
    name: 'Bash', argumentsPreview: JSON.stringify({ command }).slice(0, 800) + '…', structuredContent: { command },
  }), command)
  const header = page.getByRole('button', { name: /^Run/ })
  await expect(header.getByText(/^Get-Content directory\//)).toBeInViewport()
  await header.click()
  const details = page.locator('[data-work-scroll]').getByText(/last-file\.txt\s+Get-Date/)
  await expect(details).toBeVisible()
  expect(await details.textContent()).toBe(command)
})

test('keeps an expanded group row in bounds with a long MCP tool name', async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 640 })
  await open(page)
  const name = 'mcp__browser_automation__take_accessibility_snapshot'
  const url = 'https://example.test/report'
  const argumentsPreview = JSON.stringify({ url })
  await page.evaluate(tool => chatTimeline.beginTool(tool), { name, argumentsPreview })
  await page.locator('[data-tool-call-cluster] > button').click()
  const group = page.locator('[data-work-scroll]')
  const row = group.getByRole('button', { name: /^Browser Automation · take_accessibility_snapshot/ })
  await expect(row).toBeInViewport()
  expect(await row.evaluate(el => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await expect(group.getByText(url, { exact: true }).last()).toBeVisible()
})

async function readingPosition(page) {
  return page.locator(viewport).evaluate(view => {
    const bounds = view.getBoundingClientRect()
    const paragraph = [...view.querySelectorAll('[data-message-id=active-assistant] p')].find(element => {
      const rect = element.getBoundingClientRect()
      return rect.bottom > bounds.top && rect.top < bounds.bottom
    })
    return {
      paragraph: paragraph?.textContent,
      top: paragraph ? paragraph.getBoundingClientRect().top - bounds.top : null,
      gap: view.scrollHeight - view.clientHeight - view.scrollTop,
    }
  })
}

test('opens a search hit in its conversation and shows the matched model tab', async ({ page }) => {
  await open(page)
  await page.evaluate(() => chatTimeline.crossSearch())
  await page.waitForFunction(() => chatTimeline.events.some(event => event[0] === 'waiting'))
  await expect(page.locator('[data-message-id=alpha-answer-13]')).toBeInViewport()
  await page.evaluate(() => chatTimeline.resolveSearch())
  await expect(page.locator('[data-message-id=beta-answer-0]')).toBeInViewport()
  await expect(page.locator('[data-message-id=beta-answer-0]')).toHaveClass(/kv-search-focus-flash/)
  await page.evaluate(() => chatTimeline.sameSearch('group-answer-b'))
  await expect(page.getByText('Second answer with the search term')).toBeInViewport()
  await expect(page.locator('[data-message-id=group-answer-b]')).toHaveClass(/kv-search-focus-flash/)
  await page.getByRole('button', { name: 'Model One' }).click()
  await expect(page.getByText('First answer without the target')).toBeInViewport()
})

test('reveals a reasoning hit and falls back to the end when a search hit was deleted', async ({ page }) => {
  await open(page)
  await page.evaluate(() => chatTimeline.sameSearch('alpha-answer-0', true))
  await expect(page.getByText('Only the reasoning contains this phrase.')).toBeInViewport()
  await page.evaluate(() => chatTimeline.crossSearch('deleted-message-id'))
  await page.waitForFunction(() => chatTimeline.events.some(event => event[0] === 'waiting'))
  await page.evaluate(() => chatTimeline.resolveSearch())
  await expect(page.locator('[data-message-id=beta-answer-13]')).toBeInViewport()
  await expect.poll(async () => (await readingPosition(page)).gap).toBeLessThanOrEqual(2)
  await page.evaluate(() => chatTimeline.switchTo('alpha'))
  await expect(page.locator('[data-message-id=alpha-answer-0]').getByRole('button', { name: /^Worked/ }))
    .toHaveAttribute('aria-expanded', 'false')
})

for (const change of ['resize while away', 'settle here', 'settle while away']) {
  test(`keeps the visible live paragraph when readers ${change}`, async ({ page }) => {
    await open(page)
    await page.evaluate(process => chatTimeline.beginLong(process), change !== 'resize while away')
    await expect.poll(async () => (await readingPosition(page)).gap).toBeLessThanOrEqual(2)
    await expect(page.locator('[data-message-id=active-assistant]')).toContainText('Live paragraph 115')
    await page.mouse.move(18, 480)
    await page.mouse.wheel(0, -1300)
    await expect(page.getByRole('button', { name: '回到底部' })).toBeVisible()
    await expect.poll(async () => (await readingPosition(page)).gap).toBeGreaterThan(1000)
    const before = await readingPosition(page)
    expect(before.paragraph).toMatch(/^Live paragraph /)
    if (change !== 'settle here') {
      await page.evaluate(() => chatTimeline.switchTo('beta'))
      await expect(page.locator('[data-message-id=beta-answer-13]')).toBeInViewport()
    }
    if (change === 'resize while away') {
      await page.evaluate(() => chatTimeline.resize())
      await expect(page.locator('.chat-main-pane')).toHaveCSS('width', '740px')
    } else {
      await page.evaluate(() => { chatTimeline.finish(); chatTimeline.persist() })
    }
    if (change !== 'settle here') await page.evaluate(() => chatTimeline.switchTo('alpha'))
    if (change !== 'resize while away') {
      await expect(page.locator('[data-message-id=active-assistant]')).toHaveAttribute('data-chat-message-list-item', 'message')
    }
    await expect.poll(async () => (await readingPosition(page)).paragraph).toBe(before.paragraph)
    const after = await readingPosition(page)
    expect(after.gap).toBeGreaterThan(1000)
    expect(Math.abs(after.top - before.top)).toBeLessThanOrEqual(2)
  })
}

for (const transition of ['completion', 'stop and resume']) {
  test(`preserves the visible Work paragraph across ${transition}`, async ({ page }) => {
    await open(page)
    await page.evaluate(() => chatTimeline.beginLong(true))
    const live = page.locator('[data-message-id=active-assistant]')
    await expect(live).toContainText('Live paragraph 115')
    // Measure the reading position after the entrance transform stops moving the paragraph.
    await live.evaluate(row => Promise.all(row.getAnimations({ subtree: true })
      .filter(animation => animation.animationName === 'chat-motion-bubble-in')
      .map(animation => animation.finished)))
    await page.mouse.move(18, 480)
    await page.mouse.wheel(0, -1300)
    await expect(page.getByRole('button', { name: '回到底部' })).toBeVisible()
    const view = page.locator(viewport)
    await view.evaluate(element => {
      const target = [...element.querySelectorAll('p')].find(paragraph =>
        paragraph.textContent.startsWith('Long step paragraph 12:'))
      element.scrollTop += target.getBoundingClientRect().top - element.getBoundingClientRect().top + 11
    })
    await expect.poll(async () => (await readingPosition(page)).paragraph).toMatch(/^Long step paragraph 12:/)
    const before = await readingPosition(page)
    async function expectRestored() {
      await expect(view).not.toHaveClass(/is-navigator-locking/)
      await expect(async () => {
        const after = await readingPosition(page)
        expect(after.paragraph).toBe(before.paragraph)
        expect(Math.abs(after.top - before.top)).toBeLessThanOrEqual(2)
      }).toPass({ timeout: 5_000 })
    }
    if (transition === 'completion') {
      await page.evaluate(() => { chatTimeline.finish(); chatTimeline.persist() })
      await expect(page.locator('[data-message-id=active-assistant]')).toHaveAttribute('data-chat-message-list-item', 'message')
      await expectRestored()
      const worked = live.getByRole('button', { name: /^Worked/ })
      await expect(worked).toContainText('Worked for 2.5s')
      await expect(worked).toHaveAttribute('aria-expanded', 'true')
      await page.getByRole('button', { name: '回到底部' }).click()
      await expect(worked).toHaveAttribute('aria-expanded', 'false')
    } else {
      await page.evaluate(() => chatTimeline.freeze())
      await expectRestored()
      await page.evaluate(() => chatTimeline.switchTo('beta'))
      await expect(page.locator('[data-message-id=beta-answer-13]')).toBeInViewport()
      await page.evaluate(() => { chatTimeline.resume(); chatTimeline.switchTo('alpha') })
      await expectRestored()
    }
  })
}

test('keeps the current question and previous answer after switching chats', async ({ page }) => {
  await open(page)
  await page.evaluate(() => chatTimeline.prompt())
  await page.getByRole('option', { name: /^(\d+ )?First answer$/ }).click()
  await expect(page.getByRole('listbox', { name: 'Second question' })).toBeVisible()
  await page.evaluate(() => chatTimeline.switchTo('beta'))
  await expect(page.getByRole('listbox')).toHaveCount(0)
  await page.evaluate(() => chatTimeline.switchTo('alpha'))
  await expect(page.getByRole('listbox', { name: 'Second question' })).toBeVisible()
  await page.getByRole('button', { name: '上一题' }).click()
  await expect(page.getByRole('option', { name: /^(\d+ )?First answer$/ })).toHaveAttribute('aria-selected', 'true')
  await page.evaluate(() => { chatTimeline.resolvePrompt(); chatTimeline.prompt('second-prompt') })
  await expect(page.getByRole('listbox', { name: 'First question' })).toBeVisible()
  await expect(page.getByRole('option', { name: /^(\d+ )?First answer$/ })).toHaveAttribute('aria-selected', 'false')
})

test('keeps an answer in flight across chat switches and permits retry after failure', async ({ page }) => {
  await open(page)
  await page.evaluate(() => chatTimeline.promptWithDeferredAnswer())
  await page.getByRole('option', { name: /Option one/ }).click()
  await page.waitForFunction(() => pendingAnswers.length === 1)
  await page.evaluate(() => chatTimeline.switchTo('beta'))
  await expect(page.getByRole('listbox')).toHaveCount(0)
  await page.evaluate(() => chatTimeline.switchTo('alpha'))
  const option = page.getByRole('option', { name: /Option two/ })
  await expect(option).toBeDisabled()
  await page.evaluate(() => pendingAnswers[0].reject(new Error('Answer could not be sent')))
  await expect(page.getByText('Answer could not be sent')).toBeVisible()
  await option.click()
  await page.waitForFunction(() => pendingAnswers.length === 2)
  await page.evaluate(() => pendingAnswers[1].resolve())
  await expect(page.getByRole('listbox')).toHaveCount(0)
})

for (const history of [
  { label: 'Single', conversation: 'alpha', other: 'beta', message: 'alpha-answer-13', workTitle: 'Worked for ≈1s' },
  { label: 'Grouped', conversation: 'beta', other: 'alpha', message: 'group-answer-a', workTitle: 'Worked' },
]) {
  test(`keeps manually opened Work and tool details in ${history.label.toLowerCase()} history`, async ({ page }) => {
    await page.goto(`${fixture}?history-work`)
    await page.waitForFunction(() => window.chatTimeline)
    const row = page.locator(`[data-message-id=${history.message}]`)
    if (history.conversation === 'beta') {
      await page.evaluate(() => { chatTimeline.switchTo('beta'); return chatTimeline.sameSearch('group-answer-a') })
      await expect(row).toHaveClass(/kv-search-focus-flash/)
      await expect(page.locator(viewport)).not.toHaveClass(/is-navigator-locking/)
    }
    const worked = row.getByRole('button', { name: /^Worked/ })
    await expect(worked.getByText(history.workTitle, { exact: true })).toBeVisible()
    await expect(worked).toHaveAttribute('aria-expanded', 'false')
    await worked.click()
    await row.locator('[data-tool-call-cluster] button[data-chat-disclosure]').first().click()
    await row.locator('[data-work-scroll] button[data-chat-disclosure]').first().click()
    const output = row.getByText(`${history.label} tool result 1`, { exact: true })
    await expect(output).toBeVisible()
    async function switchAwayAndBack() {
      await page.evaluate(id => chatTimeline.switchTo(id), history.other)
      await expect(row).toHaveCount(0)
      await page.evaluate(id => chatTimeline.switchTo(id), history.conversation)
    }
    await switchAwayAndBack()
    await expect(worked).toHaveAttribute('aria-expanded', 'true')
    await expect(output).toBeVisible()
    await worked.click()
    await switchAwayAndBack()
    await expect(worked).toHaveAttribute('aria-expanded', 'false')
  })
}

test('a resumed timeline shows the model change above its question and one interruption after the answer', async ({ page }) => {
  await open(page)
  await page.setViewportSize({ width: 390, height: 640 })
  await page.evaluate(() => {
    const from = { provider: 'cli:claude', provider_name: 'Claude', model: 'opus', model_name: 'Opus 5.5', effort: 'high' }
    const to = { ...from, model: 'sonnet', model_name: 'Sonnet 5.5', effort: 'medium' }
    chatTimeline.showConversation({
      id: 'branch', forked_from: { conversation_id: 'alpha', message_id: 'excluded', display_after_message_id: 'a', title: 'Source' }, messages: [
        { id: 'q', role: 'user', timestamp: 1, content: 'Review the change', turn_model: { previous: from, current: to } },
        { id: 'a', role: 'assistant', timestamp: 2, content: 'Partial reply', stream_outcome: 'cancelled' },
        { id: 'next', role: 'user', timestamp: 3, content: 'Continue', turn_model: {
          previous: to, current: { ...to, effort: 'xhigh' },
        } },
      ],
    })
  })
  const switches = page.getByRole('separator', { name: '模型设置变更' })
  await expect(switches).toHaveCount(2)
  await expect(switches.first()).toHaveAttribute('title', 'Opus 5.5 High → Sonnet 5.5 Medium')
  await expect(switches.last()).toHaveAttribute('title', 'Medium → XHigh')
  const interrupted = page.getByRole('separator', { name: 'Run interrupted' })
  await expect(interrupted).toHaveCount(1)
  const box = locator => locator.boundingBox()
  expect((await box(switches.first())).y).toBeLessThan((await box(page.getByText('Review the change'))).y)
  expect((await box(interrupted)).y).toBeGreaterThan((await box(page.getByText('Partial reply'))).y)
  expect((await box(interrupted)).y).toBeLessThan((await box(switches.last())).y)
  const source = page.getByRole('button', { name: '分叉自对话 · Source' })
  expect((await box(source)).y).toBeGreaterThan((await box(interrupted)).y)
  expect((await box(source)).y).toBeLessThan((await box(switches.last())).y)
  await source.click()
  await expect(page.locator('[data-message-id=alpha-answer-13]')).toBeInViewport()
})

test('changing providers with the same model shows both provider names once', async ({ page }) => {
  await open(page)
  await page.evaluate(() => {
    const from = { provider: 'a', provider_name: 'Team A', model: 'shared', effort: 'high' }
    chatTimeline.showConversation({ id: 'providers', messages: [
      { id: 'old', role: 'user', content: 'Older question without a saved model', timestamp: 1 },
      { id: 'admitted', role: 'user', content: 'Use the second account', timestamp: 2, turn_model: {
        previous: from, current: { ...from, provider: 'b', provider_name: 'Team B' },
      } },
    ] })
  })
  const change = page.getByRole('separator', { name: '模型设置变更' })
  await expect(change).toHaveCount(1)
  await expect(change).toHaveAttribute('title', 'Team A shared → Team B shared')
})

test('only an active compaction sweeps, including when the last message already has a boundary', async ({ page }) => {
  await open(page)
  const conversation = {
    id: 'compaction', messages: [{ id: 'a', role: 'assistant', timestamp: 1, content: '已整理好对话记录。' }],
    context_state: { compaction_boundaries: [
      { id: 'first', display_after_message_id: 'a', token_estimate_before: 12000, token_estimate_after: 3000 },
    ] },
  }
  await page.evaluate(c => chatTimeline.showConversation({ ...c, compacting: true }), conversation)
  const active = page.getByRole('status', { name: '压缩中' })
  const completed = page.getByRole('separator', { name: '上下文压缩边界' })
  await expect(active).toBeInViewport()
  await expect(completed).toContainText('12.0k → 3.0k')

  const animations = row => row.evaluate(el => el.getAnimations({ subtree: true }).map(a => ({
    running: a.playState, target: a.effect.target.getAttribute('aria-hidden'),
  })))
  await expect.poll(() => animations(active)).toEqual([{ running: 'running', target: 'true' }])
  const position = () => active.locator('.chat-compaction-highlight').evaluate(el => getComputedStyle(el).maskPosition)
  const initial = await position()
  await expect.poll(position).not.toBe(initial)
  expect(await animations(completed)).toEqual([])

  for (const media of [{ reducedMotion: 'reduce' }, { reducedMotion: 'no-preference', forcedColors: 'active' }]) {
    await page.emulateMedia(media)
    await expect(active).toBeVisible()
    await expect.poll(() => animations(active)).toEqual([])
  }

  await page.emulateMedia({ forcedColors: 'none' })
  conversation.context_state.compaction_boundaries.push({
    id: 'second', display_after_message_id: 'a', token_estimate_before: 3000, token_estimate_after: 800,
  })
  await page.evaluate(c => chatTimeline.showConversation(c), conversation)
  await expect(active).toHaveCount(0)
  await expect(completed.last()).toContainText('3.0k → 800')
  expect(await animations(completed.last())).toEqual([])
})

test('shows project conversation marks through background completion, failure and retry', async ({ page }) => {
  await page.addInitScript(() => {
    const key = 'kivio-chat-dev-conversations'
    if (localStorage.getItem(key)) return
    localStorage.setItem('kivio-chat-dev-projects', JSON.stringify([
      { id: 'status-project', name: '状态验收项目', created_at: 1, updated_at: 1 },
    ]))
    localStorage.setItem(key, JSON.stringify(['status-current', 'status-other'].map((id, index) => ({
      id, title: index === 0 ? '生成状态验收' : '另一条对话',
      provider_id: 'demo', model: 'dev-model', project_id: 'status-project',
      agent_runtime: { kind: 'native' }, revision: 1, created_at: 1, updated_at: 1,
      messages: [{ id: id + '-first', role: 'user', content: '先前的问题', timestamp: 1 }],
    }))))
  })
  await page.goto('/#chat/status-current')
  await page.getByRole('button', { name: '项目', exact: true }).click()
  const row = page.getByRole('button', { name: '生成状态验收', exact: true })
  const other = page.getByRole('button', { name: '另一条对话', exact: true })
  const mark = page.locator('[data-reorder-id="status-current"] .kv-run-mark')
  await expect(row).toBeVisible()

  const controlReplies = () => page.evaluate(async () => {
    const { chatApi } = await import('/src/chat/api.ts')
    const send = chatApi.sendMessage
    chatApi.sendMessage = (...args) => new Promise((resolve, reject) => {
      window.finishStatusReply = (fail) => {
        delete window.finishStatusReply
        if (fail) reject(new Error('模型调用失败'))
        else send(...args).then(resolve, reject)
      }
    })
  })
  const startReply = async () => {
    const editor = page.locator('[contenteditable=true]').last()
    await editor.fill('测试回复状态')
    await editor.press('Enter')
    await expect(mark).toHaveAttribute('data-running', '')
    await page.waitForFunction(() => window.finishStatusReply)
  }
  const markColor = () => mark.evaluate(el => getComputedStyle(el, '::before').backgroundColor)
  const themeColor = name => page.evaluate(name => {
    const el = document.createElement('span')
    el.style.color = `var(${name})`
    document.body.append(el)
    const color = getComputedStyle(el).color
    el.remove()
    return color
  }, name)

  await controlReplies()
  await startReply()
  await other.click()
  await expect(page).toHaveURL(/status-other$/)
  await page.evaluate(() => window.finishStatusReply(false))
  await expect(row).toHaveAccessibleDescription('New reply, unread')
  await expect.poll(markColor).toBe(await themeColor('--color-blue-500'))
  await page.reload()
  await expect(row).toHaveAccessibleDescription('New reply, unread')
  await row.click()
  await expect(page).toHaveURL(/status-current$/)
  await expect(page.getByText(/这是浏览器预览模式的本地回复/)).toBeVisible()
  await expect(mark).not.toHaveAttribute('data-mark')

  await controlReplies()
  await startReply()
  await page.evaluate(() => window.finishStatusReply(true))
  await expect(row).toHaveAccessibleDescription('Reply failed')
  await expect.poll(markColor).toBe(await themeColor('--danger'))
  await startReply()
  await page.evaluate(() => window.finishStatusReply(false))
  await expect(mark).not.toHaveAttribute('data-running')
  await expect(mark).not.toHaveAttribute('data-mark')
})

test('retries a saved 429 failure from below its error card', async ({ page }) => {
  const id = 'retry-saved-failure'
  const question = '重试时用同一个问题'
  const detail = '429 Too Many Requests (attempt 3/3)'
  await page.addInitScript(({ id, question, detail }) => {
    const key = 'kivio-chat-dev-conversations'
    if (localStorage.getItem(key)) return
    localStorage.setItem(key, JSON.stringify([{
      id, title: '限流重试验收', revision: 1, created_at: 1, updated_at: 2,
      provider_id: 'demo', model: 'dev-model', agent_runtime: { kind: 'builtin' },
      messages: [
        { id: 'question', role: 'user', content: question, timestamp: 1 },
        { id: 'failed', role: 'assistant', content: '', timestamp: 2, stream_outcome: 'error',
          degraded: { kind: 'rate_limited', reason: '模型服务限流', detail, text: '' } },
      ],
    }]))
  }, { id, question, detail })
  await page.goto('/#chat/' + id)

  const errorRow = page.locator('[data-chat-message-list-item=error]')
  const card = errorRow.getByRole('status')
  const retry = errorRow.getByRole('button', { name: '重试', exact: true })
  await expect(card).toContainText(detail)
  await expect(retry).toBeVisible()
  const cardBounds = await card.boundingBox()
  expect((await retry.boundingBox()).y).toBeGreaterThanOrEqual(cardBounds.y + cardBounds.height)

  await retry.click()
  await expect(page.getByText(`（重新生成预览）${question}`, { exact: true })).toBeVisible()
  await expect(page.getByText(question, { exact: true })).toHaveCount(1)
  await expect(errorRow).toHaveCount(0)
})

test('switches agents in a populated conversation and keeps one handoff at its original position', async ({ page }) => {
  const id = 'conv_agent_handoff'
  await page.addInitScript(id => {
    const key = 'kivio-chat-dev-conversations'
    if (localStorage.getItem(key)) return
    localStorage.setItem(key, JSON.stringify([{
      id, title: '交接验收', revision: 1, created_at: 1, updated_at: 2,
      provider_id: 'demo', model: 'chat-model',
      agent_runtime: { kind: 'external', externalAgentId: 'codex', externalModel: 'source-model' },
      messages: [
        { id: 'q', role: 'user', content: '项目代号是蓝鹭。', timestamp: 1 },
        { id: 'a', role: 'assistant', content: '记下了，代号是蓝鹭。', timestamp: 2 },
      ],
    }]))
  }, id)
  await page.goto('/#chat/' + id)
  const source = page.getByText('记下了，代号是蓝鹭。', { exact: true })
  await expect(source).toBeVisible()
  const picker = page.locator('.kv-agent-picker > button').first()
  await picker.click()
  await page.getByRole('radio', { name: 'Kivio Agent', exact: true }).click()
  const pending = page.getByRole('separator', { name: /^待交接上下文/ })
  await expect(pending).toContainText('source-model')
  // A different selection before sending replaces the destination in the same row.
  await page.getByRole('radio', { name: 'Kivio Chat', exact: true }).click()
  await expect(pending).toHaveCount(1)
  await expect(pending).toHaveAccessibleName(/Kivio Chat/)
  await page.reload({ waitUntil: 'domcontentloaded' })
  await expect(pending).toBeVisible()
  const editor = page.locator('[contenteditable=true]').last()
  await editor.fill('项目代号是什么？')
  await editor.press('Enter')
  const handoff = page.getByRole('separator', { name: /^上下文交接/ })
  await expect(handoff).toHaveCount(1)
  await expect(pending).toHaveCount(0)
  await expect(handoff).toHaveAccessibleName(/Kivio Chat/)
  const followup = page.getByText('项目代号是什么？', { exact: true })
  await expect(followup).toBeVisible()
  expect((await handoff.boundingBox()).y).toBeGreaterThan((await source.boundingBox()).y)
  expect((await handoff.boundingBox()).y).toBeLessThan((await followup.boundingBox()).y)
})
