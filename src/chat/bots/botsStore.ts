import { useSyncExternalStore } from 'react'
import { api } from '../../api/tauri'
import type { BotRuntimeSelection, BotsSnapshot, BotSummary } from '../../api/botContracts'
import { notifyError } from '../../components/appNoticeStore'
import { isTauriRuntime } from '../utils'

export const BOT_MASCOTS = [
  { id: 'seahorse', label: '墨墨 · 全能', defaultColor: '#1d6bf0' },
  { id: 'sunbird', label: '晴团 · 简报', defaultColor: '#e07b18' },
  { id: 'otter', label: '豆团 · 跟进', defaultColor: '#1d8f65' },
  { id: 'owl', label: '方团 · 审查', defaultColor: '#6d48e5' },
  { id: 'fox', label: '锋团 · 猎手', defaultColor: '#d94e34' },
  { id: 'beaver', label: '云团 · 巡检', defaultColor: '#475e7b' },
  { id: 'penguin', label: '泡团 · 纪要', defaultColor: '#c43c72' },
  { id: 'dolphin', label: '晶团 · 数析', defaultColor: '#14849b' },
  { id: 'sprout', label: '芽团 · 成长', defaultColor: '#3d8b40' },
  { id: 'bunny', label: '兔团 · 灵感', defaultColor: '#8b4be0' },
  { id: 'onigiri', label: '山团 · 执行', defaultColor: '#2b4c7e' },
  { id: 'drop', label: '滴团 · 专注', defaultColor: '#0f7490' },
  { id: 'crown', label: '冠团 · 统筹', defaultColor: '#b86214' },
  { id: 'bolt', label: '闪团 · 速办', defaultColor: '#d46b08' },
  { id: 'ghost', label: '灵团 · 守夜', defaultColor: '#554971' },
  { id: 'heart', label: '心团 · 陪伴', defaultColor: '#d63b64' },
  { id: 'ufo', label: '星团 · 探索', defaultColor: '#2855c7' },
  { id: 'horns', label: '牛团 · 攻坚', defaultColor: '#b93829' },
  { id: 'sleepy', label: '眠团 · 归档', defaultColor: '#526b76' },
  { id: 'clover', label: '叶团 · 巧思', defaultColor: '#0d8a72' },
] as const

export const BOT_COLORS = [
  '#1d6bf0',
  '#2855c7',
  '#0f7490',
  '#0d8a72',
  '#1d8f65',
  '#3d8b40',
  '#e07b18',
  '#d94e34',
  '#c43c72',
  '#6d48e5',
  '#475e7b',
] as const

const LEGACY_PASTEL_TO_INK: Record<string, string> = {
  '#bae6fd': '#1d6bf0',
  '#fde68a': '#e07b18',
  '#bbf7d0': '#1d8f65',
  '#ddd6fe': '#6d48e5',
  '#fed7aa': '#d94e34',
  '#cbd5e1': '#475e7b',
  '#fbcfe8': '#c43c72',
  '#a7f3d0': '#14849b',
}

export function resolveBotInkColor(color?: string | null, mascotId?: string | null): string {
  const normalized = color?.trim().toLowerCase()
  if (normalized) {
    if (LEGACY_PASTEL_TO_INK[normalized]) return LEGACY_PASTEL_TO_INK[normalized]
    return color!.trim()
  }
  if (mascotId) {
    const preset = BOT_MASCOTS.find((m) => m.id === mascotId)
    if (preset) return preset.defaultColor
  }
  return '#1d6bf0'
}

export const BOT_EMOJIS = [
  '🤖',
  '🧠',
  '⚡',
  '📊',
  '🔍',
  '🛠️',
  '📋',
  '✨',
  '🚀',
  '🧭',
  '🛡️',
  '📡',
  '🗂️',
  '📝',
  '🧪',
  '🎯',
  '💡',
  '🌱',
  '🔮',
  '🧩',
  '🦉',
  '🦊',
  '🐙',
  '🍀',
] as const

export function botErrorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

let currentSnapshot: BotsSnapshot = { bots: [] }
// 事件订阅只注册一次
let initialized = false
let snapshotEpoch = 0
// 首次快照是否已成功加载；失败后保持 false，让后续订阅能重试（不因一次失败永久不刷新）
let snapshotReady = false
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
  if (!isTauriRuntime()) return
  if (!snapshotReady) {
    void refreshBotsSnapshot()
      .then(() => {
        snapshotReady = true
      })
      .catch((err) => {
        // 首次加载失败不能静默：否则侧栏会错误地渲染成「创建第一位数字员工」
        notifyError(botErrorMessage(err))
      })
  }
  if (initialized) return
  initialized = true
  if (typeof api.onBotsChanged === 'function') {
    void Promise.resolve(
      api.onBotsChanged((snapshot) => {
        if (snapshot && Array.isArray(snapshot.bots)) {
          snapshotEpoch += 1
          currentSnapshot = snapshot
          snapshotReady = true
          emit()
        }
      }),
    ).catch((err) => {
      notifyError(botErrorMessage(err))
    })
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

const pendingRuntimeWrites = new Map<string, { runtime: BotRuntimeSelection; saved: Promise<void> }>()

export function usePendingBotRuntime(botId: string): BotRuntimeSelection | undefined {
  const read = () => pendingRuntimeWrites.get(botId)?.runtime
  return useSyncExternalStore(subscribe, read, read)
}

export async function saveBotRuntime(botId: string, runtime: BotRuntimeSelection) {
  const previous = pendingRuntimeWrites.get(botId)
  const saved = (previous?.saved ?? Promise.resolve()).then(async () => {
    const updated = await api.botsUpdate(botId, { runtime })
    setBotsSnapshotLocal({
      bots: currentSnapshot.bots.map(bot => bot.id === botId ? { ...bot, runtime: updated.runtime } : bot),
    })
  })
  pendingRuntimeWrites.set(botId, { runtime, saved })
  emit()
  try {
    await saved
  } finally {
    if (pendingRuntimeWrites.get(botId)?.saved === saved) {
      pendingRuntimeWrites.delete(botId)
      emit()
    }
  }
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

export function resolveBotByRef(
  bots: readonly BotSummary[],
  ref: {
    id?: string | null
    name?: string | null
    homeConversationId?: string | null
  },
): BotSummary | undefined {
  if (ref.id) {
    const byId = bots.find((b) => b.id === ref.id)
    if (byId) return byId
  }
  if (ref.homeConversationId) {
    const byConv = bots.find((b) => b.homeConversationId === ref.homeConversationId)
    if (byConv) return byConv
  }
  const cleanName = ref.name?.trim().replace(/^@+/, '')
  if (cleanName) {
    const lower = cleanName.toLowerCase()
    return (
      bots.find((b) => b.name === cleanName || b.slug === cleanName)
      ?? bots.find((b) => b.name.toLowerCase() === lower || b.slug.toLowerCase() === lower)
    )
  }
  return undefined
}
