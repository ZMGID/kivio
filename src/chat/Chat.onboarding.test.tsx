import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeAll, expect, it, vi } from 'vitest'
import { api, type Settings } from '../api/tauri'
import { getSettingsCached, getSettingsSnapshotCached, saveSettingsSnapshotCached } from '../api/settingsCache'
import { makeProvider, makeSettings } from '../settings/tabs/testFixtures'
import { chatApi } from './api'
import Chat from './Chat'

vi.mock('@xterm/xterm', () => ({ Terminal: class {} }))
vi.mock('@xterm/addon-webgl', () => ({ WebglAddon: class {} }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => ({ onFocusChanged: async () => () => {} }) }))
vi.mock('../api/settingsCache', async original => ({
  ...await original<typeof import('../api/settingsCache')>(),
  getSettingsCached: vi.fn(),
  getSettingsSnapshotCached: vi.fn(),
  saveSettingsSnapshotCached: vi.fn(),
}))

beforeAll(async () => {
  // Resolve the real wizard module before testing the handoff to the chat draft.
  await import('../onboarding/public/shell')
})

afterEach(() => { vi.restoreAllMocks(); window.localStorage.clear() })

it('refreshes the chat draft from the saved setup before the first conversation', async () => {
  // Settings reads/writes and native event transport are external seams; the wizard,
  // completion handler, chat draft and model selector remain real.
  for (const key of Object.keys(api) as Array<keyof typeof api>) {
    if (key.startsWith('on') && typeof api[key] === 'function') vi.spyOn(api, key).mockResolvedValue(() => {})
  }
  vi.spyOn(api, 'scheduledTasksSnapshot').mockResolvedValue({ tasks: [], liveRuns: [] })
  vi.spyOn(chatApi, 'getConversations').mockResolvedValue([])
  vi.spyOn(chatApi, 'getProjects').mockResolvedValue([])
  vi.spyOn(chatApi, 'getSets').mockResolvedValue([])
  vi.spyOn(chatApi, 'getAssistants').mockResolvedValue([])
  vi.spyOn(chatApi, 'getConversationPins').mockResolvedValue({})
  const initial = makeSettings({ settingsLanguage: 'zh', chat: {} as Settings['chat'], chatModel: 'stale-chat-model' })
  let cached = initial
  const binding = { providerId: 'p1', model: 'configured-chat-model' }
  const configured = {
    ...initial,
    providers: [makeProvider({ enabledModels: [binding.model], availableModels: [binding.model] })],
    translatorProviderId: binding.providerId, translatorModel: binding.model,
    chatProviderId: '', chatModel: '',
    lens: { ...initial.lens, ...binding },
    screenshotTranslation: { ...initial.screenshotTranslation, ...binding },
  }
  vi.mocked(getSettingsCached).mockImplementation(async () => cached)
  vi.mocked(getSettingsSnapshotCached).mockResolvedValue({ settings: configured, version: { epoch: 'test', revision: 1 } })
  vi.mocked(saveSettingsSnapshotCached).mockImplementation(async settings => {
    cached = settings
    return { settings, version: { epoch: 'test', revision: 2 } }
  })
  window.history.replaceState(null, '', '#chat/onboarding')
  render(<Chat onSettingsChange={() => {}} />)
  await act(() => vi.dynamicImportSettled())
  fireEvent.click(screen.getByRole('button', { name: '开始配置' }))
  // 引导页铺满整窗：不渲染聊天标题栏带，窗口三键挂在引导自己的顶栏上。
  expect(document.querySelector('.chat-titlebar-strip')).toBeNull()
  expect(screen.getByRole('button', { name: '最小化' }).closest('.ob-top')).not.toBeNull()
  for (let step = 0; step < 4; step++) fireEvent.click(screen.getByRole('button', { name: '下一步' }))
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: '进入 Kivio' })) })
  // 顶栏合一选择器的可访问名称是「代理 · 服务商：模型 · 思考等级」摘要。
  await waitFor(() => expect(screen.getByRole('button', { name: new RegExp(binding.model) })).toBeInTheDocument())
  expect(screen.queryByRole('button', { name: new RegExp(initial.chatModel) })).not.toBeInTheDocument()
  expect(cached.onboardingStatus).toBe('completed')
})
