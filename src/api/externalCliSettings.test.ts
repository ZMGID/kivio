import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { externalCliSettingsApi, onExternalAgentsUpdated } from './externalCliSettings'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }))

describe('external CLI settings transport', () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset()
    vi.stubGlobal('window', { __TAURI_INTERNALS__: undefined })
  })
  afterEach(() => vi.unstubAllGlobals())

  it.each([
    { surface: 'browser preview', window: { isTauri: true } },
    { surface: 'SSR', window: undefined },
  ])('keeps $surface fallbacks local without calling native commands', async ({ window }) => {
    vi.stubGlobal('window', window)

    expect(await externalCliSettingsApi.externalCliScanCcSwitch()).toEqual({ providers: [], skipped: 0 })
    expect(await externalCliSettingsApi.dshPluginInventory()).toEqual([])
    expect(await externalCliSettingsApi.piExtensionsInventory()).toBeNull()
    expect(invoke).not.toHaveBeenCalled()
  })

  it('normalizes an older model-probe response without a source field', async () => {
    vi.mocked(invoke).mockResolvedValue({ success: true, models: [{ id: 'default', label: 'Default' }, { id: 'auto', label: 'Auto' }, { id: 'm', label: 'M' }], currentModel: 'default' })

    expect(await externalCliSettingsApi.detectExternalAgentModels('claude')).toEqual({
      models: [{ id: 'm', label: 'M' }],
      reasoningOptions: [],
      reasoningByModel: {},
      source: 'probed',
      probeError: undefined,
      currentModel: null,
      currentReasoning: null,
    })
    expect(invoke).toHaveBeenCalledWith('chat_detect_external_agent_models', expect.objectContaining({ force: false }))
  })

  it.each(['default[]', 'native-router'])('excludes the routing selection %s from both the catalog and the current model', async (currentModel) => {
    const concreteModel = { id: 'composer-2.5[fast=true]', label: 'Composer (fast)' }
    vi.mocked(invoke).mockResolvedValue({
      currentModel,
      initialModel: currentModel,
      models: [
        { id: 'default[]', label: 'Auto' },
        { id: 'native-router', label: 'Auto（CLI 默认）' },
        concreteModel,
      ],
    })
    const catalog = await externalCliSettingsApi.detectExternalAgentModels('grok')
    expect(catalog.models).toEqual([concreteModel])
    expect(catalog.currentModel).toBeNull()
    expect(catalog.initialModel).toBeUndefined()
  })

  it('shows the snapshot before a slow refresh finishes', async () => {
    const snapshot = { models: [{ id: 'saved', label: 'Saved' }], refreshing: true }
    let finish: (value: unknown) => void = () => {}
    vi.mocked(invoke).mockResolvedValueOnce(snapshot).mockImplementationOnce(() => new Promise((resolve) => { finish = resolve }))
    const onSnapshot = vi.fn()
    const result = externalCliSettingsApi.detectExternalAgentModels('codex', 'project', false, onSnapshot)
    await vi.waitFor(() => expect(onSnapshot).toHaveBeenCalledWith(expect.objectContaining(snapshot)))
    expect(invoke).toHaveBeenNthCalledWith(1, 'chat_detect_external_agent_models', expect.objectContaining({ snapshotOnly: true }))
    finish({ models: [{ id: 'new', label: 'New' }], source: 'probed' })
    expect((await result).models[0].id).toBe('new')
  })

  it('does not probe again when the snapshot is fresh', async () => {
    vi.mocked(invoke).mockResolvedValue({ models: [{ id: 'cached', label: 'Cached' }], refreshing: false })
    const onSnapshot = vi.fn()
    expect((await externalCliSettingsApi.detectExternalAgentModels('codex', null, false, onSnapshot)).models[0].id).toBe('cached')
    expect(onSnapshot).not.toHaveBeenCalled()
    expect(invoke).toHaveBeenCalledTimes(1)
  })

  it.each([true, false])('shows a snapshot to a later subscriber while sharing the ongoing refresh (first subscriber requests snapshot: %s)', async firstWantsSnapshot => {
    const snapshot = { models: [{ id: 'saved', label: 'Saved' }], refreshing: true }
    const finishes: Array<(value: unknown) => void> = []
    vi.mocked(invoke).mockImplementation((_command, args) => {
      if ((args as { snapshotOnly?: boolean }).snapshotOnly) return Promise.resolve(snapshot)
      return new Promise((resolve) => { finishes.push(resolve) })
    })
    const firstSnapshot = vi.fn()
    const first = externalCliSettingsApi.detectExternalAgentModels('codex', 'shared', false, firstWantsSnapshot ? firstSnapshot : undefined)
    await vi.waitFor(() => expect(finishes).toHaveLength(1))
    if (firstWantsSnapshot) expect(firstSnapshot).toHaveBeenCalledOnce()
    const secondSnapshot = vi.fn()
    const second = externalCliSettingsApi.detectExternalAgentModels('codex', 'shared', false, secondSnapshot)
    await vi.waitFor(() => expect(secondSnapshot).toHaveBeenCalledWith(expect.objectContaining(snapshot)))
    for (const finish of finishes) finish({ models: [{ id: 'new', label: 'New' }], source: 'probed' })
    const results = await Promise.all([first, second])
    expect(results.map((result) => result.models[0].id)).toEqual(['new', 'new'])
    expect(invoke).toHaveBeenCalledTimes(2)
  })

  it('releases a failed shared probe so a retry can discover models', async () => {
    const failures: Array<(reason: Error) => void> = []
    vi.mocked(invoke).mockImplementation(() => new Promise((_resolve, reject) => { failures.push(reject) }))
    const first = externalCliSettingsApi.detectExternalAgentModels('codex', 'failed')
    const second = externalCliSettingsApi.detectExternalAgentModels('codex', 'failed')
    const settled = Promise.allSettled([first, second])
    await vi.waitFor(() => expect(failures.length).toBeGreaterThan(0))
    for (const fail of failures) fail(new Error('CLI unavailable'))
    expect((await settled).map((result) => result.status)).toEqual(['rejected', 'rejected'])
    expect(invoke).toHaveBeenCalledTimes(1)
    vi.mocked(invoke).mockResolvedValueOnce({ models: [{ id: 'recovered', label: 'Recovered' }] })
    expect((await externalCliSettingsApi.detectExternalAgentModels('codex', 'failed')).models[0].id).toBe('recovered')
  })

  it('keeps forced refreshes, conversations and pre-creation project catalogs independent', async () => {
    vi.mocked(invoke).mockImplementation(async (_command, args) => {
      const { conversationId, projectId, force } = args as { conversationId?: string; projectId?: string; force: boolean }
      return { models: [{ id: `${projectId ? 'project-' + projectId : conversationId}-${force}`, label: 'Model' }] }
    })
    const results = await Promise.all([
      externalCliSettingsApi.detectExternalAgentModels('codex', 'a'),
      externalCliSettingsApi.detectExternalAgentModels('codex', 'a', true),
      externalCliSettingsApi.detectExternalAgentModels('codex', 'b'),
      externalCliSettingsApi.detectExternalAgentModels('codex', { projectId: 'a' }, false, vi.fn()),
      externalCliSettingsApi.detectExternalAgentModels('codex', { projectId: 'b' }),
    ])
    expect(results.map((result) => result.models[0].id)).toEqual(['a-false', 'a-true', 'b-false', 'project-a-false', 'project-b-false'])
    expect(invoke).toHaveBeenCalledWith('chat_detect_external_agent_models', { agentId: 'codex', projectId: 'a', force: false, snapshotOnly: true })
  })

  it('executes the displayed plan and reads only selected cc-switch records', async () => {
    await externalCliSettingsApi.externalCliInstall('claude', 'displayed-plan')
    expect(invoke).toHaveBeenCalledWith('chat_external_cli_install', {
      agentId: 'claude', planId: 'displayed-plan',
    })
    const selections = [{ agentId: 'claude', providerId: 'selected' }]
    await externalCliSettingsApi.externalCliImportCcSwitch(selections)
    expect(invoke).toHaveBeenCalledWith('chat_external_cli_import_cc_switch', { selections })
  })

  it('normalizes missing agents from a native snapshot', async () => {
    vi.mocked(invoke).mockResolvedValue({ success: true })
    expect(await externalCliSettingsApi.detectExternalAgents(true)).toEqual([])
  })

  it('shares concurrent availability reads across conversations and reads fresh settings on return', async () => {
    vi.mocked(invoke).mockResolvedValue({ agents: [{ id: 'pi', disabled: false }] })
    const lists = await Promise.all([
      externalCliSettingsApi.detectExternalAgents(false, 'a'),
      externalCliSettingsApi.detectExternalAgents(false, 'b'),
    ])
    expect(lists.map(list => list[0].disabled)).toEqual([false, false])
    expect(invoke).toHaveBeenCalledTimes(1)
    vi.mocked(invoke).mockResolvedValue({ agents: [{ id: 'pi', disabled: true }] })
    expect((await externalCliSettingsApi.detectExternalAgents(false, 'a'))[0].disabled).toBe(true)
  })

  it('does not subscribe to agent updates in browser preview', async () => {
    vi.stubGlobal('window', {})
    const unlisten = await onExternalAgentsUpdated(vi.fn())
    expect(listen).not.toHaveBeenCalled()
    unlisten()
  })
})
