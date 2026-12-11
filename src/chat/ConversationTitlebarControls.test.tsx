import { fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { ConversationTitlebarControls } from './ConversationTitlebarControls'
import { ChatDockTabContext } from './dock/dockPreview'
import { setBotsSnapshotLocal } from './bots/botsStore'
import type { BotSummary } from '../api/botContracts'
import { chatApi } from './api'

vi.mock('./api', () => ({ chatApi: { getBranches: vi.fn() } }))

vi.mock('./AgentModelPicker', () => ({
  AgentModelPicker: ({ agentRuntime, locked }: { agentRuntime: { kind: string }; locked: boolean }) => (
    <div data-testid="agent-model-picker" data-kind={agentRuntime.kind} data-locked={String(locked)} />
  ),
}))
vi.mock('./PermissionPicker', () => ({
  PermissionPicker: () => <div data-testid="permission" />,
}))
vi.mock('./ExternalCliAccount', () => ({
  ExternalCliAccount: () => <div data-testid="external-cli-account" />,
}))
vi.mock('./dock/WorkspaceActionsMenu', () => ({
  WorkspaceActionsMenu: () => <div data-testid="workspace-panel" />,
}))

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
  needsYouCount: 2,
  workingCount: 0,
  waitingCount: 0,
  unseenItemActivity: false,
  createdAt: 0,
  updatedAt: 0,
}

afterEach(() => {
  setBotsSnapshotLocal({ bots: [] })
})
const base = {
  conversation: { id: 'c1' },
  runtimeLocked: false,
  usesChatRuntime: false,
  activeProviderId: 'p',
  activeModel: 'm',
  thinkingLevel: null,
  approvalPolicy: 'always_ask',
  dockOpen: false,
  uiLang: 'zh' as const,
  onRuntimeChange: vi.fn(),
  onExternalModelChange: vi.fn(),
  onModelChange: vi.fn(),
  onThinkingLevelChange: vi.fn(),
  onApprovalPolicyChange: vi.fn(),
  onSandboxChange: vi.fn(),
  busy: false,
  onOpenPopout: vi.fn(),
  onToggleDock: vi.fn(),
  workdir: '',
  projectName: null,
  onOpenGitPanel: vi.fn(),
  onOpenTasks: vi.fn(),
}

describe('ConversationTitlebarControls', () => {
  it('keeps history navigation available for the Chat runtime without a workspace panel', async () => {
    vi.mocked(chatApi.getBranches).mockResolvedValue([
      { id: 'b1', label: 'Original', active: true },
      { id: 'b2', label: 'Earlier answer', active: false },
    ])
    const onSwitch = vi.fn().mockResolvedValue(true)
    const { queryByTestId } = render(<ConversationTitlebarControls {...base}
      activeAgentRuntime={{ kind: 'chat' }}
      usesExternalRuntime={false} usesChatRuntime
      historyBranches={{ disabled: false, onSwitch }} />)
    fireEvent.click(await screen.findByRole('button', { name: '历史分支' }))
    fireEvent.click(screen.getByRole('menuitemradio', { name: 'Earlier answer' }))
    expect(onSwitch).toHaveBeenCalledWith('b2')
    expect(queryByTestId('workspace-panel')).toBeNull()
  })

  it('shows the workspace panel for agent chats with or without a project', () => {
    const props = {
      ...base,
      activeAgentRuntime: { kind: 'builtin' },
      usesExternalRuntime: false,
      workdir: '/repo',
    } satisfies Parameters<typeof ConversationTitlebarControls>[0]
    const { queryByTestId, rerender } = render(
      <ConversationTitlebarControls {...props} projectName="Repo" />,
    )
    expect(queryByTestId('workspace-panel')).not.toBeNull()

    rerender(<ConversationTitlebarControls {...props} conversation={{ id: 'no-project' }} projectName={null} />)
    expect(queryByTestId('workspace-panel')).not.toBeNull()
    rerender(<ConversationTitlebarControls {...props} conversation={null} projectName={null} workdir="" />)
    expect(queryByTestId('workspace-panel')).not.toBeNull()
  })

  it('renders one combined agent, model and effort picker for every runtime', () => {
    const { getByTestId, rerender } = render(
      <ConversationTitlebarControls
        {...base}
        activeAgentRuntime={{ kind: 'external', externalAgentId: 'claude' }}
        usesExternalRuntime
        runtimeLocked
      />,
    )
    expect(getByTestId('agent-model-picker')).toHaveAttribute('data-kind', 'external')
    expect(getByTestId('agent-model-picker')).toHaveAttribute('data-locked', 'true')
    rerender(<ConversationTitlebarControls {...base} activeAgentRuntime={{ kind: 'builtin' }} usesExternalRuntime={false} />)
    expect(screen.getAllByTestId('agent-model-picker')).toHaveLength(1)
    expect(getByTestId('agent-model-picker')).toHaveAttribute('data-kind', 'builtin')
    expect(screen.queryByRole('button', { name: '面板' })).toBeNull()
  })

  it('keeps task and history branch entries out of the titlebar', () => {
    const { container, queryByRole } = render(
      <ConversationTitlebarControls {...base} activeAgentRuntime={{ kind: 'builtin' }} usesExternalRuntime={false} />,
    )
    expect(container.querySelector('.lucide-list-checks')).toBeNull()
    expect(queryByRole('button', { name: '历史分支' })).toBeNull()
  })

  it('replaces the model and permission pickers with a clean frameless Bot identity on the left', () => {
    setBotsSnapshotLocal({ bots: [sampleBot] })
    const showDockTab = vi.fn()
    const { container, queryByTestId } = render(
      <ChatDockTabContext.Provider value={showDockTab}>
        <ConversationTitlebarControls
          {...base}
          conversation={{ id: 'conv_xiaod', bot_id: 'bot_xiaod' }}
          activeAgentRuntime={{ kind: 'external', externalAgentId: 'claude' }}
          usesExternalRuntime
        />
      </ChatDockTabContext.Provider>,
    )

    expect(queryByTestId('agent-model-picker')).toBeNull()
    expect(queryByTestId('permission')).toBeNull()
    expect(queryByTestId('external-cli-account')).toBeNull()

    const botTrigger = container.querySelector('[data-bot-titlebar-pill]')
    const workspacePanel = screen.getByTestId('workspace-panel')
    expect(botTrigger).toBeTruthy()
    expect(botTrigger?.textContent).toBe('小D')
    expect(Boolean(botTrigger && (botTrigger.compareDocumentPosition(workspacePanel) & Node.DOCUMENT_POSITION_FOLLOWING))).toBe(true)
    expect(screen.queryByRole('button', { name: '记忆与灵魂' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Bot 设置' })).toBeNull()

    fireEvent.click(screen.getByRole('button', { name: '小D，打开数字员工面板' }))
    expect(showDockTab).toHaveBeenCalledWith('bot_items')
  })

  it('never flashes model or permission pickers while a Bot conversation snapshot is still loading', () => {
    const { container, queryByTestId } = render(
      <ConversationTitlebarControls
        {...base}
        conversation={{ id: 'conv_topic', bot_id: 'bot_loading', title: '临时话题' }}
        activeAgentRuntime={{ kind: 'builtin' }}
        usesExternalRuntime={false}
      />,
    )
    expect(queryByTestId('agent-model-picker')).toBeNull()
    expect(queryByTestId('permission')).toBeNull()
    const fallbackPill = container.querySelector('[data-bot-titlebar-pill]')
    expect(fallbackPill).toBeTruthy()
    expect(fallbackPill?.textContent).toContain('临时话题')
  })
})
