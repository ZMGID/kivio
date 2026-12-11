/**
 * @vitest-environment jsdom
 */
import { render } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { LangContext } from '../../components/i18n'
import type { BotSummary } from '../../api/botContracts'
import { setBotsSnapshotLocal } from '../bots/botsStore'
import type { AgentRuntimeConfig } from '../types'
import { PopoutTitlebar } from './PopoutTitlebar'

vi.mock('../AgentModelPicker', () => ({
  AgentModelPicker: ({ locked }: { locked: boolean }) => <button data-testid="runtime-picker" disabled={locked} />,
}))
vi.mock('../PermissionPicker', () => ({ PermissionPicker: () => <span data-testid="permission-picker" /> }))
vi.mock('../ExternalCliAccount', () => ({ ExternalCliAccount: () => <span data-testid="external-cli-account" /> }))
vi.mock('../dock/WorkspaceActionsMenu', () => ({
  WorkspaceActionsMenu: ({ inlineAllowed }: { inlineAllowed?: boolean }) => (
    <span data-testid="workspace-panel" data-inline={String(inlineAllowed ?? true)} />
  ),
}))

const runtime: AgentRuntimeConfig = { kind: 'builtin' }

const sampleBot: BotSummary = {
  id: 'bot_xiaod',
  slug: 'xiaod',
  name: '小D',
  avatar: { kind: 'mascot', id: 'otter' },
  color: '#1d8f65',
  homePath: '/tmp/bots/xiaod',
  skillsPath: '/tmp/bots/xiaod/skills',
  homeConversationId: 'conv_xiaod',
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
  needsYouCount: 0,
  workingCount: 0,
  waitingCount: 0,
  unseenItemActivity: false,
  createdAt: 0,
  updatedAt: 0,
}

afterEach(() => {
  setBotsSnapshotLocal({ bots: [] })
})

describe('PopoutTitlebar', () => {
  it.each([false, true])('keeps title placement and the empty conversation runtime lock (%s)', (locked) => {
    const { container } = render(
      <LangContext.Provider value="zh">
        <PopoutTitlebar
          conversation={{
            id: 'c1',
            runtime_locked: locked,
            revision: 1,
            title: '商品图片批量生成工作流搭建',
            provider_id: 'p',
            model: 'm',
            messages: [],
            created_at: 0,
            updated_at: 0,
          }}
          runtime={runtime}
          usesExternalRuntime={false}
          approvalPolicy="readonly_auto_sensitive_confirm"
          onRuntimeChange={() => {}}
          onModelChange={() => {}}
          onExternalModelChange={() => {}}
          onThinkingLevelChange={() => {}}
          onApprovalPolicyChange={() => {}}
          onSandboxChange={() => {}}
          busy={false}
          workdir=""
          projectName={null}
          lang="zh"
        />
      </LangContext.Provider>,
    )
    expect(container.querySelector('[data-testid="runtime-picker"]')).toHaveProperty('disabled', locked)
    const pills = container.querySelector('[data-popout-pills]')
    const title = container.querySelector('[data-popout-title]')
    expect(pills).toBeTruthy()
    expect(title?.textContent).toBe('商品图片批量生成工作流搭建')
    expect(title).toHaveAttribute('data-tauri-drag-region')
    expect(Boolean(pills && title && (pills.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING))).toBe(true)
    expect(container.querySelector('[data-testid="workspace-panel"]')).not.toBeNull()
  })

  it.each([null, 'Repo'])('offers the workspace popover with or without a project (project: %s)', (projectName) => {
    const { queryByTestId } = render(
      <LangContext.Provider value="zh">
        <PopoutTitlebar
          conversation={{ id: 'c1', revision: 1, title: 't', provider_id: 'p', model: 'm', messages: [], created_at: 0, updated_at: 0 }}
          runtime={runtime}
          usesExternalRuntime={false}
          approvalPolicy="readonly_auto_sensitive_confirm"
          onRuntimeChange={() => {}}
          onModelChange={() => {}}
          onExternalModelChange={() => {}}
          onThinkingLevelChange={() => {}}
          onApprovalPolicyChange={() => {}}
          onSandboxChange={() => {}}
          busy={false}
          workdir="/repo"
          projectName={projectName}
          lang="zh"
        />
      </LangContext.Provider>,
    )
    expect(queryByTestId('workspace-panel')).toHaveAttribute('data-inline', 'false')
  })

  it('shows the Bot pill instead of model and permission pickers for Bot conversations', () => {
    setBotsSnapshotLocal({ bots: [sampleBot] })
    const { container, rerender } = render(
      <LangContext.Provider value="zh">
        <PopoutTitlebar
          conversation={{
            id: 'conv_xiaod',
            bot_id: 'bot_xiaod',
            revision: 1,
            title: '小D',
            provider_id: 'p',
            model: 'm',
            messages: [],
            created_at: 0,
            updated_at: 0,
          }}
          runtime={{ kind: 'external', externalAgentId: 'claude' }}
          usesExternalRuntime
          approvalPolicy="readonly_auto_sensitive_confirm"
          onRuntimeChange={() => {}}
          onModelChange={() => {}}
          onExternalModelChange={() => {}}
          onThinkingLevelChange={() => {}}
          onApprovalPolicyChange={() => {}}
          onSandboxChange={() => {}}
          busy={false}
          workdir="/tmp/bots/xiaod"
          projectName={null}
          lang="zh"
        />
      </LangContext.Provider>,
    )

    expect(container.querySelector('[data-testid="runtime-picker"]')).toBeNull()
    expect(container.querySelector('[data-testid="permission-picker"]')).toBeNull()
    expect(container.querySelector('[data-testid="external-cli-account"]')).toBeNull()
    expect(container.querySelector('[data-bot-titlebar-pill]')?.textContent).toContain('小D')
    expect(container.querySelector('[data-popout-title]')).toBeNull()

    rerender(
      <LangContext.Provider value="zh">
        <PopoutTitlebar
          conversation={{
            id: 'conv_xiaod_topic',
            bot_id: 'bot_xiaod',
            revision: 1,
            title: '合同排版需求',
            provider_id: 'p',
            model: 'm',
            messages: [],
            created_at: 0,
            updated_at: 0,
          }}
          runtime={runtime}
          usesExternalRuntime={false}
          approvalPolicy="readonly_auto_sensitive_confirm"
          onRuntimeChange={() => {}}
          onModelChange={() => {}}
          onExternalModelChange={() => {}}
          onThinkingLevelChange={() => {}}
          onApprovalPolicyChange={() => {}}
          onSandboxChange={() => {}}
          busy={false}
          workdir="/tmp/bots/xiaod"
          projectName={null}
          lang="zh"
        />
      </LangContext.Provider>,
    )
    expect(container.querySelector('[data-bot-titlebar-pill]')?.textContent).toContain('小D')
    expect(container.querySelector('[data-popout-title]')?.textContent).toBe('合同排版需求')
  })

  it('renders a graceful fallback Bot pill when a Bot conversation snapshot has not loaded yet', () => {
    const { container } = render(
      <LangContext.Provider value="zh">
        <PopoutTitlebar
          conversation={{
            id: 'conv_missing_bot',
            bot_id: 'bot_missing',
            revision: 1,
            title: '历史任务',
            provider_id: 'p',
            model: 'm',
            messages: [],
            created_at: 0,
            updated_at: 0,
          }}
          runtime={runtime}
          usesExternalRuntime={false}
          approvalPolicy="readonly_auto_sensitive_confirm"
          onRuntimeChange={() => {}}
          onModelChange={() => {}}
          onExternalModelChange={() => {}}
          onThinkingLevelChange={() => {}}
          onApprovalPolicyChange={() => {}}
          onSandboxChange={() => {}}
          busy={false}
          workdir="/tmp/bots/missing"
          projectName={null}
          lang="zh"
        />
      </LangContext.Provider>,
    )
    expect(container.querySelector('[data-testid="runtime-picker"]')).toBeNull()
    expect(container.querySelector('[data-testid="permission-picker"]')).toBeNull()
    expect(container.querySelector('[data-bot-titlebar-pill]')?.textContent).toContain('数字员工')
    expect(container.querySelector('[data-popout-title]')?.textContent).toBe('历史任务')
  })
})
