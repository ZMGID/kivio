import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import { confirmDialog } from '../../components/dialogQueue'
import type { ScheduledTask } from '../../api/scheduledTaskContracts'
import type { DetectedExternalAgent, ExternalAgentModels } from '../../api/externalCliSettings'
import { chatApi } from '../api'
import { ScheduledTaskEditor } from './ScheduledTaskEditor'

vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn() }))
vi.mock('../../api/tauri', () => ({ api: {
  scheduledTaskPreview: vi.fn(), scheduledTaskSave: vi.fn(), scheduledTaskRunNow: vi.fn(),
  scheduledTaskRuns: vi.fn(), onScheduledTasksChanged: vi.fn(),
} }))
vi.mock('../api', async importOriginal => ({
  ...await importOriginal<typeof import('../api')>(),
  chatApi: {
    getProjects: vi.fn().mockResolvedValue([]), getConversationSummaries: vi.fn(), getConversations: vi.fn().mockResolvedValue([]),
    detectExternalAgents: vi.fn().mockResolvedValue([]), detectExternalAgentModels: vi.fn(),
  },
}))
vi.mock('../ModelSelector', () => ({ ModelSelector: () => null }))
vi.mock('../../components/dialogQueue', () => ({ confirmDialog: vi.fn() }))

const task: ScheduledTask = {
  id: 'task', name: 'Research', prompt: 'Summarize research', schedule: { kind: 'interval', minutes: 90, anchorAt: 1234567890 },
  conversationId: 'bound-conversation', enabled: true, status: 'active', nextRunAt: 2000000000, lastRunAt: null,
  runCount: 0, lastError: null, source: 'user', createdAt: 1, updatedAt: 1,
}
const codex: DetectedExternalAgent = {
  id: 'codex', name: 'Codex', available: true, models: [],
  sandboxOptions: [{ id: 'read-only', label: 'Read only' }, { id: 'danger-full-access', label: '完全 (默认)' }],
  capabilities: { steering: 'native', followUp: 'fallback', imageInput: 'native', rewind: 'native', conversationBranch: 'native', importHistory: 'native', account: 'native' },
}
beforeAll(() => {
  HTMLDialogElement.prototype.showModal ??= function showModal(this: HTMLDialogElement) { this.setAttribute('open', '') }
})
beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(api.scheduledTaskPreview).mockResolvedValue([2000000000])
  vi.mocked(api.scheduledTaskRuns).mockResolvedValue([])
  vi.mocked(api.onScheduledTasksChanged).mockResolvedValue(() => undefined)
  vi.mocked(chatApi.getConversationSummaries).mockResolvedValue([{
    id: task.conversationId, title: 'Research conversation', revision: 0, provider_id: 'provider', model: 'model',
    preview: '', message_count: 0, created_at: 1, updated_at: 1,
  }])
  vi.mocked(chatApi.getConversations).mockResolvedValue([{
    id: 'picked', title: 'Picked conversation', preview: '', provider_id: 'provider', model: 'model',
    message_count: 0, created_at: 1, updated_at: 1,
  }])
  vi.mocked(api.scheduledTaskSave).mockImplementation(async input => ({
    ...task, id: input.id || 'created', name: input.name, prompt: input.prompt, schedule: input.schedule,
    enabled: input.enabled ?? true,
    conversationId: input.target.kind === 'conversation' ? input.target.conversationId : 'created-conversation',
  }))
  vi.mocked(api.scheduledTaskRunNow).mockRejectedValue('Run unavailable')
  vi.mocked(confirmDialog).mockResolvedValue(false)
})

async function ready() {
  await waitFor(() => expect(screen.getByRole('button', { name: '保存' })).toBeEnabled())
}

describe('ScheduledTaskEditor', () => {
  it('saves a detected CLI with its own model, effort and permission in a new project conversation', async () => {
    vi.mocked(chatApi.detectExternalAgents).mockResolvedValueOnce([
      codex, { ...codex, id: 'claude', name: 'Claude Code', disabled: true }, { ...codex, id: 'kimi', name: 'Kimi', available: false },
    ])
    vi.mocked(chatApi.detectExternalAgentModels).mockResolvedValue({
      source: 'probed', currentModel: 'codex-default', models: [{ id: 'codex-test', label: 'Codex test' }],
      reasoningOptions: [{ id: 'xhigh', label: 'XHigh' }], reasoningByModel: {},
    })
    vi.mocked(chatApi.getProjects).mockResolvedValueOnce([{ id: 'project', name: 'Workspace', root_path: 'C:/Workspace', created_at: 1, updated_at: 1 }])
    render(<ScheduledTaskEditor task={null} template={{ name: 'Run locally', prompt: 'Review changes', schedule: { kind: 'daily', hour: 9, minute: 0 } }}
      onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: '项目（可选）' }))
    fireEvent.click(await screen.findByRole('option', { name: 'Workspace' }))
    fireEvent.click(screen.getByRole('button', { name: '代理' }))
    const codexOption = await screen.findByRole('option', { name: 'Codex' })
    expect(screen.queryByRole('option', { name: 'Claude Code' })).not.toBeInTheDocument()
    expect(screen.queryByRole('option', { name: 'Kimi' })).not.toBeInTheDocument()
    fireEvent.click(codexOption)
    fireEvent.click(screen.getByRole('button', { name: '模型（可选）' }))
    fireEvent.click(await screen.findByRole('option', { name: 'Codex test' }))
    fireEvent.click(screen.getByRole('button', { name: '思考等级' }))
    fireEvent.click(screen.getByRole('option', { name: 'XHigh' }))
    expect(screen.getByRole('button', { name: '权限' })).toHaveTextContent('完全 (默认)')
    fireEvent.click(screen.getByRole('button', { name: '权限' }))
    fireEvent.click(screen.getByRole('option', { name: 'Read only' }))
    expect(chatApi.detectExternalAgentModels).toHaveBeenCalledWith('codex', { projectId: 'project' }, undefined, expect.any(Function))
    fireEvent.click(screen.getByRole('button', { name: '代理' }))
    fireEvent.click(screen.getByRole('option', { name: 'Codex' }))
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'newConversation', projectId: 'project', agentRuntime: {
        kind: 'external', externalAgentId: 'codex', externalModel: 'codex-test', externalReasoning: 'xhigh',
        externalSandbox: 'read-only', externalServiceTier: null,
      } },
    })))
  })

  it('changes project catalogs and clears the old model while retaining read-only permission', async () => {
    vi.mocked(chatApi.detectExternalAgents).mockResolvedValueOnce([codex])
    vi.mocked(chatApi.getProjects).mockResolvedValueOnce([{ id: 'p', name: 'Workspace', created_at: 1, updated_at: 1 }])
    let finishOldProbe: (() => void) | undefined
    vi.mocked(chatApi.detectExternalAgentModels).mockImplementation(async (_agent, scope, _force, onSnapshot) => {
      const id = scope ? 'project-model' : 'global-model'
      const catalog: ExternalAgentModels = { source: 'probed', models: [{ id, label: id }], reasoningByModel: {}, reasoningOptions: [] }
      if (scope) return catalog
      onSnapshot?.({ ...catalog, refreshing: true })
      return new Promise(resolve => { finishOldProbe = () => resolve(catalog) })
    })
    render(<ScheduledTaskEditor task={null} template={{ name: 'Change project', prompt: 'Review changes', schedule: { kind: 'daily', hour: 9, minute: 0 } }}
      onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: '代理' }))
    fireEvent.click(await screen.findByRole('option', { name: 'Codex' }))
    fireEvent.click(screen.getByRole('button', { name: '模型（可选）' }))
    fireEvent.click(await screen.findByRole('option', { name: 'global-model' }))
    fireEvent.click(screen.getByRole('button', { name: '权限' }))
    fireEvent.click(screen.getByRole('option', { name: 'Read only' }))
    fireEvent.click(screen.getByRole('button', { name: '项目（可选）' }))
    fireEvent.click(screen.getByRole('option', { name: 'Workspace' }))
    const model = screen.getByRole('button', { name: '模型（可选）' })
    expect(model).toHaveTextContent('CLI 默认')
    fireEvent.click(model)
    expect(await screen.findByRole('option', { name: 'project-model' })).toBeVisible()
    await act(async () => { finishOldProbe?.() })
    expect(screen.getByRole('option', { name: 'project-model' })).toBeVisible()
    expect(screen.queryByRole('option', { name: 'global-model' })).not.toBeInTheDocument()
    fireEvent.keyDown(document, { key: 'Escape' })
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'newConversation', projectId: 'p', agentRuntime: {
        kind: 'external', externalAgentId: 'codex', externalModel: null, externalReasoning: null,
        externalServiceTier: null, externalSandbox: 'read-only',
      } },
    })))
  })

  it('keeps CLI defaults after retrying discovery even when the probe reports a current model', async () => {
    vi.mocked(chatApi.detectExternalAgents).mockRejectedValueOnce(new Error('Discovery failed')).mockResolvedValueOnce([codex])
    vi.mocked(chatApi.detectExternalAgentModels).mockResolvedValueOnce({
      source: 'probed', currentModel: 'cli-current', models: [{ id: 'cli-current', label: 'Current' }],
      currentReasoning: 'high', reasoningOptions: [{ id: 'high', label: 'High' }], reasoningByModel: {},
    })
    render(<ScheduledTaskEditor task={null} template={{ name: 'Use defaults', prompt: 'Review changes', schedule: { kind: 'daily', hour: 9, minute: 0 } }}
      onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.click(await screen.findByRole('button', { name: '重试' }))
    fireEvent.click(screen.getByRole('button', { name: '代理' }))
    fireEvent.click(await screen.findByRole('option', { name: 'Codex' }))
    await screen.findByRole('button', { name: '思考等级' })
    expect(screen.getByRole('button', { name: '模型（可选）' })).toHaveTextContent('CLI 默认')
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'newConversation', agentRuntime: { kind: 'external', externalAgentId: 'codex' } },
    })))
  })

  it('allows unchanged close but keeps changes to the selected new-conversation settings when discard is canceled', async () => {
    const close = vi.fn()
    const view = render(<ScheduledTaskEditor task={null} onClose={close} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    await waitFor(() => expect(close).toHaveBeenCalledTimes(1))
    view.unmount()
    close.mockClear()
    render(<ScheduledTaskEditor task={null} onClose={close} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: '代理' }))
    fireEvent.click(screen.getByRole('option', { name: 'Kivio Agent' }))
    fireEvent.click(screen.getByRole('button', { name: '思考等级' }))
    fireEvent.click(screen.getByRole('option', { name: '高' }))
    fireEvent.click(screen.getByRole('button', { name: /已有对话/ }))
    fireEvent.click(screen.getByRole('button', { name: /新建对话 保存时/ }))
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    expect(close).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: '思考等级' })).toHaveTextContent('高')
  })

  it('restores per-kind edits across switches and retains an existing interval anchor in the saved rule', async () => {
    render(<ScheduledTaskEditor task={task} onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.change(screen.getByRole('spinbutton', { name: '分钟' }), { target: { value: '135' } })
    fireEvent.click(screen.getByRole('button', { name: '每月' }))
    fireEvent.click(screen.getByRole('button', { name: '31' }))
    fireEvent.change(screen.getByLabelText('时间'), { target: { value: '17:45' } })
    fireEvent.click(screen.getByRole('button', { name: '每年' }))
    fireEvent.click(screen.getByRole('button', { name: '每月' }))
    expect(screen.getByRole('button', { name: '31' })).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByLabelText('时间')).toHaveValue('17:45')
    fireEvent.click(screen.getAllByRole('button', { name: '间隔' })[0])
    expect(screen.getByRole('spinbutton', { name: '分钟' })).toHaveValue(135)
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({ schedule: { kind: 'interval', minutes: 135, anchorAt: 1234567890 } })))
  })

  it('does not run after failed save, preserves inputs after run failure, and reuses the created id on retry', async () => {
    const saved = vi.fn()
    render(<ScheduledTaskEditor task={null} onClose={() => undefined} onSaved={saved} />)
    fireEvent.change(screen.getByRole('textbox', { name: '名称' }), { target: { value: 'New task' } })
    fireEvent.change(screen.getByRole('textbox', { name: '要让 AI 做什么' }), { target: { value: 'Prompt draft' } })
    await ready()
    vi.mocked(api.scheduledTaskSave).mockRejectedValueOnce('Save failed')
    fireEvent.click(screen.getByRole('button', { name: '保存并运行' }))
    await screen.findByText('Save failed')
    expect(api.scheduledTaskRunNow).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '保存并运行' }))
    await screen.findByText('Run unavailable')
    expect(screen.getByRole('textbox', { name: '要让 AI 做什么' })).toHaveValue('Prompt draft')
    expect(saved).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: '保存并运行' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenLastCalledWith(expect.objectContaining({
      id: 'created', target: { kind: 'conversation', conversationId: 'created-conversation' },
    })))
  })

  it('shows accessible required errors and keeps a draft through history tab switches', async () => {
    render(<ScheduledTaskEditor task={task} onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.change(screen.getByRole('textbox', { name: '名称' }), { target: { value: '' } })
    fireEvent.change(screen.getByRole('textbox', { name: '要让 AI 做什么' }), { target: { value: '' } })
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    expect(screen.getByRole('textbox', { name: '名称' })).toHaveAttribute('aria-invalid', 'true')
    expect(screen.getByRole('textbox', { name: '要让 AI 做什么' })).toHaveAccessibleDescription('请输入要让 AI 做的事。')
    expect(api.scheduledTaskSave).not.toHaveBeenCalled()
    fireEvent.change(screen.getByRole('textbox', { name: '要让 AI 做什么' }), { target: { value: 'Retained draft' } })
    fireEvent.click(screen.getByRole('tab', { name: '运行记录' }))
    fireEvent.click(screen.getByRole('tab', { name: '设置' }))
    expect(screen.getByRole('textbox', { name: '要让 AI 做什么' })).toHaveValue('Retained draft')
  })

  it('creates a conversation on save by default for a new task', async () => {
    render(<ScheduledTaskEditor task={null} onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.change(screen.getByRole('textbox', { name: '名称' }), { target: { value: 'Morning brief' } })
    fireEvent.change(screen.getByRole('textbox', { name: '要让 AI 做什么' }), { target: { value: 'Summarize news' } })
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'newConversation' },
    })))
  })

  it('preserves an existing binding and guards opening its conversation when the draft is dirty', async () => {
    const open = vi.fn()
    const close = vi.fn()
    render(<ScheduledTaskEditor task={task} onClose={close} onSaved={() => undefined} onOpenConversation={open} />)
    await screen.findByText('Research conversation')
    expect(screen.queryByRole('button', { name: /新建对话/ })).not.toBeInTheDocument()
    fireEvent.change(screen.getByRole('textbox', { name: '名称' }), { target: { value: 'Renamed' } })
    fireEvent.click(screen.getByRole('button', { name: '打开对话' }))
    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1))
    expect(open).not.toHaveBeenCalled()
    expect(close).not.toHaveBeenCalled()
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'conversation', conversationId: task.conversationId },
    })))
  })

  it('requires a conversation pick before saving to an existing conversation', async () => {
    render(<ScheduledTaskEditor task={null} onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.change(screen.getByRole('textbox', { name: '名称' }), { target: { value: 'Morning brief' } })
    fireEvent.change(screen.getByRole('textbox', { name: '要让 AI 做什么' }), { target: { value: 'Summarize news' } })
    fireEvent.click(screen.getByRole('button', { name: /已有对话/ }))
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    expect(api.scheduledTaskSave).not.toHaveBeenCalled()
    expect(screen.getByRole('textbox', { name: '搜索对话' })).toHaveAccessibleDescription('请选择要发送到的对话。')
    fireEvent.click(await screen.findByRole('button', { name: /Picked conversation/ }))
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'conversation', conversationId: 'picked' },
    })))
  })

  it('does not mark unused conversation choices dirty after switching back to the original target', async () => {
    const close = vi.fn()
    render(<ScheduledTaskEditor task={null} onClose={close} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: /已有对话/ }))
    fireEvent.click(await screen.findByRole('button', { name: /Picked conversation/ }))
    fireEvent.click(screen.getByRole('button', { name: /新建对话 保存时/ }))
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    await waitFor(() => expect(close).toHaveBeenCalledTimes(1))
    expect(confirmDialog).not.toHaveBeenCalled()
  })

  it('rebinds an existing task to the selected replacement conversation', async () => {
    render(<ScheduledTaskEditor task={task} onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: '更换' }))
    fireEvent.click(await screen.findByRole('button', { name: /Picked conversation/ }))
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      target: { kind: 'conversation', conversationId: 'picked' },
    })))
  })

  it('applies a template from the header and saves custom grace window and precheck', async () => {
    render(<ScheduledTaskEditor task={null} onClose={() => undefined} onSaved={() => undefined} />)
    expect(screen.getByRole('button', { name: '漏跑宽限期' })).toHaveTextContent('30 分钟')
    fireEvent.click(screen.getByRole('button', { name: '套用模板' }))
    fireEvent.click(await screen.findByRole('menuitem', { name: /有改动时自动代码审查/ }))
    expect(screen.getByRole('textbox', { name: '名称' })).toHaveValue('有改动时自动代码审查')
    expect(screen.getByLabelText('前置预检命令（可选）')).toHaveValue('test -n "$(git status --porcelain)"')
    fireEvent.click(screen.getByRole('button', { name: '漏跑宽限期' }))
    fireEvent.click(await screen.findByRole('option', { name: '1 小时' }))
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      missedRunGraceMinutes: 60,
      precheck: { command: 'test -n "$(git status --porcelain)"', timeoutSeconds: 30 },
    })))
  })

  it('supports webhook schedule selection and allows creating a replacement conversation when bound conversation was deleted', async () => {
    vi.mocked(chatApi.getConversationSummaries).mockResolvedValueOnce([])
    render(<ScheduledTaskEditor task={task} onClose={() => undefined} onSaved={() => undefined} />)
    await screen.findByText('对话已删除')
    expect(screen.getByRole('button', { name: '漏跑宽限期' })).toHaveTextContent('5 分钟')
    fireEvent.click(screen.getByRole('button', { name: 'Webhook' }))
    expect(screen.queryByLabelText('前置预检命令（可选）')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /新建对话 保存时/ }))
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      schedule: { kind: 'webhook' },
      precheck: null,
      target: { kind: 'newConversation' },
    })))
  })

  it('configures event-driven fileWatch triggers and webhook pre-wake filters', async () => {
    vi.mocked(api.scheduledTaskPreview).mockResolvedValue([])
    render(<ScheduledTaskEditor task={task} onClose={() => undefined} onSaved={() => undefined} />)

    fireEvent.click(screen.getByRole('button', { name: '文件变更' }))
    fireEvent.change(screen.getByRole('textbox', { name: '监听文件或目录' }), { target: { value: 'inbox/reports' } })
    fireEvent.change(screen.getByRole('textbox', { name: '文件名匹配过滤（可选）' }), { target: { value: '*.csv, *.xlsx' } })
    expect(screen.queryByRole('button', { name: '漏跑宽限期' })).not.toBeInTheDocument()
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      schedule: {
        kind: 'fileWatch',
        path: 'inbox/reports',
        patterns: ['*.csv', '*.xlsx'],
        debounceSeconds: 3,
        recursive: true,
      },
    })))

    fireEvent.click(screen.getByRole('button', { name: 'Webhook' }))
    fireEvent.click(screen.getByRole('button', { name: '添加过滤条件' }))
    fireEvent.change(screen.getByPlaceholderText('匹配值，如 opened'), { target: { value: 'opened' } })
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      schedule: {
        kind: 'webhook',
        filters: [{ source: 'body.action', op: 'equals', value: 'opened' }],
      },
    })))
  })

  it('saves per-task thinking effort override and NO_CHANGE quiet mode', async () => {
    render(<ScheduledTaskEditor task={task} onClose={() => undefined} onSaved={() => undefined} />)
    fireEvent.click(screen.getByRole('button', { name: '思考等级覆盖' }))
    fireEvent.click(await screen.findByRole('option', { name: '低' }))
    fireEvent.click(screen.getByLabelText('无实质变化时静默（NO_CHANGE）'))
    await ready()
    fireEvent.click(screen.getByRole('button', { name: '保存' }))
    await waitFor(() => expect(api.scheduledTaskSave).toHaveBeenCalledWith(expect.objectContaining({
      thinkingLevelOverride: 'low',
      silentOnNoChange: true,
    })))
  })
})
