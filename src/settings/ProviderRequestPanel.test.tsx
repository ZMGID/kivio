import { useState } from 'react'
import { act, cleanup, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ProviderRequestPanel } from './ProviderRequestPanel'
import { makeProvider } from './tabs/testFixtures'
import { i18n } from '../components/i18n'
import { api, isTauriRuntime } from '../api/tauri'

vi.mock('../api/tauri', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../api/tauri')>()
  return {
    ...actual,
    api: { ...actual.api, previewProviderCliIdentity: vi.fn() },
    isTauriRuntime: vi.fn(() => false),
  }
})

const t = i18n.zh

function renderPanel(overrides: Partial<Parameters<typeof makeProvider>[0]> = {}) {
  const onUpdateProvider = vi.fn()
  const provider = makeProvider({ apiFormat: 'openai_chat', ...overrides })
  render(
    <ProviderRequestPanel
      provider={provider}
      t={t}
      lang="zh"
      gzipInfoOpen={new Set<string>()}
      onToggleGzipInfo={vi.fn()}
      onUpdateProvider={onUpdateProvider}
    />,
  )
  return { onUpdateProvider, provider }
}

describe('ProviderRequestPanel', () => {
  beforeEach(() => {
    vi.mocked(api.previewProviderCliIdentity).mockReset()
    vi.mocked(isTauriRuntime).mockReturnValue(false)
  })


  it('shows default retention for OpenAI and Anthropic', () => {
    renderPanel({ apiFormat: 'openai_chat' })
    expect(screen.getByRole('button', { name: t.promptCacheShort })).toBeTruthy()

    cleanup()
    renderPanel({ apiFormat: 'anthropic_messages' })
    expect(screen.getByRole('button', { name: t.promptCacheShort })).toBeTruthy()
  })

  it('disables retention control on protocols with no cache field', () => {
    for (const apiFormat of ['gemini', 'xai_responses'] as const) {
      cleanup()
      renderPanel({ apiFormat })
      expect(screen.getByText(t.promptCachingUnsupported), apiFormat).toBeTruthy()
      // 缓存策略选择器在「Prompt 缓存」标签附近；禁用时显示「关闭」
      const triggers = screen.getAllByRole('button', { name: t.promptCacheNone })
      expect(triggers.some((el) => (el as HTMLButtonElement).disabled), apiFormat).toBe(true)
    }
  })

  it('can switch retention to none', async () => {
    const user = userEvent.setup()
    const { onUpdateProvider, provider } = renderPanel({ apiFormat: 'openai_chat' })
    await user.click(screen.getByRole('button', { name: t.promptCacheShort }))
    // listbox 选项里的「关闭」
    const options = await screen.findAllByRole('option')
    const noneOpt = options.find((el) => el.textContent === t.promptCacheNone)
    expect(noneOpt).toBeTruthy()
    await user.click(noneOpt!)
    expect(onUpdateProvider).toHaveBeenCalledWith(
      provider.id,
      expect.objectContaining({
        request: expect.objectContaining({ promptCacheRetention: 'none' }),
      }),
    )
  })

  it('does not flag a freshly added empty row until it is edited', async () => {
    function Host() {
      const [provider, setProvider] = useState(makeProvider({ apiFormat: 'openai_chat' }))
      return (
        <ProviderRequestPanel
          provider={provider}
          t={t}
          lang="zh"
          gzipInfoOpen={new Set<string>()}
          onToggleGzipInfo={vi.fn()}
          onUpdateProvider={(_id, updates) => setProvider((p) => ({ ...p, ...updates }))}
        />
      )
    }
    render(<Host />)
    await userEvent.click(screen.getByRole('button', { name: t.addCustomHeader }))
    expect(screen.queryByText(t.headerIssueInvalidKey)).toBeNull()
  })

  it('shows the native preset for the latest draft and ignores a superseded reply', async () => {
    vi.mocked(isTauriRuntime).mockReturnValue(true)
    let replyToOldDraft: (value: string) => void = () => {}
    vi.mocked(api.previewProviderCliIdentity)
      .mockImplementationOnce(() => new Promise((resolve) => { replyToOldDraft = resolve }))
      .mockResolvedValueOnce('codex_cli_rs/2.0 (Mac OS fixture; arm64) Apple_Terminal/455.1')
    const provider = makeProvider()
    const draft = (version: string) => ({
      ...provider,
      request: { ...provider.request, cliIdentity: 'codex', cliIdentityVersion: version },
    })
    const renderDraft = (version: string) => (
      <ProviderRequestPanel
        provider={draft(version)}
        t={t}
        lang="zh"
        gzipInfoOpen={new Set<string>()}
        onToggleGzipInfo={vi.fn()}
        onUpdateProvider={vi.fn()}
      />
    )
    const panel = render(renderDraft('1.0'))
    panel.rerender(renderDraft('2.0'))

    expect(await screen.findByText(/codex_cli_rs\/2\.0 .* Apple_Terminal/)).toBeInTheDocument()
    await act(async () => { replyToOldDraft('superseded native preview') })
    expect(screen.queryByText('superseded native preview')).not.toBeInTheDocument()
    expect(api.previewProviderCliIdentity).toHaveBeenCalledWith('codex', '2.0')
  })

  it('distinguishes a browser-only preset from a failed native preview', async () => {
    const provider = makeProvider()
    const request = { ...provider.request, cliIdentity: 'codex' }
    renderPanel({ request })
    expect(screen.getByText(t.cliIdentityPreviewDesktopOnly)).toBeInTheDocument()
    expect(api.previewProviderCliIdentity).not.toHaveBeenCalled()

    cleanup()
    vi.mocked(isTauriRuntime).mockReturnValue(true)
    vi.mocked(api.previewProviderCliIdentity).mockRejectedValueOnce(new Error('IPC failure'))
    renderPanel({ request })
    expect(await screen.findByText(t.cliIdentityPreviewFailed)).toBeInTheDocument()
    expect(screen.queryByText(t.cliIdentityPreviewDesktopOnly)).not.toBeInTheDocument()
    expect(screen.queryByText(/codex_cli_rs/)).not.toBeInTheDocument()
  })

  it('shows the usable custom value and explains when OAuth owns the request identity', () => {
    vi.mocked(isTauriRuntime).mockReturnValue(true)
    const provider = makeProvider()
    const request = {
      ...provider.request,
      cliIdentity: 'codex',
      customHeaders: [
        { key: 'uSeR-aGeNt', value: 'fixture-UA' },
        { key: 'User-Agent', value: 'invalid\nvalue' },
      ],
    }
    renderPanel({ request })
    expect(screen.getByText('fixture-UA')).toBeInTheDocument()
    expect(screen.getByText(t.cliIdentitySourceCustom)).toBeInTheDocument()
    expect(screen.getByText(t.headerIssueInvalidValue)).toBeInTheDocument()
    expect(api.previewProviderCliIdentity).not.toHaveBeenCalled()

    cleanup()
    renderPanel({ request: { ...request, oauth: { provider: 'codex' } } })
    expect(screen.getByText(t.cliIdentityOAuthManaged)).toBeInTheDocument()
    expect(screen.queryByText('fixture-UA')).not.toBeInTheDocument()
    expect(screen.getByDisplayValue('fixture-UA')).toBeInTheDocument()
    expect(api.previewProviderCliIdentity).not.toHaveBeenCalled()
  })
})
