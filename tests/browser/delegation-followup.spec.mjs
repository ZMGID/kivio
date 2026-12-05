import { expect, test } from '@playwright/test'

for (const agent of ['claude', 'codex', 'opencode', 'gemini', 'kimi', 'pi', 'hermes', 'grok', 'dsh', 'antigravity', 'kivio']) {
  test(`${agent} follow-up updates the parent timeline and workspace together`, async ({ page }) => {
    await page.addInitScript(agent => {
      localStorage.setItem('kivio-chat-workspace-panel', 'true')
      const original = {
        taskId: 'dispatch-job', threadId: 'child', parentMessageId: 'dispatch', title: 'Review with ' + agent, runtime: agent,
        status: 'interrupted', result: null, error: 'The chat turn stopped', activity: null,
        waitingForInput: false, model: null, createdAt: 1, startedAt: 2, finishedAt: 3,
      }
      let child = original
      const sibling = { ...original, taskId: 'sibling-job', threadId: 'sibling', title: 'Sibling' }
      const callbacks = new Map()
      let delegationChanged
      window.__TAURI_INTERNALS__ = {
        transformCallback(callback) {
          const id = callbacks.size + 1
          callbacks.set(id, callback)
          return id
        },
        async invoke(command, args = {}) {
          if (command === 'plugin:event|listen') {
            if (args.event === 'chat-delegation-changed') delegationChanged = callbacks.get(args.handler)
            return args.handler
          }
          if (command === 'chat_get_delegation_projection') return { children: [child, sibling], parent: null }
          if (command === 'chat_subagent_snapshot') return { agents: [], runningCount: 0 }
          if (command === 'chat_list_background_tasks') return []
          return null
        },
      }
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
      window.setFollowupStatus = ({ status, taskId }) => {
        child = {
          ...original, currentTaskId: taskId, status, startedAt: 4,
          error: status === 'failed' ? 'Follow-up connection failed' : null,
          finishedAt: status === 'running' ? null : 5, result: status === 'completed' ? 'Follow-up finished' : null,
        }
        delegationChanged({ event: 'chat-delegation-changed', payload: ['alpha'] })
      }
    }, agent)
    await page.goto('/scripts/fixtures/chat-timeline.html?workspace')
    await page.waitForFunction(() => Boolean(window.chatTimeline))
    await page.evaluate(() => window.chatTimeline.showConversation({
      id: 'alpha', messages: [
        { id: 'request', role: 'user', content: 'Start both agents', timestamp: 1 },
        { id: 'dispatch', role: 'assistant', content: 'Dispatched', timestamp: 2 },
      ],
    }))
    const card = page.locator('[data-message-id="dispatch"] [data-subagent-group]')
    await card.getByRole('button', { name: /2 subagents|2 个子代理/ }).click()
    const title = 'Review with ' + agent
    const row = card.getByRole('button', { name: title, exact: true })
    const workspace = page.locator('[data-workspace-panel]')
    const finished = workspace.locator('details').filter({ has: page.locator('summary', { hasText: 'Finished' }) })
    await expect(row).toContainText('The chat turn stopped')
    await expect(finished.locator('summary')).toHaveText('Finished · 2')
    await finished.locator('summary').click()
    await expect(finished.getByText(title, { exact: true })).toBeVisible()

    for (const outcome of ['failed', 'completed']) {
      const taskId = 'followup-' + outcome
      await page.evaluate(update => window.setFollowupStatus(update), { status: 'running', taskId })
      await expect(row.locator('.kv-agent-status')).toHaveAttribute('data-state', 'running')
      await expect(row).not.toContainText(/The chat turn stopped|Follow-up connection failed/)
      await expect(workspace.getByText('1 running', { exact: true })).toBeVisible()
      await expect(workspace.locator('.kv-agent-list-row').filter({ hasText: title }).locator('.kv-agent-status')).toHaveAttribute('data-state', 'running')
      await expect(finished.getByText(title, { exact: true })).toHaveCount(0)
      await expect(finished.getByText('Sibling', { exact: true })).toBeVisible()

      await page.evaluate(update => window.setFollowupStatus(update), { status: outcome, taskId })
      await expect(row).toContainText(outcome === 'failed' ? 'Follow-up connection failed' : 'Follow-up finished')
      await expect(finished.locator('summary')).toHaveText('Finished · 2')
      await expect(finished.locator('.kv-agent-list-row').filter({ hasText: title }).locator('.kv-agent-status')).toHaveAttribute('data-state', outcome)
      await expect(workspace.getByText('1 running', { exact: true })).toHaveCount(0)
    }
  })
}
