import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, expect, it, vi } from 'vitest'
import userEvent from '@testing-library/user-event'
import type { McpServerStatePayload, McpServerStatus, OAuthDevicePrompt, Settings } from '../api/tauri'
import { LangContext } from '../components/i18n'

const mocks = vi.hoisted(() => ({
  oauth: vi.fn(),
  test: vi.fn(),
  status: vi.fn(),
  listen: vi.fn(),
  settings: {} as Settings,
}))

vi.mock('../api/tauri', () => ({ api: {
  connectorOauthConnect: mocks.oauth,
  chatMcpTestServer: mocks.test,
  onMcpServerState: mocks.listen,
  chatMcpServerStatus: mocks.status,
  chatSubagentRoles: async () => [],
} }))
vi.mock('../api/settingsCache', () => ({
  peekSettings: () => mocks.settings,
  refreshSettings: async () => mocks.settings,
  subscribeSettings: () => () => {},
  updateSettingsCached: async (update: (settings: Settings) => Settings) => {
    mocks.settings = update(mocks.settings)
    return mocks.settings
  },
}))
vi.mock('./McpRegistryBrowser', () => ({ McpRegistryBrowser: () => null }))

import { McpCenter } from './McpCenter'

beforeEach(() => {
  vi.resetAllMocks()
  mocks.listen.mockResolvedValue(() => {})
  mocks.status.mockResolvedValue({ serverId: 'github', state: { kind: 'disconnected' } })
  mocks.settings = { chatTools: { servers: [{
    id: 'github', name: 'github', enabled: true, transport: 'streamable_http',
    url: 'https://api.githubcopilot.com/mcp', command: '', args: [], env: {},
    headers: { 'X-Custom': 'keep' }, enabledTools: [],
  }] } } as unknown as Settings
  mocks.test.mockResolvedValue({ success: true, tools: [] })
})

it('shows the sanitized server icon from a connected snapshot', async () => {
  const src = 'data:image/png;base64,aWNvbg=='
  mocks.status.mockResolvedValue({ serverId: 'github', state: { kind: 'connected' }, icons: [{ src }] })
  const { container } = render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  await waitFor(() => expect(container.querySelector('img')).toHaveAttribute('src', src))
})

it('clears a search when adding a server, expands it for editing, and retains edits after collapse', async () => {
  render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  const search = await screen.findByRole('textbox', { name: '搜索 MCP 服务器...' })
  fireEvent.change(search, { target: { value: 'no-such-server' } })
  expect(screen.queryByRole('button', { name: /github/ })).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: '添加' }))
  fireEvent.click(screen.getByRole('menuitem', { name: '手动添加' }))
  const name = await screen.findByLabelText('名称')
  expect(search).toHaveValue('')
  fireEvent.change(name, { target: { value: 'Local Test' } })
  await waitFor(() => expect(mocks.settings.chatTools.servers.some(server => server.name === 'Local Test')).toBe(true))
  fireEvent.click(screen.getByRole('button', { name: /Local Test/ }))
  expect(screen.queryByLabelText('名称')).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: /Local Test/ }))
  expect(screen.getByLabelText('名称')).toHaveValue('Local Test')
})

it('keeps a server when deletion is cancelled and removes it only after confirmation', async () => {
  const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false)
  try {
    render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
    fireEvent.click(await screen.findByRole('button', { name: /github/ }))
    fireEvent.click(screen.getByRole('button', { name: '删除 MCP 服务器' }))
    await waitFor(() => expect(confirm).toHaveBeenCalledOnce())
    expect(mocks.settings.chatTools.servers).toHaveLength(1)
    expect(screen.getByLabelText('名称')).toBeVisible()
    confirm.mockReturnValue(true)
    fireEvent.click(screen.getByRole('button', { name: '删除 MCP 服务器' }))
    await waitFor(() => expect(mocks.settings.chatTools.servers).toHaveLength(0))
    expect(screen.queryByRole('button', { name: /github/ })).toBeNull()
  } finally {
    confirm.mockRestore()
  }
})

it('ignores an icon snapshot that finishes after a disconnect event', async () => {
  let finish!: (status: McpServerStatus) => void
  let listener: ((payload: McpServerStatePayload) => void) | undefined
  mocks.status.mockImplementationOnce(() => new Promise<McpServerStatus>(resolve => { finish = resolve }))
  mocks.listen.mockImplementation((callback: (payload: McpServerStatePayload) => void) => {
    listener = callback
    return Promise.resolve(() => {})
  })
  const { container } = render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  await screen.findByRole('button', { name: /github/ })
  await act(async () => {
    listener?.({ serverId: 'github', state: { kind: 'disconnected' } })
    finish({ serverId: 'github', state: { kind: 'connected' }, handshakeCount: 1, stderrTail: '',
      icons: [{ src: 'data:image/png;base64,bGF0ZQ==' }] })
  })
  expect(container.querySelector('img')).toBeNull()
})

it('shows icon metadata from the one-shot connection test', async () => {
  const src = 'data:image/png;base64,dGVzdA=='
  mocks.test.mockResolvedValueOnce({ success: true, tools: [], icons: [{ src }] })
  const { container } = render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /github/ }))
  fireEvent.click(screen.getByRole('button', { name: '测试连接' }))
  await waitFor(() => expect(container.querySelector('img')).toHaveAttribute('src', src))
})

it('offers app configuration after missing-DCR failure and uses it for browser authorization', async () => {
  mocks.settings.chatTools.servers[0].headers.authorization = 'Bearer expired-token'
  mocks.oauth.mockRejectedValueOnce('OAUTH_CLIENT_REQUIRED: registered client required')
  render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /github/ }))
  fireEvent.click(screen.getByRole('button', { name: 'OAuth 授权' }))
  const clientId = await screen.findByLabelText('Client ID')
  await waitFor(() => expect(clientId.closest('details')?.open).toBe(true))
  fireEvent.change(clientId, { target: { value: 'kivio-app' } })
  fireEvent.change(screen.getByLabelText('Client Secret'), { target: { value: 'test-secret' } })
  await userEvent.type(screen.getByLabelText('Scopes'), 'repo read:org')
  const auth = { kind: 'oauth', accessToken: 'test-token', clientId: 'kivio-app', clientSecret: 'test-secret', scopes: ['repo', 'read:org'] }
  mocks.oauth.mockResolvedValueOnce({ headers: { Authorization: 'Bearer test-token' }, auth })
  fireEvent.click(screen.getByRole('button', { name: 'OAuth 授权' }))
  await waitFor(() => expect(mocks.oauth).toHaveBeenLastCalledWith({
    url: 'https://api.githubcopilot.com/mcp', name: 'github',
    client: { clientId: 'kivio-app', clientSecret: 'test-secret', scopes: ['repo', 'read:org'] },
  }, expect.any(Function), expect.any(AbortSignal)))
  await waitFor(() => expect(mocks.settings.chatTools.servers[0].auth).toEqual(auth))
  expect(mocks.settings.chatTools.servers[0].headers).toEqual({ 'X-Custom': 'keep', Authorization: 'Bearer test-token' })
  expect(mocks.test).toHaveBeenCalledWith(mocks.settings.chatTools.servers[0], undefined)
})

it('keeps OAuth credentials for a plugin’s managed MCP server', async () => {
  const server = {
    ...mocks.settings.chatTools.servers[0],
    id: 'plugin-package-notion', connectorId: 'plugin:package:notion',
    name: 'notion / notion', url: 'https://mcp.notion.com/mcp',
  }
  mocks.settings.chatTools.servers = [server]
  const auth = { kind: 'oauth', accessToken: 'test-token', clientId: 'test-client' }
  const headers = { 'X-Custom': 'keep', Authorization: 'Bearer test-token' }
  mocks.oauth.mockResolvedValueOnce({ headers: { Authorization: headers.Authorization }, auth })
  render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /notion \/ notion/ }))
  fireEvent.click(screen.getByRole('button', { name: 'OAuth 授权' }))
  await waitFor(() => expect(mocks.test).toHaveBeenCalledWith({ ...server, auth, headers }, undefined))
  expect(mocks.settings.chatTools.servers).toEqual([{ ...server, auth, headers }])
})

it('saves request headers for a managed MCP without changing its address or exposing its OAuth token', async () => {
  const server = {
    ...mocks.settings.chatTools.servers[0],
    id: 'plugin-package-example', connectorId: 'plugin:package:example',
    name: 'example / maps', url: 'https://example.com/mcp',
    headers: { Authorization: 'Bearer test-token' },
    auth: { kind: 'oauth', accessToken: 'test-token' },
  }
  mocks.settings.chatTools.servers = [server]
  render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /example \/ maps/ }))
  const headers = screen.getByRole('textbox', { name: /请求头/ })
  expect(headers).toHaveValue('')
  fireEvent.change(headers, { target: { value: 'X-Goog-Api-Key=test-key' } })
  fireEvent.click(screen.getByRole('button', { name: '保存' }))
  await waitFor(() => expect(mocks.settings.chatTools.servers).toEqual([{
    ...server, headers: { Authorization: 'Bearer test-token', 'X-Goog-Api-Key': 'test-key' },
  }]))
  expect(headers).toHaveValue('X-Goog-Api-Key=test-key')
})

it('uses built-in GitHub authorization without reusing the maintainers app secret', async () => {
  mocks.settings.chatTools.servers[0].auth = { kind: 'oauth', accessToken: 'old-token', clientId: 'legacy-app', clientSecret: 'legacy-secret' }
  let finish!: (value: unknown) => void
  mocks.oauth.mockImplementationOnce((_args: unknown, onPrompt: (prompt: OAuthDevicePrompt) => void) => {
    onPrompt({ userCode: 'ABCD-EFGH', verificationUri: 'https://github.com/login/device', expiresIn: 900 })
    return new Promise(resolve => { finish = resolve })
  })
  render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /github/ }))
  fireEvent.click(screen.getByRole('button', { name: 'OAuth 授权' }))
  expect(await screen.findByRole('dialog', { name: '连接 GitHub' })).toHaveTextContent('ABCD-EFGH')
  expect(mocks.oauth.mock.calls[0][0].client).toBeUndefined()
  expect(screen.getByRole('button', { name: '取消' })).toBeEnabled()
  const auth = { kind: 'oauth', accessToken: 'new-token', clientId: 'built-in-app', scopes: ['public_repo'] }
  finish({ headers: { Authorization: 'Bearer new-token' }, auth })
  await waitFor(() => expect(mocks.settings.chatTools.servers[0].auth).toEqual(auth))
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
})

it.each(['cancel', 'unmount'])('does not persist a device authorization result after %s', async (action) => {
  let finish!: (value: unknown) => void
  let signal!: AbortSignal
  mocks.oauth.mockImplementationOnce((_args: unknown, onPrompt: (prompt: OAuthDevicePrompt) => void, abort: AbortSignal) => {
    signal = abort
    onPrompt({ userCode: 'ABCD-EFGH', verificationUri: 'https://github.com/login/device', expiresIn: 900 })
    return new Promise(resolve => { finish = resolve })
  })
  const view = render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /github/ }))
  fireEvent.click(screen.getByRole('button', { name: 'OAuth 授权' }))
  await screen.findByRole('dialog')
  if (action === 'cancel') fireEvent.click(screen.getByRole('button', { name: '取消' }))
  else view.unmount()
  expect(signal.aborted).toBe(true)
  finish({ headers: { Authorization: 'Bearer late-token' }, auth: { kind: 'oauth', accessToken: 'late-token' } })
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
  expect(mocks.settings.chatTools.servers[0].auth).toBeUndefined()
  expect(mocks.test).not.toHaveBeenCalled()
})

it('does not save a late authorization result onto a changed server URL', async () => {
  let finish!: (value: unknown) => void
  mocks.oauth.mockImplementationOnce(() => new Promise((resolve) => { finish = resolve }))
  render(<LangContext.Provider value="zh"><McpCenter /></LangContext.Provider>)
  fireEvent.click(await screen.findByRole('button', { name: /github/ }))
  fireEvent.click(screen.getByRole('button', { name: 'OAuth 授权' }))
  await waitFor(() => expect(mocks.oauth).toHaveBeenCalledOnce())
  mocks.settings.chatTools.servers[0].url = 'https://another.example/mcp'
  finish({ headers: { Authorization: 'Bearer old-site-token' }, auth: { kind: 'oauth', accessToken: 'old-site-token' } })
  await screen.findByText('服务器地址已更改，请重新授权。')
  expect(mocks.settings.chatTools.servers[0].auth).toBeUndefined()
  expect(mocks.settings.chatTools.servers[0].headers).toEqual({ 'X-Custom': 'keep' })
  expect(mocks.test).not.toHaveBeenCalled()
})

it.each([
  { lang: 'zh', advanced: '高级设置', label: '最大并发任务数', unlimited: '不限制' },
  { lang: 'en', advanced: 'Advanced', label: 'Maximum concurrent tasks', unlimited: 'Unlimited' },
] as const)('shows and saves task concurrency in $lang', async ({ lang, advanced, label, unlimited }) => {
  mocks.settings.chatTools.taskMaxRecursionDepth = -1
  mocks.settings.chatTools.taskSoftRequestBudget = 0
  const { unmount } = render(<LangContext.Provider value={lang}><McpCenter /></LangContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: advanced }))

  const select = await screen.findByRole('button', { name: label })
  expect(select).toHaveTextContent('32')
  fireEvent.click(select)
  fireEvent.click(screen.getByRole('option', { name: unlimited }))
  await waitFor(() => expect(mocks.settings.chatTools.taskMaxConcurrency).toBe(0))
  expect(select).toHaveTextContent(unlimited)
  expect(mocks.settings.chatTools.taskMaxRecursionDepth).toBe(-1)
  expect(mocks.settings.chatTools.taskSoftRequestBudget).toBe(0)

  unmount()
  render(<LangContext.Provider value={lang}><McpCenter /></LangContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: advanced }))
  const restored = await screen.findByRole('button', { name: label })
  expect(restored).toHaveTextContent(unlimited)
  fireEvent.click(restored)
  expect(screen.getByRole('option', { name: unlimited })).toHaveAttribute('aria-selected', 'true')
  fireEvent.click(screen.getByRole('option', { name: '64' }))
  await waitFor(() => expect(mocks.settings.chatTools.taskMaxConcurrency).toBe(64))
  expect(restored).toHaveTextContent('64')
})

it('shows a valid non-preset task concurrency without changing it', async () => {
  mocks.settings.chatTools.taskMaxConcurrency = 197
  render(<LangContext.Provider value="en"><McpCenter /></LangContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: 'Advanced' }))
  expect(await screen.findByRole('button', { name: 'Maximum concurrent tasks' })).toHaveTextContent('197')
  expect(mocks.settings.chatTools.taskMaxConcurrency).toBe(197)
})
