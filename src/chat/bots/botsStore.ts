import { useSyncExternalStore } from 'react'
import { api } from '../../api/tauri'
import { confirmDialog } from '../../components/dialogQueue'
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

type BotLook = Pick<BotSummary, 'avatar' | 'color'>

function appearanceKey({ avatar, color }: BotLook): string {
  if (avatar.kind === 'image') return 'image:' + avatar.dataUrl
  const mascot = avatar.kind === 'mascot' ? avatar.id : null
  const ink = resolveBotInkColor(color, mascot).toLowerCase().replace(/^#([a-f0-9])([a-f0-9])([a-f0-9])$/, '#$1$1$2$2$3$3')
  if (avatar.kind === 'emoji') return `emoji:${avatar.emoji}:${ink}`
  const shape = BOT_MASCOTS.some(preset => preset.id === mascot) ? mascot : 'seahorse'
  return `mascot:${shape}:${ink}`
}

export function botUsingLook(bots: readonly BotSummary[], look: BotLook, exceptId?: string) {
  const key = appearanceKey(look)
  return bots.find(bot => bot.id !== exceptId && appearanceKey(bot) === key)
}

function* availableMascots(occupied: Set<string>): Generator<BotLook, never> {
  for (let round = 0; ; round++) {
    for (const mascot of BOT_MASCOTS) {
      const color = round === 0 ? mascot.defaultColor : BOT_COLORS[round - 1]
        ?? '#' + ((round * 0x9e3779) % 0x1000000).toString(16).padStart(6, '0')
      const look: BotLook = { avatar: { kind: 'mascot', id: mascot.id }, color }
      if (!occupied.has(appearanceKey(look))) yield look
    }
  }
}

export function suggestBotLook(bots: readonly BotSummary[], preferred?: BotLook): BotLook {
  const occupied = new Set(bots.map(appearanceKey))
  if (preferred && !occupied.has(appearanceKey(preferred))) return preferred
  return availableMascots(occupied).next().value
}

function distinctBotLooks(bots: BotSummary[]): BotSummary[] {
  // Reserve unique configured looks first. Sidebar order must not decide who keeps an avatar.
  const occupied = new Set(bots.map(appearanceKey))
  if (occupied.size === bots.length) return bots
  const candidates = availableMascots(occupied)
  const seen = new Set<string>()
  const replacements = new Map<string, BotLook>()
  for (const bot of [...bots].sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id))) {
    const key = appearanceKey(bot)
    if (seen.has(key)) {
      const look: BotLook = candidates.next().value
      occupied.add(appearanceKey(look))
      replacements.set(bot.id, look)
    }
    seen.add(key)
  }
  return bots.map(bot => replacements.has(bot.id) ? { ...bot, ...replacements.get(bot.id) } : bot)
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
  currentSnapshot = { bots: distinctBotLooks(Array.isArray(next?.bots) ? next.bots : []) }
  emit()
}

export function markBotActivitySeen(botId: string, seenEventId?: number) {
  const target = currentSnapshot.bots.find((b) => b.id === botId)
  if (target) {
    const nextSeen = Math.max(
      target.itemsSeenEventId || 0,
      seenEventId ?? target.itemsLastEventId ?? 0,
    )
    if (target.unseenItemActivity || nextSeen > (target.itemsSeenEventId || 0)) {
      setBotsSnapshotLocal({
        bots: currentSnapshot.bots.map((b) =>
          b.id === botId
            ? { ...b, unseenItemActivity: false, itemsSeenEventId: nextSeen }
            : b,
        ),
      })
    }
  }
  if (!isTauriRuntime() || typeof api.botsMarkItemsSeen !== 'function') return
  const explicitSeen = seenEventId && seenEventId > 0 ? seenEventId : undefined
  void Promise.resolve(api.botsMarkItemsSeen(botId, explicitSeen)).catch(() => {
    void refreshBotsSnapshot()
  })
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
          setBotsSnapshotLocal(snapshot)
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
          snapshotReady = true
          setBotsSnapshotLocal(snapshot)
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

export async function confirmAndDeleteBot(bot: BotSummary, zh: boolean): Promise<boolean> {
  const confirmed = await confirmDialog({
    message: zh
      ? `永久删除数字员工「${bot.name}」？家目录及其文件、事项和双方私聊窗口中的记录将永久删除。它的工作对话将归档，已写入工作对话的消息会随聊天保留。`
      : `Permanently delete "${bot.name}"? Its home folder and files, items, and history in both private chat views will be permanently deleted. Its work conversations will be archived. Messages already saved in work conversations will remain there.`,
    confirmLabel: zh ? '永久删除' : 'Delete permanently',
    danger: true,
  })
  if (confirmed) await api.botsDelete(bot.id)
  return confirmed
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

export interface BotMentionMatch {
  start: number
  end: number
  token: string
  bot: BotSummary
}

export function findBotMentions(
  text: string,
  bots: readonly BotSummary[],
  excludeBotId?: string | null,
): BotMentionMatch[] {
  if (!text.includes('@') || bots.length === 0) return []
  const candidates: Array<{ lowerNeedle: string; bot: BotSummary }> = []
  for (const bot of bots) {
    if (excludeBotId && bot.id === excludeBotId) continue
    const name = bot.name.trim()
    if (name) candidates.push({ lowerNeedle: `@${name.toLowerCase()}`, bot })
    const slug = bot.slug.trim()
    if (slug && slug.toLowerCase() !== name.toLowerCase()) {
      candidates.push({ lowerNeedle: `@${slug.toLowerCase()}`, bot })
    }
  }
  if (candidates.length === 0) return []
  candidates.sort((a, b) => b.lowerNeedle.length - a.lowerNeedle.length)

  const lower = text.toLowerCase()
  const matches: BotMentionMatch[] = []
  let index = 0
  while (index < lower.length) {
    const at = lower.indexOf('@', index)
    if (at < 0) break
    const prev = at > 0 ? lower[at - 1] : ''
    if (/[a-z0-9_.-]/.test(prev) || lower[at + 1] === '`') {
      index = at + 1
      continue
    }
    let matched: BotMentionMatch | null = null
    for (const { lowerNeedle, bot } of candidates) {
      if (!lower.startsWith(lowerNeedle, at)) continue
      const end = at + lowerNeedle.length
      const next = lower[end] ?? ''
      if (/[a-z0-9_./-]/.test(next)) continue
      matched = { start: at, end, token: text.slice(at, end), bot }
      break
    }
    if (matched) {
      matches.push(matched)
      index = matched.end
    } else {
      index = at + 1
    }
  }
  return matches
}

function escapeRegExp(source: string): string {
  return source.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
}

function transformMarkdownProseOutsideCodeAndLinks(
  line: string,
  transform: (segment: string) => string,
): string {
  // Keep inline `code` spans and Markdown links `[label](url)` intact during plain-prose rewrites.
  const protectedPattern = /`+[^`]*`+|!?\[[^\]]*\]\([^)]*\)/g
  let out = ''
  let last = 0
  for (const m of line.matchAll(protectedPattern)) {
    const idx = m.index ?? 0
    if (idx > last) out += transform(line.slice(last, idx))
    out += m[0]
    last = idx + m[0].length
  }
  if (last < line.length) out += transform(line.slice(last))
  return out
}

/**
 * Rewrites Bot references in assistant Markdown (outside fenced code blocks) into canonical
 * inline `` `@slug` `` tokens so `ChatMarkdown`'s `MarkdownInlineCode` renders them uniformly
 * as `[BotAvatar] 名字` without duplicating `**名字**（`@slug`）`.
 */
export function normalizeBotMentionsForMarkdown(
  content: string,
  bots: readonly BotSummary[],
): string {
  if (!content || bots.length === 0) return content
  const quickHit = content.includes('@') || bots.some((b) => content.includes(b.name))
  if (!quickHit) return content

  const sortedBots = [...bots].sort((a, b) => b.name.length - a.name.length)
  const lines = content.split('\n')
  let fenceMarker = ''

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    const fenceMatch = /^\s*(`{3,}|~{3,})/.exec(line)
    if (fenceMatch) {
      const marker = fenceMatch[1][0]
      if (!fenceMarker) fenceMarker = marker
      else if (marker === fenceMarker && /^\s*(?:`{3,}|~{3,})\s*$/.test(line)) fenceMarker = ''
      continue
    }
    if (fenceMarker) continue

    let updated = line
    // 1. Collapse redundant `**BotName**（`@slug`）` / `「BotName」(@slug)` into a single `` `@slug` ``
    for (const bot of sortedBots) {
      const nameEsc = escapeRegExp(bot.name.trim())
      const slugEsc = escapeRegExp(bot.slug.trim())
      if (!nameEsc) continue
      const refGroup = slugEsc && slugEsc.toLowerCase() !== nameEsc.toLowerCase()
        ? `(?:${nameEsc}|${slugEsc})`
        : nameEsc
      const redundantRe = new RegExp(
        `(?:\\*\\*${nameEsc}\\*\\*|「${nameEsc}」|${nameEsc})\\s*[（(]\\s*(?:\`@${refGroup}\`|@${refGroup})\\s*[）)]`,
        'gi',
      )
      updated = updated.replace(redundantRe, `\`@${bot.slug || bot.name}\``)
    }

    // 2. Convert plain prose `**BotName**` and `@BotName` / `@slug` into canonical inline `` `@slug` ``
    updated = transformMarkdownProseOutsideCodeAndLinks(updated, (segment) => {
      let seg = segment
      for (const bot of sortedBots) {
        const nameTrim = bot.name.trim()
        if (!nameTrim) continue
        const boldRe = new RegExp(`\\*\\*${escapeRegExp(nameTrim)}\\*\\*`, 'g')
        seg = seg.replace(boldRe, `\`@${bot.slug || nameTrim}\``)
      }
      if (!seg.includes('@')) return seg
      return seg.split(/(`[^`]+`)/g).map((chunk) => {
        if (chunk.startsWith('`')) return chunk
        const found = findBotMentions(chunk, sortedBots)
        if (found.length === 0) return chunk
        let built = ''
        let pos = 0
        for (const hit of found) {
          if (hit.start > pos) built += chunk.slice(pos, hit.start)
          built += `\`@${hit.bot.slug || hit.bot.name}\``
          pos = hit.end
        }
        if (pos < chunk.length) built += chunk.slice(pos)
        return built
      }).join('')
    })

    lines[i] = updated
  }

  return lines.join('\n')
}
