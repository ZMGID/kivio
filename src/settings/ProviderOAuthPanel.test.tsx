import { render } from '../test/renderWithNotices'
import { act, fireEvent, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api, providerAuthenticationReady, type ProviderOAuthLogin, type ProviderOAuthPoll, type ProviderProxyMode } from '../api/tauri'
import { ProviderOAuthPanel } from './ProviderOAuthPanel'
import { makeProvider, makeSettings } from './tabs/testFixtures'

vi.mock('../api/tauri', async () => {
  const actual = await vi.importActual<typeof import('../api/tauri')>('../api/tauri')
  return { ...actual, api: {
    providerOAuthStart: vi.fn(), providerOAuthPoll: vi.fn(), providerOAuthCancel: vi.fn(),
    providerOAuthDisconnect: vi.fn(), providerOAuthChatGPTAccounts: vi.fn(), openExternal: vi.fn(),
    providerOAuthAccount: vi.fn(async () => ({ email: null, name: null, accountId: "test-account" })),
  } }
})
const login: ProviderOAuthLogin = { loginId: 'login-1', userCode: 'ABCD-1234', verificationUrl: 'https://example.com/device', interval: 3, expiresAt: 1900000000 }
function setup(kind: 'kimi' | 'codex' = 'kimi', proxyMode: ProviderProxyMode = 'inherit') {
  const base = makeProvider({ request: { proxyMode } })
  const provider = { ...base, request: { ...base.request, oauth: { provider: kind } } }
  const update = vi.fn()
  return { ...render(<ProviderOAuthPanel settings={makeSettings()} onFetchModels={vi.fn()} provider={provider} lang="zh" onUpdateProvider={update} />), update, provider }
}
async function start() {
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: '登录授权' })) })
}
describe('model OAuth onboarding', () => {
  it('uses the browser callback flow for Antigravity without showing a device code', async () => {
    const base = makeProvider()
    const provider = { ...base, request: { ...base.request, oauth: { provider: 'antigravity' as const } } }
    const browserLogin = { ...login, userCode: '', verificationUrl: 'https://accounts.google.com/o/oauth2/v2/auth' }
    vi.mocked(api.providerOAuthStart).mockResolvedValue(browserLogin)
    render(<ProviderOAuthPanel settings={makeSettings()} onFetchModels={vi.fn()} provider={provider} lang="zh" onUpdateProvider={vi.fn()} />)
    await start()
    expect(api.providerOAuthStart).toHaveBeenCalledWith({ provider: 'antigravity', proxyMode: 'inherit' })
    expect(screen.getByText(/请在浏览器中完成 Google 登录/)).toBeInTheDocument()
    expect(screen.queryByText(/输入设备码/)).toBeNull()
    expect(api.openExternal).toHaveBeenCalledWith(browserLogin.verificationUrl)
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    expect(api.providerOAuthCancel).toHaveBeenCalledWith(login.loginId)
  })
  beforeEach(() => {
    vi.useFakeTimers(); vi.resetAllMocks()
    vi.mocked(api.providerOAuthStart).mockResolvedValue(login)
    vi.mocked(api.openExternal).mockResolvedValue(undefined)
    vi.mocked(api.providerOAuthCancel).mockResolvedValue(undefined)
    vi.mocked(api.providerOAuthDisconnect).mockResolvedValue(null)
  })
  afterEach(() => vi.useRealTimers())
  it('shows the device code and opens the provider authorization page', async () => {
    setup(); await start()
    expect(screen.getByText('ABCD-1234')).toBeTruthy()
    expect(api.openExternal).toHaveBeenCalledWith(login.verificationUrl)
    expect(api.providerOAuthStart).toHaveBeenCalledWith({ provider: 'kimi', proxyMode: 'inherit' })
  })
  it.each(['kimi', 'codex'] as const)('opens device authorization and saves the credential reference for %s', async (kind) => {
    const { update, provider } = setup(kind)
    const auth = { provider: kind, credentialId: 'credential-1' }
    vi.mocked(api.providerOAuthPoll).mockResolvedValue({ status: 'authorized', interval: 0, auth })
    await start(); await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(api.providerOAuthStart).toHaveBeenCalledWith({ provider: kind, proxyMode: 'inherit' })
    expect(update).toHaveBeenCalledWith(provider.id, { request: { ...provider.request, oauth: auth } })
    expect(screen.queryByText('ABCD-1234')).toBeNull()
    expect(JSON.stringify(update.mock.calls)).not.toContain('access_token')
  })
  it('honors a longer polling interval from the provider', async () => {
    setup(); vi.mocked(api.providerOAuthPoll).mockResolvedValue({ status: 'pending', interval: 10, auth: null })
    await start(); await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    await act(async () => { await vi.advanceTimersByTimeAsync(9000) })
    expect(api.providerOAuthPoll).toHaveBeenCalledTimes(1)
    await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(api.providerOAuthPoll).toHaveBeenCalledTimes(2)
  })
  it('cancels a start response that arrives after the user cancels', async () => {
    let resolve!: (value: ProviderOAuthLogin) => void
    vi.mocked(api.providerOAuthStart).mockImplementation(() => new Promise(r => { resolve = r }))
    setup(); await start()
    fireEvent.click(screen.getByRole('button', { name: '取消' }))
    await act(async () => { resolve(login) })
    expect(api.providerOAuthCancel).toHaveBeenCalledWith(login.loginId)
    expect(api.openExternal).not.toHaveBeenCalled()
  })
  it('uses the login proxy mode when removing a credential that arrived after unmount', async () => {
    let resolve!: (value: ProviderOAuthPoll) => void
    vi.mocked(api.providerOAuthPoll).mockImplementation(() => new Promise(r => { resolve = r }))
    const { unmount, update } = setup('kimi', 'direct'); await start()
    expect(api.providerOAuthStart).toHaveBeenCalledWith({ provider: 'kimi', proxyMode: 'direct' })
    await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    unmount()
    await act(async () => { resolve({ status: 'authorized', interval: 0, auth: { provider: 'kimi', credentialId: 'late' } }) })
    expect(api.providerOAuthDisconnect).toHaveBeenCalledWith({ credentialId: 'late', proxyMode: 'direct' })
    expect(update).not.toHaveBeenCalled()
  })
  it('shows authorization failures and permits another attempt', async () => {
    setup(); vi.mocked(api.providerOAuthPoll).mockRejectedValue(new Error('Login expired'))
    await start(); await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(screen.getByRole('alert').textContent).toContain('Login expired')
    expect(screen.getByRole('button', { name: '登录授权' })).not.toBeDisabled()
  })
  it('distinguishes registrations sharing an email and resumes the one selected', async () => {
    const base = makeProvider()
    const account = { email: 'work@example.test', subject: 'work', connected: false, planEnabled: false }
    vi.mocked(api.providerOAuthChatGPTAccounts).mockResolvedValue([
      { ...account, credentialId: 'reg-aaaa1111', clientId: 'client-one' },
      { ...account, credentialId: 'reg-bbbb2222', clientId: 'client-two' },
    ])
    const provider = { ...base, request: { ...base.request, oauth: { provider: 'chatgpt' as const } } }
    render(<ProviderOAuthPanel settings={makeSettings()} onFetchModels={vi.fn()} provider={provider} lang="zh" onUpdateProvider={vi.fn()} />)
    await act(async () => {})
    fireEvent.click(screen.getByRole('button', { name: '登录账号' }))
    expect(screen.getByRole('option', { name: 'work@example.test · aaaa1111' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('option', { name: 'work@example.test · bbbb2222' }))
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '使用 ChatGPT 登录' })) })
    expect(api.providerOAuthStart).toHaveBeenCalledWith({ provider: 'chatgpt', credentialId: 'reg-bbbb2222', proxyMode: 'inherit' })
  })

  it.each(['failed', 'cancelled'])('resumes the issued ChatGPT client after a %s exchange and after reopening', async outcome => {
    const base = makeProvider()
    const provider = { ...base, request: { ...base.request, oauth: { provider: 'chatgpt' as const } } }
    const panel = <ProviderOAuthPanel settings={makeSettings()} onFetchModels={vi.fn()} provider={provider} lang="zh" onUpdateProvider={vi.fn()} />
    const pending = { credentialId: 'reg-ab123456', clientId: 'client-pending', subject: null, email: null, connected: false, planEnabled: false }
    vi.mocked(api.providerOAuthChatGPTAccounts).mockResolvedValueOnce([]).mockResolvedValue([pending])
    vi.mocked(api.providerOAuthPoll).mockRejectedValue(new Error('Code exchange failed'))
    const first = render(panel)
    await act(async () => {})
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '使用 ChatGPT 登录' })) })
    if (outcome === 'failed') {
      await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    } else {
      await act(async () => { fireEvent.click(screen.getByRole('button', { name: '取消' })) })
    }
    expect(screen.getByRole('button', { name: '登录账号' })).toHaveTextContent('待完成授权 · ab123456')
    await act(async () => { fireEvent.click(screen.getByRole('button', { name: '继续授权' })) })
    expect(api.providerOAuthStart).toHaveBeenLastCalledWith({ provider: 'chatgpt', credentialId: 'reg-ab123456', proxyMode: 'inherit' })
    first.unmount()
    render(panel)
    await act(async () => {})
    expect(screen.getByRole('button', { name: '继续授权' })).toBeEnabled()
    expect(screen.queryByRole('button', { name: '断开授权' })).toBeNull()
  })

  it('requires an OAuth reference even when old API keys remain', () => {
    const { provider } = setup()
    expect(providerAuthenticationReady({ ...provider, apiKeys: ['old-key'] })).toBe(false)
    expect(providerAuthenticationReady({ ...provider, apiKeys: [], request: { ...provider.request, oauth: { provider: 'kimi', credentialId: 'id' } } })).toBe(true)
  })
})
