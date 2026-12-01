import { useState } from 'react'
import { act, fireEvent } from '@testing-library/react'
import { api, providerAuthenticationReady } from '../../api/tauri'
import { useProviderCatalogController } from '../useProviderCatalogController'
import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import { ProvidersTab } from './ProvidersTab'
import { makeSettings, makeProvider } from './testFixtures'
import { i18n } from '../../components/i18n'

const t = i18n.zh

vi.mock('../../api/tauri', async () => {
  const actual = await vi.importActual<Record<string, unknown>>('../../api/tauri')
  return { ...actual, api: {
    openExternal: vi.fn(), providerOAuthChatGPTAccounts: vi.fn(), providerOAuthStart: vi.fn(),
    providerOAuthPoll: vi.fn(), providerOAuthDisconnect: vi.fn(), fetchModelCatalog: vi.fn(),
  } }
})

vi.mock('../providerPresets', () => ({
  PROVIDER_PRESETS: [
    { name: 'Beta Test', baseUrl: 'https://beta.example/v1' },
    { name: 'Alpha Test', baseUrl: 'https://alpha.example/v1', sponsored: true },
    { name: 'Gamma Test', baseUrl: 'https://gamma.example/v1' },
  ],
}))

type Props = Parameters<typeof ProvidersTab>[0]

/**
 * 回归重点：
 *   1. 列表级（已添加卡片 / 可添加预设）与详情级的切换
 *   2. 密钥池的显隐、增删按 index 作用到正确的那一条
 *   3. 各回调不串（更新 / 删除 / 模型抽屉 / 测试连接）
 */
function buildProps(overrides: Partial<Props> = {}): Props {
  const provider = makeProvider({ apiKeys: ['sk-aaa', 'sk-bbb'] })
  const props: Props = {
    settings: makeSettings({ providers: [provider] }),
    t,
    lang: 'zh',
    selectedProvider: provider,
    gzipInfoOpen: new Set<string>(),
    onSelectProvider: vi.fn(),
    onReorderProviders: vi.fn(),
    onAddProvider: vi.fn(),
    onAddProviderFromPreset: vi.fn(),
    onUpdateProvider: vi.fn(),
    onSetProviderIcon: vi.fn(),
    onRequestDeleteProvider: vi.fn(),
    onToggleGzipInfo: vi.fn(),
    onOpenModelPicker: vi.fn(),
    onFetchModels: vi.fn(),
    onOpenModelTest: vi.fn(),
    onOpenModelDrawer: vi.fn(),
    onRemoveEnabledModel: vi.fn(),
    ...overrides,
  }
  return props
}

function renderTab(overrides: Partial<Props> = {}) {
  const props = buildProps(overrides)
  const view = render(<ProvidersTab {...props} />)
  return { props, rerender: (next: Props) => view.rerender(<ProvidersTab {...next} />) }
}

/** 列表里点开一家供应商的详情。 */
async function openDetail(name = 'OpenAI') {
  await userEvent.click(screen.getByRole('button', { name }))
}

/** 只有一家供应商时直接渲染并进入它的详情。 */
async function renderDetail(provider = makeProvider({ apiKeys: ['sk-aaa', 'sk-bbb'] })) {
  const view = renderTab({ selectedProvider: provider, settings: makeSettings({ providers: [provider] }) })
  await openDetail(provider.name)
  return view
}

describe('ProvidersTab 列表', () => {
  it('默认显示已添加的供应商卡片，不直接展开详情', () => {
    renderTab()
    const card = screen.getByRole('button', { name: 'OpenAI' })
    expect(within(card).getByText('https://api.openai.com/v1')).toBeTruthy()
    expect(within(card).getByText('1 个模型')).toBeTruthy()
    expect(screen.queryByText(t.baseUrl)).toBeNull()
  })

  it('点卡片进入详情，返回后回到列表', async () => {
    const { props } = renderTab()
    await openDetail()
    expect(props.onSelectProvider).toHaveBeenCalledWith('p1')
    expect(screen.getByText(t.baseUrl)).toBeTruthy()
    expect(screen.getByDisplayValue('https://api.openai.com/v1')).toBeTruthy()

    await userEvent.click(screen.getByRole('button', { name: '全部供应商' }))
    expect(screen.queryByText(t.baseUrl)).toBeNull()
    expect(screen.getByRole('button', { name: 'OpenAI' })).toBeTruthy()
  })

  it('卡片上的开关、删除不会顺带打开详情', async () => {
    const { props } = renderTab()
    await userEvent.click(screen.getByRole('switch', { name: '启用 OpenAI' }))
    expect(props.onUpdateProvider).toHaveBeenCalledWith('p1', { enabled: false })
    await userEvent.click(screen.getByRole('button', { name: t.deleteProvider }))
    expect(props.onRequestDeleteProvider).toHaveBeenCalledWith('p1')
    expect(screen.queryByText(t.baseUrl)).toBeNull()
  })

  it('未授权的账号型供应商在卡片上标出未登录', () => {
    const provider = makeProvider({ apiKeys: [], request: { oauth: { provider: 'kimi' } } })
    renderTab({ selectedProvider: provider, settings: makeSettings({ providers: [provider] }) })
    expect(within(screen.getByRole('button', { name: 'OpenAI' })).getByText('未登录')).toBeInTheDocument()
  })

  it('供应商被删除后从详情退回列表', async () => {
    const { props, rerender } = renderTab()
    await openDetail()
    rerender({ ...props, selectedProvider: undefined, settings: makeSettings({ providers: [] }) })
    expect(screen.queryByText(t.baseUrl)).toBeNull()
    expect(screen.getByText(/还没有供应商/)).toBeTruthy()
  })

  it('预设不直接铺在列表页，只在添加流程里出现', async () => {
    renderTab()
    expect(screen.queryByRole('button', { name: /Alpha Test/ })).toBeNull()
    expect(screen.queryByRole('dialog')).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: t.addProvider }))
    const dialog = screen.getByRole('dialog', { name: t.addProvider })
    expect(within(dialog).getByRole('button', { name: /Alpha Test/ })).toBeTruthy()
    expect(within(dialog).getByRole('button', { name: t.presetCustom })).toBeTruthy()
  })

  it('添加流程里选预设：赞助位在前，选中后添加并关闭弹窗', async () => {
    const { props } = renderTab()
    await userEvent.click(screen.getByRole('button', { name: t.addProvider }))
    const dialog = screen.getByRole('dialog')
    expect(props.onAddProvider).not.toHaveBeenCalled()
    const sponsored = within(dialog).getByRole('button', { name: /Alpha Test/ })
    const regular = within(dialog).getByRole('button', { name: /Beta Test/ })
    expect(sponsored.compareDocumentPosition(regular) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    await userEvent.click(sponsored)
    expect(props.onAddProviderFromPreset).toHaveBeenCalledWith({
      name: 'Alpha Test', baseUrl: 'https://alpha.example/v1', sponsored: true,
    })
    expect(screen.queryByRole('dialog')).toBeNull()
  })

  it('添加流程里选自定义配置：创建空白供应商，外壳选中后直接进入详情', async () => {
    const { props, rerender } = renderTab()
    await userEvent.click(screen.getByRole('button', { name: t.addProvider }))
    await userEvent.click(screen.getByRole('button', { name: t.presetCustom }))
    expect(props.onAddProvider).toHaveBeenCalled()
    expect(props.onAddProviderFromPreset).not.toHaveBeenCalled()
    expect(screen.queryByRole('dialog')).toBeNull()

    const created = makeProvider({ id: 'p-new', name: '', baseUrl: '', apiKeys: [], enabledModels: [] })
    rerender({
      ...props,
      selectedProvider: created,
      settings: makeSettings({ providers: [...props.settings.providers, created] }),
    })
    expect(screen.getByText(t.baseUrl)).toBeTruthy()
    expect(screen.getByRole('textbox', { name: t.providerName })).toHaveValue('')
  })

  it('添加弹窗内可搜索预设；关闭后不添加任何东西', async () => {
    const { props } = renderTab()
    await userEvent.click(screen.getByRole('button', { name: t.addProvider }))
    const dialog = screen.getByRole('dialog')
    await userEvent.type(within(dialog).getByPlaceholderText(t.presetProvidersSearch), 'alpha')
    expect(within(dialog).getByRole('button', { name: /Alpha Test/ })).toBeTruthy()
    expect(within(dialog).queryByRole('button', { name: /Beta Test/ })).toBeNull()

    await userEvent.click(within(dialog).getByRole('button', { name: '关闭' }))
    expect(screen.queryByRole('dialog')).toBeNull()
    expect(props.onAddProvider).not.toHaveBeenCalled()
    expect(props.onAddProviderFromPreset).not.toHaveBeenCalled()
  })

  it('列表页搜索过滤已添加的供应商', async () => {
    const other = makeProvider({ id: 'p2', name: 'Anthropic', baseUrl: 'https://api.anthropic.com' })
    const provider = makeProvider()
    renderTab({ selectedProvider: provider, settings: makeSettings({ providers: [provider, other] }) })
    await userEvent.type(screen.getByPlaceholderText(t.presetProvidersSearch), 'anthropic')
    expect(screen.getByRole('button', { name: 'Anthropic' })).toBeTruthy()
    expect(screen.queryByRole('button', { name: 'OpenAI' })).toBeNull()
  })

  it('多于一家且未搜索时才显示拖拽手柄', async () => {
    const other = makeProvider({ id: 'p2', name: 'Anthropic' })
    const { props, rerender } = renderTab()
    expect(screen.queryByRole('button', { name: '拖动调整顺序' })).toBeNull()
    rerender({ ...props, settings: makeSettings({ providers: [...props.settings.providers, other] }) })
    expect(screen.getAllByRole('button', { name: '拖动调整顺序' })).toHaveLength(2)
    await userEvent.type(screen.getByPlaceholderText(t.presetProvidersSearch), 'o')
    expect(screen.queryByRole('button', { name: '拖动调整顺序' })).toBeNull()
  })
})

describe('ProvidersTab 详情', () => {
  it('OpenCode Free enables model management without a key field', async () => {
    const provider = makeProvider({ name: 'OpenCode Free', baseUrl: 'https://opencode.ai/zen/v1', apiKeys: [] })
    const { props } = await renderDetail(provider)
    expect(screen.getByText(/免费模型，无需账号/)).toBeInTheDocument()
    expect(document.querySelectorAll('input[type="password"]')).toHaveLength(0)
    const manage = screen.getByRole('button', { name: /管理模型/ })
    expect(manage).toBeEnabled()
    await userEvent.click(manage)
    expect(props.onOpenModelPicker).toHaveBeenCalled()
  })

  it('密钥默认掩码显示，池中每条各一行', async () => {
    await renderDetail()
    // 两条密钥 → 两个 password 输入
    expect(document.querySelectorAll('input[type="password"]')).toHaveLength(2)
  })

  it('revealedKeys 只解掩指定那一条', async () => {
    await renderDetail()
    await userEvent.click(screen.getAllByRole('button', { name: '显示密钥' })[0])
    expect(document.querySelectorAll('input[type="password"]')).toHaveLength(1)
    expect(screen.getByDisplayValue('sk-aaa')).toBeTruthy()
  })

  it('删除密钥按 index 作用（删第 2 条时保留第 1 条）', async () => {
    const { props } = await renderDetail()
    const removes = document.querySelectorAll<HTMLButtonElement>('.kv-icon-btn[aria-label="移除"]')
    await userEvent.click(removes[1])
    expect(props.onUpdateProvider).toHaveBeenCalledWith('p1', { apiKeys: ['sk-aaa'], disabledKeyIndices: [] })
  })

  it('两个 Key 都可以启用，关闭一条保留另一条', async () => {
    const { props } = await renderDetail()
    expect(screen.getByRole('switch', { name: '启用 Key 1' })).toBeChecked()
    const second = screen.getByRole('switch', { name: '启用 Key 2' })
    expect(second).toBeChecked()
    await userEvent.click(second)
    expect(props.onUpdateProvider).toHaveBeenCalledWith('p1', { apiKeys: ['sk-aaa', 'sk-bbb'], disabledKeyIndices: [1] })
  })

  it('停用的 Key 调整位置后仍是停用', async () => {
    const { props } = await renderDetail(makeProvider({ apiKeys: ['a', 'b'], disabledKeyIndices: [1] }))
    const handle = screen.getByRole('button', { name: /调整 Key 2/ })
    fireEvent.keyDown(handle, { key: 'ArrowUp' })
    expect(props.onUpdateProvider).toHaveBeenCalledWith('p1', { apiKeys: ['b', 'a'], disabledKeyIndices: [0] })
  })

  it('单条 Key 可以关闭，全部关闭会显示恢复提示', async () => {
    await renderDetail(makeProvider({ apiKeys: ['sk-only'], disabledKeyIndices: [0] }))
    expect(screen.getByRole('switch', { name: '启用 Key 1' })).not.toBeChecked()
    expect(screen.getByText(t.apiKeysAllOff)).toBeVisible()
    expect(screen.getByRole('button', { name: t.testConnection })).toBeDisabled()
  })

  it('新增密钥追加空串而非覆盖', async () => {
    const { props } = await renderDetail()
    await userEvent.click(screen.getByRole('button', { name: t.addKey }))
    expect(props.onUpdateProvider).toHaveBeenCalledWith('p1', { apiKeys: ['sk-aaa', 'sk-bbb', ''] })
  })

  it('删除供应商走 onRequestDeleteProvider（不直接删）', async () => {
    const { props } = await renderDetail()
    await userEvent.click(screen.getByRole('button', { name: t.deleteProvider }))
    expect(props.onRequestDeleteProvider).toHaveBeenCalledWith('p1')
    expect(props.onUpdateProvider).not.toHaveBeenCalled()
  })

  it('顶栏开关启停供应商', async () => {
    const { props } = await renderDetail()
    await userEvent.click(screen.getByRole('switch', { name: '启用供应商' }))
    expect(props.onUpdateProvider).toHaveBeenCalledWith('p1', { enabled: false })
  })

  it('测试连接与模型管理是两个不同回调', async () => {
    const { props } = await renderDetail()
    await userEvent.click(screen.getByRole('button', { name: t.testConnection }))
    expect(props.onOpenModelTest).toHaveBeenCalledWith('p1')
    expect(props.onOpenModelPicker).not.toHaveBeenCalled()

    await userEvent.click(screen.getByRole('button', { name: /管理模型/ }))
    expect(props.onOpenModelPicker).toHaveBeenCalledWith('p1')
  })

  it('点击已启用模型打开抽屉，带 providerId + model', async () => {
    const { props } = await renderDetail()
    await userEvent.click(screen.getByTitle('gpt-4o'))
    expect(props.onOpenModelDrawer).toHaveBeenCalledWith({ providerId: 'p1', model: 'gpt-4o' })
  })

  it('移除模型不冒泡触发抽屉', async () => {
    const { props } = await renderDetail()
    await userEvent.click(document.querySelector<HTMLButtonElement>('.kv-enabled-model-remove')!)
    expect(props.onRemoveEnabledModel).toHaveBeenCalledWith('p1', 'gpt-4o')
    expect(props.onOpenModelDrawer).not.toHaveBeenCalled()
  })

  it('opens request settings, updates the provider proxy, and returns to provider details', async () => {
    const { props, rerender } = await renderDetail()
    expect(screen.queryByText(t.customHeaders)).toBeNull()
    expect(screen.queryByRole('switch', { name: '压缩请求体 (gzip)' })).toBeNull()

    await userEvent.click(screen.getByRole('button', { name: new RegExp(t.requestConfig) }))
    expect(screen.getByText(t.customHeaders)).toBeTruthy()
    expect(screen.getByRole('switch', { name: '压缩请求体 (gzip)' })).toBeInTheDocument()
    expect(screen.queryByText(/WAF 会扫描明文请求体/)).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: '显示说明' }))
    expect(props.onToggleGzipInfo).toHaveBeenCalledWith('p1')
    rerender({ ...props, gzipInfoOpen: new Set(['p1']) })
    expect(screen.getByText(/WAF 会扫描明文请求体/)).toBeTruthy()
    const globalProxy = screen.getByRole('switch', { name: t.providerFollowGlobalProxy })
    expect(globalProxy).toBeChecked()
    await userEvent.click(globalProxy)
    const provider = props.settings.providers[0]
    const request: typeof provider.request = { ...provider.request, proxyMode: 'direct' }
    expect(props.onUpdateProvider).toHaveBeenCalledWith(provider.id, { request })
    const changed = { ...provider, request }
    rerender({ ...props, selectedProvider: changed, settings: { ...props.settings, providers: [changed] } })
    // 二级页接管整页：一级页的字段和供应商顶栏都不该还留在 DOM 里。
    expect(screen.queryByText(t.baseUrl)).toBeNull()
    expect(screen.queryByRole('button', { name: t.testConnection })).toBeNull()
    expect(screen.queryByRole('button', { name: '全部供应商' })).toBeNull()

    await userEvent.click(screen.getByRole('button', { name: /返回/ }))
    expect(screen.getByText(t.baseUrl)).toBeTruthy()
    expect(screen.queryByText(t.customHeaders)).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: new RegExp(t.requestConfig) }))
    const direct = screen.getByRole('switch', { name: t.providerFollowGlobalProxy })
    expect(direct).not.toBeChecked()
    await userEvent.click(direct)
    expect(props.onUpdateProvider).toHaveBeenLastCalledWith(provider.id, { request: provider.request })
  })
})

it('reconnects a saved ChatGPT account, requests plan access and flags unavailable selections', async () => {
  const saved = makeProvider({ name: 'Work account', request: { proxyMode: 'direct', oauth: { provider: 'chatgpt', credentialId: 'saved', requiresReauthorization: true } } })
  const original = buildProps({ selectedProvider: saved, settings: makeSettings({ providers: [saved] }) })
  let latest = original.settings
  const account = { credentialId: 'saved', clientId: 'app', email: 'work@example.test', subject: 'sub', connected: true, planEnabled: false }
  let savedAccount = { ...account, connected: false }
  vi.mocked(api.providerOAuthChatGPTAccounts).mockImplementation(async () => [savedAccount])
  vi.mocked(api.providerOAuthStart).mockResolvedValue({ loginId: 'login', interval: 0, verificationUrl: '', userCode: '', expiresAt: 1900000000 })
  vi.mocked(api.providerOAuthPoll).mockImplementationOnce(async () => {
    savedAccount = account
    return { status: 'authorized', interval: 0, auth: { provider: 'chatgpt', credentialId: 'saved', requiresReauthorization: true } }
  }).mockImplementation(async () => {
    savedAccount = { ...account, planEnabled: true }
    return { status: 'authorized', interval: 0, auth: { provider: 'chatgpt', credentialId: 'saved' } }
  })
  vi.mocked(api.fetchModelCatalog).mockResolvedValue({ models: ['new-id'], capabilities: {}, displayNames: { 'new-id': 'New Model' } })
  vi.mocked(api.providerOAuthDisconnect).mockImplementation(async () => {
    savedAccount = { ...account, connected: false }
    return 'Remote revocation could not be confirmed.'
  })
  function SettingsTab() {
    const [settings, setSettings] = useState(original.settings)
    const provider = settings.providers[0]
    latest = settings
    const patch: Props['onUpdateProvider'] = (id, updates) => setSettings(prev => ({
      ...prev, providers: prev.providers.map(item => item.id === id ? { ...item, ...updates } : item),
    }))
    const catalog = useProviderCatalogController({ fetch: api.fetchModelCatalog, getProvider: () => provider, apply: patch })
    return <ProvidersTab {...original} settings={settings} selectedProvider={provider} onUpdateProvider={patch} onFetchModels={catalog.fetchModels} />
  }
  render(<SettingsTab />)
  const card = () => within(screen.getByRole('button', { name: 'Work account' }))
  expect(await card().findByText('未登录')).toBeInTheDocument()
  await openDetail('Work account')
  expect(await screen.findByText(/账号已断开/)).toBeInTheDocument()
  await userEvent.click(screen.getByRole('button', { name: '使用 ChatGPT 登录' }))
  await screen.findByRole('button', { name: '授权 ChatGPT 套餐' })
  expect(screen.getByRole('button', { name: '管理模型' })).toBeDisabled()
  expect(providerAuthenticationReady(latest.providers[0])).toBe(false)
  expect(api.fetchModelCatalog).not.toHaveBeenCalled()
  await userEvent.click(screen.getByRole('button', { name: '全部供应商' }))
  expect(await card().findByText('待授权套餐')).toBeInTheDocument()
  expect(card().getByText('work@example.test')).toBeInTheDocument()
  await openDetail('Work account')
  await userEvent.click(await screen.findByRole('button', { name: '授权 ChatGPT 套餐' }))
  expect(api.providerOAuthStart).toHaveBeenLastCalledWith({ provider: 'chatgpt', credentialId: 'saved', proxyMode: 'direct' })
  expect(await screen.findByText(/当前账号无法使用 gpt-4o/)).toBeInTheDocument()
  expect(latest.providers[0]).toMatchObject({ id: saved.id, name: saved.name, availableModels: ['new-id'], enabledModels: ['gpt-4o'] })
  expect(latest.screenshotTranslation.model).toBe('gpt-4o')
  expect(screen.getByRole('button', { name: '管理模型' })).toBeEnabled()
  await userEvent.click(screen.getByRole('button', { name: '全部供应商' }))
  expect(await card().findByText('已登录')).toBeInTheDocument()
  expect(card().getByText('work@example.test')).toBeInTheDocument()
  await openDetail('Work account')
  await screen.findByRole('button', { name: '断开授权' })
  await act(async () => { fireEvent.click(screen.getByRole('button', { name: '断开授权' })) })
  expect(api.providerOAuthDisconnect).toHaveBeenCalledWith({ credentialId: 'saved', proxyMode: 'direct' })
  expect(screen.getByText('Remote revocation could not be confirmed.')).toBeInTheDocument()
  expect(screen.getByRole('button', { name: '管理模型' })).toBeDisabled()
  await userEvent.click(screen.getByRole('button', { name: '全部供应商' }))
  expect(await card().findByText('未登录')).toBeInTheDocument()
  expect(card().queryByText(/work@example.test/)).not.toBeInTheDocument()
})
