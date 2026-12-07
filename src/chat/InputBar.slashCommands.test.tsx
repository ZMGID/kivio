import { render } from '../test/renderWithNotices'
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { InputBar } from './InputBar'
import { setBotsSnapshotLocal } from './bots/botsStore'
import { clearComposerPluginsLocal, type ComposerPluginItem } from './composerPluginsStore'
import { getComposerDraft, setComposerDraft } from './composerDraft'
import { dockApi } from './dock/api'
import type { ExternalCliSlashCommandDto } from './externalCliSlashCommands'
import { useState } from 'react'
import type { AgentPlanMode, PendingAttachment } from './types'

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }))
vi.mock('@tauri-apps/api/webview', () => ({ getCurrentWebview: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }) }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onFocusChanged: () => Promise.resolve(() => {}) }) }))
vi.mock('../api/tauri', () => ({ api: {}, isTauriRuntime: () => false }))
const cli = vi.hoisted(() => ({
  commands: [] as ExternalCliSlashCommandDto[],
  plugins: [] as ComposerPluginItem[],
  list: vi.fn<(agent: string, conversationId?: string | null, projectId?: string | null) => Promise<{ commands: ExternalCliSlashCommandDto[] }>>(),
  listPlugins: vi.fn<(agent?: string | null, conversationId?: string | null, projectId?: string | null) => Promise<ComposerPluginItem[]>>(),
}))
beforeEach(() => {
  setBotsSnapshotLocal({ bots: [] })
  clearComposerPluginsLocal()
  cli.commands = [{ name: 'compact', slash: '/compact' }]
  cli.plugins = []
  cli.list.mockReset().mockImplementation(async () => ({ commands: cli.commands }))
  cli.listPlugins.mockReset().mockImplementation(async () => cli.plugins)
})
vi.mock('./api', () => ({ chatApi: {
  getProjects: () => Promise.resolve([]),
  listExternalCliSlashCommands: cli.list,
  listComposerPlugins: cli.listPlugins,
} }))

beforeAll(() => {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList
  Range.prototype.getBoundingClientRect = () => new DOMRect()
})
function paste(text: string) {
  fireEvent.paste(screen.getByRole('textbox'), { clipboardData: { files: [], getData: (type: string) => type === 'text/plain' ? text : '' } })
}

function PlanComposer({ onSend }: { onSend: () => void }) {
  const [mode, setMode] = useState<AgentPlanMode>('act')
  return <InputBar conversationId="plan-toggle" onSend={onSend}
    agentPlanState={{ mode, status: 'empty', plan: null, updated_at: 0 }}
    onAgentPlanModeChange={setMode} />
}

describe('InputBar with real command editor', () => {
  it('/plan toggles planning on and off without sending a message', async () => {
    const send = vi.fn()
    render(<PlanComposer onSend={send} />)
    const composer = () => screen.getByRole('textbox').closest('[data-chat-composer]')
    for (const [on, status] of [[true, /已开启计划|Planning on/], [false, /已关闭计划|Planning off/]] as const) {
      paste('/pla')
      fireEvent.click(await screen.findByText('plan'))
      await act(async () => { fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' }) })
      expect(await screen.findByRole('status')).toHaveTextContent(status)
      expect(composer()?.className.includes('border-emerald-500')).toBe(on)
    }
    expect(send).not.toHaveBeenCalled()
  })

  it.each(['/', '$'])('selects a skill after Chinese via %s and sends the whole task', async (prefix) => {
    const send = vi.fn().mockResolvedValue(true)
    render(<InputBar onSend={send} conversationId="inline-skill" enabledSkills={[{ id: 'review', name: 'Review', description: 'Review code' }]} />)
    paste(`请使用${prefix}rev`)
    const choice = await screen.findByText('review')
    expect(choice.closest('button')?.querySelector('svg')).not.toBeNull()
    fireEvent.click(choice)
    const chip = screen.getByRole('textbox').querySelector('[data-command="skill:review"]')
    expect(chip).not.toBeNull()
    expect(chip).toHaveAttribute('data-command-kind', 'skill')
    expect(chip).toHaveTextContent('review')
    paste('检查代码')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('请使用/review 检查代码', [], expect.anything()))
  })

  it('offers native skills under $ and keeps native actions in the slash menu', async () => {
    cli.commands = [{ name: 'review', slash: '/review', isSkill: true }, { name: 'clear', slash: '/clear' }]
    const send = vi.fn().mockResolvedValue(true)
    render(<InputBar onSend={send} conversationId="native-skill" usesExternalRuntime externalAgentName="codex" />)
    paste('$')
    await screen.findByRole('option', { name: /^review\b/ })
    expect(screen.getAllByRole('option')).toHaveLength(1)
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Tab' })
    paste('src/main.rs')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('/review src/main.rs', [], expect.anything()))
  })

  it('keeps ACP dollar skills in the skill menu and sends their native spelling', async () => {
    cli.commands = [
      { name: '$review', slash: '$review', isSkill: true },
      { name: 'review', slash: '/review' },
    ]
    const send = vi.fn().mockResolvedValue(true)
    const props = { onSend: send, usesExternalRuntime: true, externalAgentName: 'kimi' }
    const { rerender } = render(<InputBar {...props} conversationId="acp-slash-menu" />)
    paste('/rev')
    expect(await screen.findByRole('option', { name: /^review\b/ })).toBeInTheDocument()
    expect(screen.getAllByRole('option')).toHaveLength(1)

    rerender(<InputBar {...props} conversationId="acp-dollar-menu" />)
    paste('请使用$rev')
    fireEvent.click(await screen.findByRole('option', { name: /^review\b/ }))
    paste('检查代码')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('请使用$review 检查代码', [], expect.anything()))
  })

  it('completes a workspace file without accepting a late result for the previous query', async () => {
    const cwd = vi.spyOn(dockApi, 'resolveCwd').mockResolvedValue('/project')
    let finishSearch!: (result: Awaited<ReturnType<typeof dockApi.fsSearch>>) => void
    const search = vi.spyOn(dockApi, 'fsSearch')
      .mockImplementationOnce(() => new Promise(resolve => { finishSearch = resolve }))
      .mockResolvedValue({ entries: [{ kind: 'file', path: 'src/测试 file/文档/goal', hidden: false }], truncated: false })
    try {
      const send = vi.fn().mockResolvedValue(true)
      render(<InputBar onSend={send} conversationId="mention-project" />)
      paste('检查 @src')
      await waitFor(() => expect(search).toHaveBeenCalledTimes(1))
      paste('/测试')
      await screen.findByRole('option', { name: 'src/测试 file/文档/goal' })
      await act(async () => finishSearch({ entries: [{ kind: 'file', path: 'src/unrelated.ts', hidden: false }], truncated: false }))
      fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Tab' })
      const fileChip = screen.getByRole('textbox').querySelector('[data-file-mention="src/测试 file/文档/goal"]')
      expect(fileChip).not.toBeNull()
      expect(fileChip).toHaveTextContent('goal')
      paste('中的类型')
      fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
      await waitFor(() => expect(send).toHaveBeenCalledWith('检查 @`src/测试 file/文档/goal` 中的类型', [], expect.anything()))
    } finally {
      cwd.mockRestore()
      search.mockRestore()
    }
  })

  it('stages actions as chips, then executes the action while retaining surrounding text', async () => {
    const settings = vi.fn()
    const send = vi.fn()
    render(<InputBar onSend={send} onOpenSettings={settings} conversationId="inline-settings" />)
    paste('前文 /sett')
    fireEvent.click(await screen.findByText('settings'))
    expect(screen.getByRole('textbox').querySelector('[data-command="settings"]')).not.toBeNull()
    expect(settings).not.toHaveBeenCalled()
    paste('后文')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    expect(settings).toHaveBeenCalledOnce()
    expect(send).not.toHaveBeenCalled()
    expect(getComposerDraft('inline-settings')?.input).toBe('前文  后文')
  })

  it.each([false, true])('reloads skills locally without sending a model request (external: %s)', async (external) => {
    const reload = vi.fn().mockResolvedValue(undefined)
    const send = vi.fn()
    render(<InputBar onSend={send} onReloadSkills={reload} conversationId={`reload-skills-${external}`} usesChatRuntime={!external} usesExternalRuntime={external} externalAgentName={external ? "pi" : undefined} />)
    const command = external ? '/kivio:reload' : '/reload'
    paste(`前文 ${command}`)
    fireEvent.click(await screen.findByText(command.slice(1)))
    paste('后文')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(reload).toHaveBeenCalledOnce())
    expect(send).not.toHaveBeenCalled()
    expect(getComposerDraft(`reload-skills-${external}`)?.input).toBe('前文  后文')
    expect(await screen.findByRole('status')).toHaveTextContent(/技能列表已重新加载|Skills reloaded/)
  })

  it('restores command chips when returning to a draft without leaking undo history', async () => {
    const props = { onSend: vi.fn() }
    const { rerender } = render(<InputBar {...props} conversationId="inline-draft-a" />)
    paste('请先 /plan 再写任务')
    rerender(<InputBar {...props} conversationId="inline-draft-b" />)
    expect(screen.getByRole('textbox')).toHaveTextContent('')
    await act(async () => fireEvent.keyDown(screen.getByRole('textbox'), { key: 'z', ctrlKey: true }))
    expect(getComposerDraft('inline-draft-b')).toBeUndefined()
    rerender(<InputBar {...props} conversationId="inline-draft-a" />)
    expect(screen.getByRole('textbox').querySelector('[data-command="plan"]')).not.toBeNull()
    expect(getComposerDraft('inline-draft-a')?.input).toBe('请先 /plan 再写任务')
  })

  it('does not send or select a command while confirming Chinese composition', () => {
    const send = vi.fn()
    render(<InputBar onSend={send} conversationId="inline-ime" />)
    paste('请用/pl')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter', isComposing: true, keyCode: 229 })
    expect(send).not.toHaveBeenCalled()
    expect(screen.getByRole('textbox').querySelector('[data-command]')).toBeNull()
  })

  it.each([
    ['claude', 'compact'], ['pi', 'reload'], ['antigravity', 'help'],
    ['antigravity', 'plan'], ['dsh', 'goal'], ['opencode', 'new'],
    ['codex', 'compact'], ['gemini', 'fixture'], ['kimi', 'fixture'],
    ['hermes', 'fixture'], ['grok', 'compact'],
  ])('%s keeps its native %s command and sends the original inline text', async (agent, command) => {
    cli.commands = [{ name: command, slash: `/${command}` }]
    const send = vi.fn().mockResolvedValue(true)
    render(<InputBar onSend={send} conversationId={`inline-cli-${agent}-${command}`} usesExternalRuntime externalAgentName={agent} />)
    paste(`请执行/${command}`)
    fireEvent.click(await screen.findByText(command))
    const chip = screen.getByRole('textbox').querySelector(`[data-command="cli:${agent}:${command}"]`)
    expect(chip).toHaveTextContent(command)
    expect(chip?.textContent).not.toContain('/')
    expect(chip?.querySelector('svg')).not.toBeNull()
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith(`请执行/${command}`, [], expect.anything()))
  })

  it('never offers the previous conversation’s commands while the new catalog is loading', async () => {
    let finish!: (result: { commands: ExternalCliSlashCommandDto[] }) => void
    const nextCatalog = new Promise<{ commands: ExternalCliSlashCommandDto[] }>(resolve => { finish = resolve })
    cli.list.mockImplementation(async (_agent, id) => id === 'slash-target' ? nextCatalog : {
      commands: [{ name: 'goal', slash: '/goal' }],
    })
    const props = { onSend: vi.fn(), usesExternalRuntime: true, externalAgentName: 'antigravity' }
    const { rerender } = render(<InputBar {...props} conversationId="slash-source" />)
    paste('/goal')
    expect(await screen.findByRole('option', { name: /^goal\b/ })).toBeInTheDocument()
    rerender(<InputBar {...props} conversationId="slash-target" />)
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Escape' })
    paste('/goal')
    expect(screen.queryByRole('option', { name: /^goal\b/ })).not.toBeInTheDocument()
    await act(async () => finish({ commands: [{ name: 'plan', slash: '/plan' }] }))
    expect(screen.queryByRole('option', { name: /^goal\b/ })).not.toBeInTheDocument()
  })

  it('ignores a late catalog from the previous agent or draft project', async () => {
    let finish!: (result: { commands: ExternalCliSlashCommandDto[] }) => void
    const oldCatalog = new Promise<{ commands: ExternalCliSlashCommandDto[] }>(resolve => { finish = resolve })
    cli.list.mockImplementation(async (agent, _id, projectId) => {
      if (agent === 'pi' || projectId === 'project-a') return oldCatalog
      return { commands: [{ name: 'fixture', slash: '/fixture', description: 'Project B only' }] }
    })
    const props = { onSend: vi.fn(), usesExternalRuntime: true }
    const { rerender } = render(<InputBar {...props} externalAgentName="pi" projectId="project-a" />)
    paste('/fixture')
    rerender(<InputBar {...props} externalAgentName="claude" projectId="project-a" />)
    expect(cli.list).toHaveBeenCalledWith('claude', null, 'project-a')
    rerender(<InputBar {...props} externalAgentName="claude" projectId="project-b" />)
    expect(await screen.findByRole('option', { name: /Project B only/ })).toBeInTheDocument()
    await act(async () => finish({ commands: [{ name: 'fixture', slash: '/fixture', description: 'Old catalog' }] }))
    expect(screen.queryByRole('option', { name: /Old catalog/ })).not.toBeInTheDocument()
  })

  it('prioritizes an exact native command over another command’s description', async () => {
    cli.commands = [
      { name: 'help', slash: '/help', description: 'Learn how to plan' },
      { name: 'plan', slash: '/plan', description: 'Start planning' },
    ]
    render(<InputBar onSend={vi.fn()} usesExternalRuntime externalAgentName="antigravity" conversationId="exact-native-command" />)
    paste('/plan')
    expect(await screen.findByRole('option', { name: /^plan\b/, selected: true })).toBeInTheDocument()
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    expect(screen.getByRole('textbox').querySelector('[data-command="cli:antigravity:plan"]')).toHaveTextContent('plan')
    expect(getComposerDraft('exact-native-command')?.input).toBe('/plan ')
  })

  it('loads CLI commands when the command menu opens', async () => {
    let finish!: (result: { commands: ExternalCliSlashCommandDto[] }) => void
    cli.list.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    const send = vi.fn().mockResolvedValue(true)
    render(<InputBar onSend={send} usesExternalRuntime externalAgentName="kimi" conversationId="lazy-cli-commands" />)
    paste('请检查这个任务')
    expect(cli.list).not.toHaveBeenCalled()
    paste(' /')
    expect(screen.getByText(/正在加载 CLI 命令|Loading CLI commands/)).toBeInTheDocument()
    paste('comp')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    expect(send).not.toHaveBeenCalled()
    await act(async () => finish({ commands: cli.commands }))
    expect(await screen.findByRole('option', { name: /^compact\b/ })).toBeInTheDocument()
  })

  it('completes a native command prefix before a match in another command’s description', async () => {
    cli.commands = [
      { name: 'help', slash: '/help', description: 'Learn how to compact history' },
      { name: 'compact', slash: '/compact', description: 'Summarize history' },
    ]
    render(<InputBar onSend={vi.fn()} usesExternalRuntime externalAgentName="opencode" conversationId="prefix-native-command" />)
    paste('/comp')
    await screen.findByRole('option', { name: /^compact\b/ })
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    expect(screen.getByRole('textbox').querySelector('[data-command="cli:opencode:compact"]')).toHaveTextContent('compact')
    expect(getComposerDraft('prefix-native-command')?.input).toBe('/compact ')
  })

  it('sends a typed native command on Enter when its catalog is unavailable, without running the host action', async () => {
    cli.list.mockRejectedValue(new Error('probe unavailable'))
    const send = vi.fn().mockResolvedValue(true)
    const reload = vi.fn()
    render(<InputBar onSend={send} onReloadSkills={reload} usesExternalRuntime externalAgentName="pi" conversationId="failed-catalog" />)
    paste('/reload')
    expect(await screen.findByText('probe unavailable')).toBeInTheDocument()
    expect(screen.queryByRole('option', { name: /kivio:reload/ })).not.toBeInTheDocument()
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('/reload', [], expect.anything()))
    expect(reload).not.toHaveBeenCalled()
  })

  it('offers Goal only in the built-in Agent, not the read-only Chat runtime', async () => {
    const { rerender } = render(<InputBar onSend={vi.fn()} conversationId="builtin-goal-picker" usesChatRuntime />)
    paste('/goal')
    expect(screen.queryByRole('option', { name: /^goal\b/ })).not.toBeInTheDocument()
    rerender(<InputBar onSend={vi.fn()} conversationId="builtin-goal-picker" />)
    expect(await screen.findByRole('option', { name: /^goal\b/ })).toBeInTheDocument()
  })

  it('keeps a native goal command verbatim when an image chip precedes it', async () => {
    const conversationId = 'native-goal-image'
    const input = '/goal 按截图修复'
    const image: PendingAttachment = { id: 'goal-image', type: 'image', name: 'goal.png', path: 'C:/chat/goal.png' }
    setComposerDraft(conversationId, { input, quotes: [], attachments: [{ ...image, offset: 0 }] })
    const send = vi.fn()
    render(<InputBar onSend={send} conversationId={conversationId} usesExternalRuntime externalAgentName="codex" />)
    expect(screen.getByRole('textbox')).toHaveTextContent('goal.png/goal 按截图修复')
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    await waitFor(() => expect(send).toHaveBeenCalledWith(input, [image], expect.anything()))
  })

  it('offers the Codex goal at the start and preserves slash text in its objective', async () => {
    cli.commands = [{ name: 'goal', slash: '/goal', argumentHint: 'objective | pause | resume | clear' }]
    const send = vi.fn().mockResolvedValue(true)
    const reload = vi.fn()
    render(<InputBar onSend={send} onReloadSkills={reload} conversationId="codex-native-goal" usesExternalRuntime externalAgentName="codex" />)
    paste('Explain /goal')
    await waitFor(() => expect(cli.list).toHaveBeenCalled())
    expect(screen.queryByRole('option', { name: /^goal\b/ })).not.toBeInTheDocument()
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('Explain /goal', [], expect.anything()))
    paste('/go')
    fireEvent.click(await screen.findByRole('option', { name: /^goal\b/ }))
    paste('check the /kivio:reload handler')
    fireEvent.click(screen.getByRole('button', { name: '发送' }))
    await waitFor(() => expect(send).toHaveBeenLastCalledWith('/goal check the /kivio:reload handler', [], expect.anything()))
    expect(reload).not.toHaveBeenCalled()
  })

  it.each(['compact', 'reload'] as const)('restores a failed %s action to its original draft even after navigation', async (command) => {
    let reject!: (error: Error) => void
    const compact = vi.fn(() => new Promise<void>((_resolve, fail) => { reject = fail }))
    const props = { onSend: vi.fn(), onCompactContext: compact, onReloadSkills: compact }
    const { rerender } = render(<InputBar {...props} conversationId={`action-origin-${command}`} />)
    paste(`前文 /${command} 后文`)
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    expect(compact).toHaveBeenCalledOnce()
    rerender(<InputBar {...props} conversationId={`action-other-${command}`} />)
    await act(async () => reject(new Error('compaction failed')))
    expect(getComposerDraft(`action-origin-${command}`)?.input).toBe(`前文 /${command} 后文`)
    expect(getComposerDraft(`action-other-${command}`)).toBeUndefined()
  })

  it('renders Bot avatars in @ suggestions and stages completed @Bot mentions as inline avatar chips', async () => {
    setBotsSnapshotLocal({
      bots: [
        {
          id: 'bot_daily',
          slug: 'daily',
          name: '日常全能助理',
          avatar: { kind: 'mascot', id: 'blob' },
          color: '#2563eb',
          homeConversationId: 'conv_daily',
          runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
          inheritGlobalL1: true,
          paused: false,
          firstRun: false,
          tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
          itemsStaleDays: 7,
          itemsSeenEventId: 0,
          connector: null,
          sortOrder: 0,
          createdAt: 1,
          updatedAt: 1,
          homePath: '/tmp/daily',
          soulSummary: '负责处理主人的日常综合事务',
          needsYouCount: 0,
          workingCount: 0,
          waitingCount: 0,
          unseenItemActivity: false,
        },
        {
          id: 'bot_xiaod',
          slug: 'xiaod',
          name: '小D',
          avatar: { kind: 'mascot', id: 'otter' },
          color: '#1d8f65',
          homeConversationId: 'conv_xiaod',
          runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
          inheritGlobalL1: true,
          paused: false,
          firstRun: false,
          tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
          itemsStaleDays: 7,
          itemsSeenEventId: 0,
          connector: null,
          sortOrder: 1,
          createdAt: 1,
          updatedAt: 1,
          homePath: '/tmp/xiaod',
          soulSummary: '主人的日常文书管家',
          needsYouCount: 0,
          workingCount: 0,
          waitingCount: 0,
          unseenItemActivity: false,
        },
      ],
    })
    const send = vi.fn().mockResolvedValue(true)
    render(<InputBar onSend={send} conversationId="mention-bots" />)
    paste('@')
    const option = await screen.findByRole('option', { name: '日常全能助理' })
    expect(option.querySelector('.kv-bot-avatar-momo')).not.toBeNull()
    expect(option).not.toHaveTextContent('@')
    const secondOption = await screen.findByRole('option', { name: '小D' })
    expect(secondOption.querySelector('.kv-bot-avatar-momo')).not.toBeNull()

    fireEvent.click(option)
    const chip = screen.getByRole('textbox').querySelector('[data-bot-mention="bot_daily"]')
    expect(chip).not.toBeNull()
    expect(chip).toHaveTextContent('日常全能助理')
    expect(chip).not.toHaveTextContent('@')
    expect(chip?.querySelector('.kv-bot-avatar-momo')).not.toBeNull()

    paste('帮我看下在线状态')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('@日常全能助理 帮我看下在线状态', [], expect.anything()))
  })

  it('lists Kivio and CLI plugins/MCPs in @ menu with connection status, inserts connected mentions as icon chips, and opens settings for needs_auth items', async () => {
    window.location.hash = '#chat'
    cli.plugins = [
      {
        id: 'codex-plugin:figma@openai-curated-remote',
        name: 'Figma',
        kind: 'plugin',
        status: 'connected',
        description: 'Design inspect',
        mentionUri: 'plugin://figma@openai-curated-remote',
        settingsTarget: 'cli',
      },
      {
        id: 'codex-plugin:cloudflare@openai-curated-remote',
        name: 'Cloudflare',
        kind: 'plugin',
        status: 'needs_auth',
        description: 'Workers & Pages',
        mentionUri: 'plugin://cloudflare@openai-curated-remote',
        settingsTarget: 'cli',
      },
      {
        id: 'kivio-mcp:github',
        name: 'GitHub',
        kind: 'mcp',
        status: 'needs_auth',
        settingsTarget: 'mcp',
      },
    ]
    const send = vi.fn().mockResolvedValue(true)
    const { rerender } = render(
      <InputBar onSend={send} conversationId="plugin-mentions-cli" usesExternalRuntime externalAgentName="codex" />,
    )

    paste('@')
    const figmaOpt = await screen.findByRole('option', { name: 'Figma' })
    expect(figmaOpt.querySelector('[data-plugin-status="connected"]')).toHaveTextContent(/已连接|Connected/)
    expect(figmaOpt.querySelector('[data-tool-icon="figma-brand"]')).not.toBeNull()

    const cfOpt = screen.getByRole('option', { name: 'Cloudflare' })
    expect(cfOpt.querySelector('[data-plugin-status="needs_auth"]')).toHaveTextContent(/需要授权|Needs auth/)

    // Clicking a needs_auth CLI plugin clears `@` and navigates to CLI settings
    fireEvent.click(cfOpt)
    expect(window.location.hash).toBe('#chat/settings?tab=externalAgents')
    expect(getComposerDraft('plugin-mentions-cli')?.input ?? '').toBe('')

    // Selecting a connected plugin inserts `@Figma ` as an inline icon + name chip
    paste('@Fig')
    fireEvent.click(await screen.findByRole('option', { name: 'Figma' }))
    const pluginChip = screen.getByRole('textbox').querySelector('[data-plugin-mention="codex-plugin:figma@openai-curated-remote"]')
    expect(pluginChip).not.toBeNull()
    expect(pluginChip).toHaveTextContent('Figma')
    expect(pluginChip).not.toHaveTextContent('@')
    paste('检查设计稿尺寸')
    fireEvent.keyDown(screen.getByRole('textbox'), { key: 'Enter' })
    await waitFor(() => expect(send).toHaveBeenCalledWith('@Figma 检查设计稿尺寸', [], expect.anything()))

    // Built-in Kivio Agent needs_auth MCP item navigates to MCP settings
    rerender(<InputBar onSend={send} conversationId="plugin-mentions-builtin" />)
    paste('@Git')
    fireEvent.click(await screen.findByRole('option', { name: 'GitHub' }))
    expect(window.location.hash).toBe('#chat/settings?tab=plugins&section=mcp')
  })
})
