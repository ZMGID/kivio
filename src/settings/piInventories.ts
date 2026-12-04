import { externalCliSettingsApi } from '../api/externalCliSettings'
import { createWindowStore, useWindowStore } from '../utils/windowStore'

type InventoryState<Inventory> = {
  inventory: Inventory | null
  loading: boolean
  error: string | null
  query: string
  busy: string | null
  result: string | null
}

function errorMessage(error: unknown) {
  return error instanceof Error && error.message.trim() ? error.message : String(error)
}

function createPiInventory<Inventory, Draft extends object>(
  readInventory: () => Promise<Inventory>,
  draft: Draft,
  onRefreshFailure: 'keep-inventory' | 'clear-inventory',
) {
  type State = InventoryState<Inventory> & Draft
  const initial: State = {
    inventory: null,
    loading: true,
    error: null,
    query: '',
    busy: null,
    result: null,
    ...draft,
  }
  const store = createWindowStore(initial)
  let generation = 0
  let latestRead = 0

  async function reload(reason: 'visit' | 'refresh' | 'action') {
    const current = store.getSnapshot()
    if (reason === 'visit' && current.busy) return
    const sequence = ++latestRead
    if (reason !== 'visit' || current.inventory == null) {
      store.setState(state => ({ ...state, loading: true, error: reason === 'refresh' ? null : state.error }))
    }
    try {
      const inventory = await readInventory()
      if (sequence === latestRead) store.setState(state => ({ ...state, inventory, loading: false }))
    } catch (error) {
      if (sequence !== latestRead) return
      store.setState(state => ({
        ...state,
        loading: false,
        error: (reason === 'visit' && state.error) || errorMessage(error),
        inventory: reason !== 'visit' && onRefreshFailure === 'clear-inventory' ? null : state.inventory,
      }))
    }
  }

  function run<Result>(
    key: string,
    action: () => Promise<Result>,
    applyResult: (current: State, result: Result) => State,
  ) {
    const startedIn = generation
    return store.run(`${startedIn}:${key}`, async () => {
      if (startedIn !== generation || store.getSnapshot().busy) return
      store.setState(state => ({ ...state, busy: key, error: null, result: null }))
      try {
        const result = await action()
        if (startedIn !== generation) return
        store.setState(state => applyResult(state, result))
        await reload('action')
      } catch (error) {
        if (startedIn === generation) store.setState(state => ({ ...state, error: errorMessage(error) }))
      } finally {
        if (startedIn === generation) store.setState(state => ({ ...state, busy: null }))
      }
    })
  }

  return {
    store, run,
    useSnapshot() { return useWindowStore(store)[0] },
    visit: () => reload('visit'),
    refresh: () => reload('refresh'),
    setQuery: (query: string) => store.setState(state => ({ ...state, query })),
    reset() {
      generation++
      latestRead++
      store.setState(initial)
    },
  }
}

const skills = createPiInventory(() => externalCliSettingsApi.piSkillsInventory(), {}, 'keep-inventory')
const extensions = createPiInventory(() => externalCliSettingsApi.piExtensionsInventory(), { source: '' }, 'clear-inventory')

export const piSkills = {
  useSnapshot: skills.useSnapshot,
  setQuery: skills.setQuery,
  visit: skills.visit,
  refresh: skills.refresh,
  run(key: string, action: () => Promise<void>, success?: string) {
    return skills.run(key, action, state => success ? { ...state, result: success } : state)
  },
}

export const piExtensions = {
  useSnapshot: extensions.useSnapshot,
  setQuery: extensions.setQuery,
  visit: extensions.visit,
  refresh: extensions.refresh,
  setSource(source: string) {
    extensions.store.setState(state => ({ ...state, source }))
  },
  run(
    key: string,
    action: () => Promise<{ output?: string } | void>,
    doneLabel: string,
    options?: { clearSource?: boolean },
  ) {
    const submittedSource = extensions.store.getSnapshot().source
    return extensions.run(key, action, (state, reply) => ({
      ...state,
      result: (reply && 'output' in reply && typeof reply.output === 'string' && reply.output.trim()) || doneLabel,
      source: options?.clearSource && state.source === submittedSource ? '' : state.source,
    }))
  },
}

export const resetPiSkillsOperationState = skills.reset
export const resetPiExtensionsOperationState = extensions.reset
