import { useState } from 'react'
import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { api, type Settings } from '../api/tauri'
import { i18n } from '../components/i18n'
import { makeProvider, makeSettings } from '../settings/tabs/testFixtures'
import { ProviderSetupPanel } from './ProviderSetupPanel'
import { HotkeyStep } from './steps/HotkeyStep'
import { DoneStep } from './steps/DoneStep'

vi.mock('../api/tauri', async () => {
  const actual = await vi.importActual<typeof import('../api/tauri')>('../api/tauri')
  return { ...actual, api: {
    ...actual.api,
    providerOAuthChatGPTAccounts: vi.fn(),
    fetchModelCatalog: vi.fn(async () => ({ models: ['plan-model'], displayNames: { 'plan-model': 'Plan Model' }, capabilities: {} })),
    providerOAuthStart: vi.fn(async () => ({ loginId: 'login', userCode: '', verificationUrl: '', interval: 3, expiresAt: 1900000000 })),
    providerOAuthPoll: vi.fn(async () => ({ status: 'authorized', interval: 3, auth: { provider: 'chatgpt', credentialId: 'credential' } })),
    providerOAuthCancel: vi.fn(async () => {}),
    providerOAuthAccount: vi.fn(async () => ({ email: null, name: null, accountId: 'account' })),
    openExternal: vi.fn(async () => {}),
    testProviderConnection: vi.fn(async () => ({ success: true })),
  } }
})

afterEach(() => { vi.useRealTimers(); vi.clearAllMocks() })

describe('onboarding matches current capabilities', () => {
  it.each([[0], [0, 1]].map(disabledKeyIndices => ({ disabledKeyIndices })))(
    'tests the replacement key while preserving other key choices ($disabledKeyIndices)',
    async ({ disabledKeyIndices }) => {
      let latest = makeSettings({ providers: [makeProvider({
        apiKeys: ['sk-disabled', 'sk-backup'], disabledKeyIndices,
      })] })
      function Setup() {
        const [settings, setSettings] = useState(latest)
        return <ProviderSetupPanel t={i18n.zh} lang="zh" settings={settings} onChange={next => {
          setSettings(prev => {
            const resolved = typeof next === 'function' ? next(prev) : next
            latest = resolved
            return resolved
          })
        }} />
      }
      render(<Setup />)
      const test = screen.getByRole('button', { name: '测试连接' })
      expect(test).toBeDisabled()
      fireEvent.change(screen.getByPlaceholderText('sk-...'), { target: { value: 'sk-replacement' } })
      expect(test).toBeEnabled()
      expect(latest.providers[0].apiKeys).toEqual(['sk-replacement', 'sk-backup'])
      expect(latest.providers[0].disabledKeyIndices).toEqual(disabledKeyIndices.filter(index => index !== 0))
      await act(async () => { fireEvent.click(test) })
      expect(api.testProviderConnection).toHaveBeenCalledWith('p1', expect.objectContaining({
        apiKeys: ['sk-replacement'], disabledKeyIndices: [],
      }))
    },
  )

  it('authorizes an OAuth preset and tests with the unsaved credential reference', async () => {
    vi.useFakeTimers()
    vi.mocked(api.providerOAuthChatGPTAccounts).mockResolvedValueOnce([]).mockResolvedValue([
      { credentialId: 'credential', clientId: 'client', subject: 'subject', email: 'person@example.test', connected: true, planEnabled: true },
    ])
    function Setup() {
      const [settings, setSettings] = useState(makeSettings())
      return <ProviderSetupPanel t={i18n.zh} lang="zh" settings={settings} onChange={setSettings} />
    }
    render(<Setup />)
    fireEvent.click(screen.getByRole('button', { name: 'ChatGPT 登录' }))
    await act(async () => {})
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '使用 ChatGPT 登录' })) })
    expect(api.openExternal).not.toHaveBeenCalled()
    expect(screen.getByText(/请在浏览器中完成 ChatGPT 授权/)).toBeInTheDocument()
    await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(screen.getByText(/当前账号 · person@example.test/)).toBeInTheDocument()
    expect(api.fetchModelCatalog).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({
      baseUrl: 'https://api.openai.com/v1', request: expect.objectContaining({ oauth: { provider: 'chatgpt', credentialId: 'credential' } }),
    }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '管理 ChatGPT 用量 ↗' })) })
    expect(api.openExternal).toHaveBeenCalledWith('https://chatgpt.com/settings/usage')
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '选择模型' })) })
    expect(within(screen.getByRole('dialog')).getByText('Plan Model')).toBeInTheDocument()
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '添加 plan-model' }))
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '关闭' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '测试连接' })) })
    expect(api.testProviderConnection).toHaveBeenCalledWith(expect.any(String), expect.objectContaining({
      request: expect.objectContaining({ oauth: { provider: 'chatgpt', credentialId: 'credential' } }),
      apiFormat: 'openai_responses',
    }))
  })

  it('records the chat shortcut and keeps explicitly cleared shortcuts empty', () => {
    let latest: Settings = makeSettings({ hotkey: '', screenshotTranslation: { ...makeSettings().screenshotTranslation, replaceHotkey: '' } })
    function Setup() {
      const [settings, setSettings] = useState(latest)
      return <HotkeyStep t={i18n.zh} settings={settings} onChange={next => { latest = next; setSettings(next) }} />
    }
    render(<Setup />)
    const row = screen.getByText(i18n.zh.chatHotkeyLabel, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
    fireEvent.click(within(row).getByRole('button', { name: i18n.zh.hotkeyRecord }))
    fireEvent.keyDown(window, { key: 'u', code: 'KeyU', ctrlKey: true, shiftKey: true })
    expect(latest.chatHotkey).toBe('CommandOrControl+Shift+U')
    expect(latest.hotkey).toBe('')
    for (const label of [i18n.zh.onboardingHotkeyTranslator, i18n.zh.onboardingHotkeyReplace]) {
      const field = screen.getByText(label, { selector: '.onboarding-field-label' }).closest('.onboarding-form-row') as HTMLElement
      expect(within(field).queryByRole('button', { name: i18n.zh.hotkeyClear })).not.toBeInTheDocument()
    }
    fireEvent.click(within(row).getByRole('button', { name: i18n.zh.hotkeyClear }))
    expect(latest.chatHotkey).toBe('')
    expect(within(row).queryByRole('button', { name: i18n.zh.hotkeyClear })).not.toBeInTheDocument()
  })

  it('reports chat search as enabled independently from Lens search', () => {
    const settings = makeSettings({ providers: [makeProvider()] })
    settings.lens.webSearch = { enabled: false, provider: 'tavily', tavilyApiKey: 'key', exaApiKey: '', maxResults: 5, searchDepth: 'basic' }
    render(<DoneStep t={i18n.zh} lang="zh" settings={settings} />)
    const summary = within(screen.getByText(i18n.zh.onboardingDoneSectionModels).closest('.ob-block') as HTMLElement)
    const chatRow = summary.getByText(`${i18n.zh.webSearchChatSection} · ${i18n.zh.onboardingDoneWebSearch}`).closest('.onboarding-summary-row') as HTMLElement
    const lensRow = summary.getByText(`${i18n.zh.webSearchLensSection} · ${i18n.zh.onboardingDoneWebSearch}`).closest('.onboarding-summary-row') as HTMLElement
    expect(within(chatRow).getByText(i18n.zh.enabled)).toBeInTheDocument()
    expect(within(lensRow).getByText(i18n.zh.onboardingDoneDisabled)).toBeInTheDocument()
  })
})
