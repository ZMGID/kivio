import { useEffect, useReducer, useState, useSyncExternalStore } from 'react'
import { api, isTauriRuntime } from '../../api/tauri'
import type { BotSummary } from '../../api/botContracts'
import type { ImChannelStatus, ImChannelSummary, ImPairingRequest, ImSnapshot } from '../../api/imContracts'

export function statusBadgeInfo(status: ImChannelStatus, zh: boolean): {
  label: string
  dotClass: string
  textClass: string
} {
  switch (status) {
    case 'connected':
      return {
        label: zh ? '在线' : 'Connected',
        dotClass: 'bg-success',
        textClass: 'text-success',
      }
    case 'connecting':
      return {
        label: zh ? '连接中…' : 'Connecting…',
        dotClass: 'bg-accent',
        textClass: 'text-accent',
      }
    case 'reconnecting':
      return {
        label: zh ? '重连中…' : 'Reconnecting…',
        dotClass: 'bg-warning',
        textClass: 'text-warning',
      }
    case 'paused':
      return {
        label: zh ? 'Bot 已暂停' : 'Bot Paused',
        dotClass: 'bg-warning',
        textClass: 'text-warning',
      }
    case 'error':
      return {
        label: zh ? '连接异常' : 'Error',
        dotClass: 'bg-danger',
        textClass: 'text-danger',
      }
    default:
      return {
        label: zh ? '未连接' : 'Disconnected',
        dotClass: 'bg-[var(--text-muted)]',
        textClass: 'text-[var(--text-muted)]',
      }
  }
}

const EMPTY_SNAPSHOT: ImSnapshot = { channels: [], pairings: [] }

let currentSnapshot: ImSnapshot = EMPTY_SNAPSHOT
let loadedOnce = false
let inFlight: Promise<ImSnapshot> | null = null
let subscribed = false
const listeners = new Set<() => void>()

function normalizeImSnapshot(next: ImSnapshot | null | undefined): ImSnapshot {
  if (!next || typeof next !== 'object') return EMPTY_SNAPSHOT
  return {
    channels: Array.isArray(next.channels) ? next.channels : [],
    pairings: Array.isArray(next.pairings) ? next.pairings : [],
  }
}

export function publishImSnapshot(next: ImSnapshot | null | undefined) {
  currentSnapshot = normalizeImSnapshot(next)
  loadedOnce = true
  for (const fn of listeners) fn()
}

function ensureEventSubscription() {
  if (subscribed || !isTauriRuntime()) return
  subscribed = true
  void api
    .onImChanged(publishImSnapshot)
    .catch(() => {
      subscribed = false
    })
}

export async function refreshImSnapshot(): Promise<ImSnapshot> {
  if (!isTauriRuntime()) {
    loadedOnce = true
    return currentSnapshot
  }
  ensureEventSubscription()
  if (inFlight) return inFlight
  const beforeRefresh = currentSnapshot
  inFlight = api
    .imSnapshot()
    .then((snap) => {
      if (currentSnapshot === beforeRefresh) publishImSnapshot(snap)
      return currentSnapshot
    })
    .finally(() => {
      inFlight = null
    })
  return inFlight
}

export function useImSnapshot(): { snapshot: ImSnapshot; loading: boolean } {
  const [snap, setSnap] = useState<ImSnapshot>(currentSnapshot)
  const [loading, setLoading] = useState(!loadedOnce)

  useEffect(() => {
    const onUpdate = () => {
      setSnap(currentSnapshot)
      setLoading(false)
    }
    listeners.add(onUpdate)
    ensureEventSubscription()
    if (!loadedOnce) {
      void refreshImSnapshot().catch(() => {
        if (listeners.has(onUpdate)) setLoading(false)
      })
    } else {
      setSnap(currentSnapshot)
      setLoading(false)
    }
    return () => {
      listeners.delete(onUpdate)
    }
  }, [])

  return { snapshot: snap, loading }
}

const botListeners = new Set<() => void>()
let botList: { bots: BotSummary[]; loading: boolean } = { bots: [], loading: isTauriRuntime() }
let botsInFlight: Promise<void> | null = null
let botsSubscribed = false

function publishBots(bots: BotSummary[]) {
  botList = { bots, loading: false }
  for (const listener of botListeners) listener()
}

function refreshBots(): Promise<void> {
  if (!isTauriRuntime()) return Promise.resolve()
  if (!botsSubscribed) {
    botsSubscribed = true
    void api.onBotsChanged((snapshot) => publishBots(snapshot.bots)).catch(() => {
      botsSubscribed = false
    })
  }
  if (botsInFlight) return botsInFlight
  const beforeRefresh = botList
  botsInFlight = api.botsGetSnapshot().then(
    (snapshot) => {
      if (botList === beforeRefresh) publishBots(snapshot.bots)
    },
    (err: unknown) => {
      if (botList === beforeRefresh && botList.loading) publishBots(botList.bots)
      throw err
    },
  ).finally(() => {
    botsInFlight = null
  })
  return botsInFlight
}

function subscribeBots(listener: () => void) {
  botListeners.add(listener)
  return () => { botListeners.delete(listener) }
}

function getBotList() {
  return botList
}

export function useImBotsList() {
  const list = useSyncExternalStore(subscribeBots, getBotList, getBotList)
  useEffect(() => {
    if (getBotList().loading) void refreshBots().catch(() => {})
  }, [])
  return { ...list, refreshBots }
}

export function usePendingImPairings(pairings: ImPairingRequest[]) {
  const [, tick] = useReducer((count: number) => count + 1, 0)
  const now = Math.floor(Date.now() / 1000)
  const active = pairings.filter((pairing) => pairing.expiresAt > now)
  const nextExpiry = active.reduce((earliest, pairing) => Math.min(earliest, pairing.expiresAt), Infinity)

  useEffect(() => {
    if (nextExpiry === Infinity) return
    const delay = Math.min(30_000, Math.max(0, nextExpiry * 1000 - Date.now()))
    const timer = window.setTimeout(tick, delay)
    return () => window.clearTimeout(timer)
  }, [now, nextExpiry])

  return { pairings: active, now }
}

export function needsWechatRescan(channel: ImChannelSummary): boolean {
  return channel.platform === 'wechat' && (
    channel.health.status === 'error' ||
    !channel.hasCredentials ||
    /\b403\b|(?:^|\D)-14\b|会话已过期|凭据已失效|缺少.*凭据|session.*expir|expired.*session|missing.*credentials|credentials.*missing/i
      .test(channel.health.lastError ?? '')
  )
}

export function imErrorMessage(err: unknown, zh: boolean): string {
  if (typeof err === 'string' && err.trim()) return err
  if (err && typeof err === 'object' && 'message' in err) {
    if (typeof err.message === 'string' && err.message.trim()) return err.message
  }
  return zh ? '操作失败，请稍后重试' : 'Something went wrong. Please try again.'
}
