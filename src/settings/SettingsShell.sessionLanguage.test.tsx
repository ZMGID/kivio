import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import type { SettingsSnapshot } from '../api/tauri'
import { i18n } from '../components/i18n'
import { makeSettings } from './tabs/testFixtures'
import { SettingsShell } from './SettingsShell'

const canonical: SettingsSnapshot = {
  settings: makeSettings({ settingsLanguage: 'zh', chat: { defaultLanguage: 'zh' } as never }),
  version: { epoch: 'test', revision: 1 },
}
const pendingSave = new Promise<SettingsSnapshot>(() => {})

vi.mock('../api/settingsCache', () => ({
  peekSettingsSnapshot: () => canonical,
  getSettingsSnapshotCached: async () => canonical,
  refreshSettingsSnapshot: async () => canonical,
  saveSettingsSnapshotCached: () => pendingSave,
  subscribeSettingsSnapshot: () => () => {},
  importSettingsSnapshotCached: async () => canonical,
  updateSettingsCached: vi.fn(),
}))

vi.mock('../api/tauri', async (importOriginal) => {
  const original = await importOriginal<typeof import('../api/tauri')>()
  return {
    ...original,
    api: {
      ...original.api,
      getAppVersion: async () => 'test',
      getDefaultPromptTemplates: async () => ({}),
      listSystemFonts: async () => [],
      getPermissionStatus: async () => ({ platform: 'windows', accessibility: true, screenRecording: true }),
      onHotkeyWarning: async () => () => {},
      onUpdateAvailable: async () => () => {},
      onReplaceTranslationPackProgress: async () => () => {},
    },
  }
})

describe('SettingsShell session center language slot', () => {
  it('includes the Plugins settings tab and omits retired connector entry', async () => {
    const user = userEvent.setup()
    const renderPluginCenter = (lang: 'zh' | 'en') => <p data-testid="plugin-center-slot">{lang}</p>
    render(
      <SettingsShell
        variant="embedded"
        onClose={vi.fn()}
        onSettingsChange={vi.fn()}
        renderPluginCenter={renderPluginCenter}
        renderReleaseNotes={() => null}
      />,
    )
    expect(await screen.findByRole('button', { name: i18n.zh.tabSessions })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '连接器' })).not.toBeInTheDocument()
    const pluginsButton = screen.getByRole('button', { name: i18n.zh.chatNavPlugins })
    expect(pluginsButton).toBeInTheDocument()

    await user.click(pluginsButton)
    expect(screen.getByTestId('plugin-center-slot')).toHaveTextContent('zh')
  })

  it('renders the unsaved language draft before the canonical snapshot changes', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    const renderSessionCenter = (lang: 'zh' | 'en') => <p data-testid="session-language">{lang}</p>
    render(
      <SettingsShell
        variant="embedded"
        onClose={onClose}
        onSettingsChange={vi.fn()}
        renderSessionCenter={renderSessionCenter}
        renderReleaseNotes={() => null}
      />,
    )

    await user.click(await screen.findByRole('button', { name: '中文' }))
    await user.click(screen.getByRole('option', { name: 'English' }))
    await user.click(screen.getByRole('button', { name: i18n.en.tabSessions }))

    expect(screen.getByTestId('session-language')).toHaveTextContent('en')
    expect(canonical.settings.settingsLanguage).toBe('zh')
    await user.keyboard('{Escape}')
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByTestId('session-language')).toHaveTextContent('en')
  })

  it('switches tabs directly without section entrance animation classes', async () => {
    const user = userEvent.setup()
    const { container } = render(
      <SettingsShell variant="embedded" onClose={vi.fn()} onSettingsChange={vi.fn()} renderReleaseNotes={() => null} />,
    )
    await screen.findByRole('button', { name: i18n.zh.tabSessions })
    expect(container.querySelector('.settings-section-enter')).toBeNull()
    expect(container.querySelector('.settings-section-title-enter')).toBeNull()

    await user.click(screen.getByRole('button', { name: i18n.zh.tabSessions }))
    expect(container.querySelector('.settings-section-enter')).toBeNull()
    expect(container.querySelector('.settings-section-title-enter')).toBeNull()
  })

  it('closes only an open Select menu on Escape without closing the settings shell', async () => {
    const user = userEvent.setup()
    const onClose = vi.fn()
    render(
      <SettingsShell variant="embedded" onClose={onClose} onSettingsChange={vi.fn()} renderReleaseNotes={() => null} />,
    )

    const langButton = await screen.findByRole('button', { name: '中文' })
    await user.click(langButton)
    expect(screen.getByRole('listbox')).toBeInTheDocument()

    await user.keyboard('{Escape}')
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.queryByRole('option', { name: 'English' })).toBeNull()
  })
})
