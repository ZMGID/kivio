import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, expect, it, vi } from 'vitest'
import * as desktop from '../../api/tauri'
import { api, type ChatContextPayload, type Settings, type SettingsSnapshot } from '../../api/tauri'
import * as settingsCache from '../../api/settingsCache'
import { chatApi, normalizeAgentRuntime } from '../api'
import type { Conversation } from '../types'
import { usePopoutComposer } from './usePopoutComposer'

afterEach(() => {
  vi.restoreAllMocks()
  settingsCache.__resetSettingsCacheForTest()
})

function renderBuiltinPopout(conversation: Conversation) {
  return renderHook(({ conversation }) => usePopoutComposer({
    conversation, setConversation: vi.fn(), conversationId: conversation.id, lang: 'en', displayMessages: [],
    streaming: false, usesChatRuntime: false, usesExternalRuntime: false, runtime: normalizeAgentRuntime(conversation),
    detectedExternalAgents: [], onSend: vi.fn(), onCancel: vi.fn(), cancelVisible: false,
    cancelling: false, disabled: false,
  }), { initialProps: { conversation } })
}

function mockDesktopToolEvents() {
  vi.spyOn(desktop, 'isTauriRuntime').mockReturnValue(true)
  vi.spyOn(api, 'onMcpServerState').mockResolvedValue(() => {})
  vi.spyOn(api, 'onChatContext').mockResolvedValue(() => {})
  vi.spyOn(api, 'onChatCompaction').mockResolvedValue(() => {})
  vi.spyOn(api, 'chatSessionSkills').mockResolvedValue({ success: true, warnings: [], skills: [] })
}

it.each([
  { earlySeq: 7, earlyTokens: 92000, expectedPercent: '8' },
  { earlySeq: 9, earlyTokens: 6000, expectedPercent: '6' },
])('opens the popout with the newest CLI measurement when sequence $earlySeq arrives before load', async ({
  earlySeq, earlyTokens, expectedPercent,
}) => {
  const stats = vi.spyOn(chatApi, 'getContextStats').mockImplementation(() => new Promise(() => {}))
  let publish!: (event: ChatContextPayload) => void
  vi.spyOn(api, 'onChatContext').mockImplementation(async listener => {
    publish = listener
    return () => {}
  })
  const saved: Conversation = {
    id: 'pi-chat', revision: 2, title: '', provider_id: '', model: '', messages: [], created_at: 1, updated_at: 2,
    context_state: { context_source: 'external_cli', token_count_source: 'cli_reported',
      estimated_input_tokens: 8000, context_window_tokens: 100000, measurement_seq: 8 },
  }
  let load!: (conversation: Conversation) => void
  function Window() {
    const [conversation, setConversation] = useState<Conversation | null>(null)
    load = setConversation
    const { contextSlot } = usePopoutComposer({
      conversation, setConversation, conversationId: saved.id, lang: 'en', displayMessages: [],
      streaming: false, usesChatRuntime: false, usesExternalRuntime: true,
      runtime: normalizeAgentRuntime({ agent_runtime: { kind: 'external', external_agent_id: 'pi' } }),
      detectedExternalAgents: [], onSend: vi.fn(), onCancel: vi.fn(), cancelVisible: false,
      cancelling: false, disabled: false,
    })
    return <>{contextSlot}</>
  }
  render(<Window />)
  expect(stats).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole('button', { name: 'Context' }))
  await act(async () => {
    publish({ conversationId: saved.id, live: { usedTokens: earlyTokens, tokenCountSource: 'cli_reported', measurementSeq: earlySeq } })
  })
  await act(async () => load(saved))
  expect(stats).not.toHaveBeenCalled()
  expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', expectedPercent)
  await act(async () => publish({ conversationId: saved.id, live: { usedTokens: 91000,
    tokenCountSource: 'cli_reported', contextWindowTokens: 100000, measurementSeq: 7 } }))
  expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', expectedPercent)
})

it('shows only skills permitted by the expert and updates the menu when the expert changes', async () => {
  vi.spyOn(desktop, 'isTauriRuntime').mockReturnValue(true)
  const catalog = {
    success: true, warnings: [], skills: ['approved', 'outside'].map(id => ({
      id, name: id, description: '', source: 'user', recommendedTools: [],
    })),
  }
  vi.spyOn(api, 'chatSessionSkills').mockResolvedValue(catalog)
  const saved: Conversation = {
    id: 'popout-menu', revision: 1, title: '', provider_id: '', model: '', messages: [], created_at: 1, updated_at: 1,
    assistant_snapshot: { id: 'legacy', name: 'Expert', tool_policy: 'allowlist', skill_ids: ['approved'] },
  }
  const { result, rerender } = renderHook(({ conversation }) => usePopoutComposer({
    conversation, setConversation: vi.fn(), conversationId: saved.id, lang: 'en', displayMessages: [],
    streaming: false, usesChatRuntime: false, usesExternalRuntime: false, runtime: normalizeAgentRuntime(saved),
    detectedExternalAgents: [], onSend: vi.fn(), onCancel: vi.fn(), cancelVisible: false,
    cancelling: false, disabled: false,
  }), { initialProps: { conversation: saved } })
  await waitFor(() => expect(result.current.enabledSkills?.map(skill => skill.id)).toEqual(['approved']))
  rerender({ conversation: { ...saved, assistant_snapshot: null } })
  expect(result.current.enabledSkills?.map(skill => skill.id)).toEqual(['approved', 'outside'])
})

it('disables native search for an Antigravity OAuth conversation in a popout', async () => {
  mockDesktopToolEvents()
  const loadSettings = vi.spyOn(settingsCache, 'getSettingsCached').mockResolvedValue({
    providers: [
      { id: 'antigravity', apiFormat: 'gemini', baseUrl: 'https://daily-cloudcode-pa.googleapis.com', request: { oauth: { provider: 'antigravity' } } },
      { id: 'gemini', apiFormat: 'gemini', baseUrl: 'https://generativelanguage.googleapis.com', request: {} },
    ],
    chatTools: { enabled: false, nativeTools: { skillRuntime: false }, servers: [{ id: 'settings-loaded', enabled: false }] },
  } as unknown as Settings)
  const conversation: Conversation = {
    id: 'popout-search', revision: 1, title: '', provider_id: 'antigravity', model: 'gemini', messages: [],
    created_at: 1, updated_at: 1, web_search_mode: 'builtin',
  }
  const { result, rerender } = renderBuiltinPopout(conversation)

  expect(loadSettings).toHaveBeenCalledOnce()
  await waitFor(() => expect(result.current.mcpServers?.map(server => server.id)).toEqual(['settings-loaded']))
  expect(result.current.builtinWebSearchSupported).toBe(false)
  expect(result.current.webSearchMode).toBe('third_party')

  rerender({ conversation: { ...conversation, provider_id: 'gemini' } })
  expect(result.current.builtinWebSearchSupported).toBe(true)
  expect(result.current.webSearchMode).toBe('builtin')
})

it('enables the server shown as off even when another window already turned it on', async () => {
  mockDesktopToolEvents()
  vi.spyOn(api, 'chatMcpListTools').mockResolvedValue({ success: true, tools: [] })
  let current = {
    version: { epoch: 'test', revision: 1 },
    settings: {
      providers: [],
      chatTools: {
        enabled: true,
        nativeTools: { skillRuntime: false },
        servers: [{ id: 'server', enabled: false, auth: { kind: 'oauth', accessToken: 'old' } }],
      },
    },
  } as unknown as SettingsSnapshot
  const read = vi.spyOn(api, 'getSettings').mockImplementation(async () => current)
  const save = vi.spyOn(api, 'saveSettings').mockImplementation(async (settings, expectedVersion) => {
    expect(expectedVersion).toEqual(current.version)
    current = { settings, version: { ...current.version, revision: current.version.revision + 1 } }
    return current
  })
  const { result } = renderBuiltinPopout({
    id: 'popout-cached-tools', revision: 1, title: '', provider_id: '', model: '', messages: [], created_at: 1, updated_at: 1,
  })
  await waitFor(() => expect(result.current.mcpServers?.[0]?.enabled).toBe(false))

  const oldSnapshot = current
  let finishStaleRead!: (snapshot: SettingsSnapshot) => void
  read.mockImplementationOnce(() => new Promise(resolve => { finishStaleRead = resolve }))
  const staleRead = settingsCache.refreshSettings()
  const rotated = { kind: 'oauth', accessToken: 'rotated' }
  const plugin = { id: 'plugin-office', enabled: true }
  current = {
    ...current,
    version: { epoch: 'test', revision: 2 },
    settings: {
      ...current.settings,
      chatTools: {
        ...current.settings.chatTools,
        servers: [{ ...current.settings.chatTools.servers[0], enabled: true, auth: rotated }, plugin],
      },
    },
  } as unknown as SettingsSnapshot
  await act(async () => { await result.current.onToggleMcpServer?.('server') })

  expect(save).toHaveBeenCalledTimes(1)
  expect(current.settings.chatTools.servers).toEqual([
    expect.objectContaining({ id: 'server', enabled: true, auth: rotated }),
    plugin,
  ])
  expect(result.current.mcpServers?.[0]?.enabled).toBe(true)

  await act(async () => { finishStaleRead(oldSnapshot); await staleRead })
  expect(result.current.mcpServers).toEqual(current.settings.chatTools.servers)
})
