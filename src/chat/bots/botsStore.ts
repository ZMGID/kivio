import { useSyncExternalStore } from 'react'
import { api } from '../../api/tauri'
import type { BotsSnapshot, BotSummary } from '../../api/botContracts'
import { notifyError } from '../../components/appNoticeStore'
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

export function botErrorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

let currentSnapshot: BotsSnapshot = { bots: [] }
// 事件订阅只注册一次
let initialized = false
// 首次快照是否已成功加载；失败后保持 false，让后续订阅能重试（不因一次失败永久不刷新）
let snapshotReady = false
let loadingPromise: Promise<BotsSnapshot> | null = null
const listeners = new Set<() => void>()

function emit() {
  for (const listener of listeners) {
    listener()
  }
}

export function setBotsSnapshotLocal(next: BotsSnapshot) {
  currentSnapshot = next && Array.isArray(next.bots) ? next : { bots: [] }
  emit()
}

export async function refreshBotsSnapshot(): Promise<BotsSnapshot> {
  if (!isTauriRuntime() || typeof api.botsGetSnapshot !== 'function') {
    return currentSnapshot
  }
  if (loadingPromise) {
    return loadingPromise
  }
  loadingPromise = Promise.resolve(api.botsGetSnapshot())
    .then((snapshot) => {
      if (snapshot && Array.isArray(snapshot.bots)) {
        currentSnapshot = snapshot
        emit()
      }
      return currentSnapshot
    })
    .finally(() => {
      loadingPromise = null
    })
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

export function useBotsSnapshot(): BotsSnapshot {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

export function findBotById(bots: readonly BotSummary[], botId: string | null | undefined): BotSummary | undefined {
  if (!botId) return undefined
  return bots.find((b) => b.id === botId)
}
