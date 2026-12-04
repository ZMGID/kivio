import { useSyncExternalStore } from 'react'
import { api } from '../../api/tauri'
import type { BotsSnapshot, BotSummary } from '../../api/botContracts'
import { isTauriRuntime } from '../utils'

export const BOT_MASCOTS = [
  { id: 'seahorse', label: '海马', defaultColor: '#bae6fd' },
  { id: 'sunbird', label: '太阳鸟', defaultColor: '#fde68a' },
  { id: 'otter', label: '水獭', defaultColor: '#bbf7d0' },
  { id: 'owl', label: '猫头鹰', defaultColor: '#ddd6fe' },
  { id: 'fox', label: '小狐狸', defaultColor: '#fed7aa' },
  { id: 'beaver', label: '海狸', defaultColor: '#cbd5e1' },
  { id: 'penguin', label: '企鹅', defaultColor: '#fbcfe8' },
  { id: 'dolphin', label: '海豚', defaultColor: '#a7f3d0' },
] as const

export const BOT_COLORS = [
  '#bae6fd',
  '#fde68a',
  '#bbf7d0',
  '#ddd6fe',
  '#fed7aa',
  '#fbcfe8',
  '#a7f3d0',
  '#cbd5e1',
] as const

export const BOT_EMOJIS = [
  '🤖',
  '🧠',
  '⚡',
  '📊',
  '🔍',
  '🛠️',
  '📋',
  '✨',
  '🦉',
  '🦊',
  '🐬',
  '🚀',
] as const

export function botErrorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

let currentSnapshot: BotsSnapshot = { bots: [] }
let initialized = false
let snapshotEpoch = 0
let loadingPromise: Promise<BotsSnapshot> | null = null
let refreshQueued = false
const listeners = new Set<() => void>()

function emit() {
  for (const listener of listeners) {
    listener()
  }
}

export function setBotsSnapshotLocal(next: BotsSnapshot) {
  snapshotEpoch += 1
  currentSnapshot = next && Array.isArray(next.bots) ? next : { bots: [] }
  emit()
}

export async function refreshBotsSnapshot(): Promise<BotsSnapshot> {
  if (!isTauriRuntime() || typeof api.botsGetSnapshot !== 'function') {
    return currentSnapshot
  }
  if (loadingPromise) {
    refreshQueued = true
    return loadingPromise
  }
  const runFetch = (): Promise<BotsSnapshot> => {
    refreshQueued = false
    const startEpoch = snapshotEpoch
    const req = Promise.resolve(api.botsGetSnapshot())
      .then((snapshot) => {
        if (snapshot && Array.isArray(snapshot.bots) && snapshotEpoch === startEpoch) {
          snapshotEpoch += 1
          currentSnapshot = snapshot
          emit()
        }
        return currentSnapshot
      })
      .finally(() => {
        if (refreshQueued) {
          loadingPromise = runFetch()
        } else {
          loadingPromise = null
        }
      })
    return req
  }
  loadingPromise = runFetch()
  return loadingPromise
}

function ensureInitialized() {
  if (initialized || !isTauriRuntime()) return
  initialized = true
  void refreshBotsSnapshot().catch(() => {})
  if (typeof api.onBotsChanged === 'function') {
    void Promise.resolve(
      api.onBotsChanged((snapshot) => {
        if (snapshot && Array.isArray(snapshot.bots)) {
          snapshotEpoch += 1
          currentSnapshot = snapshot
          emit()
        }
      }),
    ).catch(() => {})
  }
}

function subscribe(listener: () => void) {
  ensureInitialized()
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function getSnapshot(): BotsSnapshot {
  return currentSnapshot
}

export function getBotsSnapshotSync(): BotsSnapshot {
  return currentSnapshot
}

export function useBotsSnapshot(): BotsSnapshot {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

export function findBotById(bots: readonly BotSummary[], botId: string | null | undefined): BotSummary | undefined {
  if (!botId) return undefined
  return bots.find((b) => b.id === botId)
}
