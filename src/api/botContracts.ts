import type { AgentRuntimeConfig } from './externalCliSettings'
import type { ScheduleRule } from './scheduledTaskContracts'

export interface BotConversationRef {
  id: string
  title: string
  bot_id?: string | null
  botId?: string | null
  [key: string]: unknown
}

export const BOT_KICKOFF_PREFIX = '[Kivio Bot: first-run setup]'

export function isBotKickoffMessage(content: string | undefined | null): boolean {
  return Boolean(content && content.trimStart().startsWith(BOT_KICKOFF_PREFIX))
}

export type ParsedBotSystemTurn =
  | { kind: 'kickoff' }
  | {
      kind: 'item_wakeup'
      header: string
      lines: string[]
    }
  | {
      kind: 'peer_request'
      senderName: string
      senderBotId?: string
      senderKind?: 'bot' | 'conversation'
      sourceConversationId?: string
      purpose: string
      subject: string
      body: string
    }
  | {
      kind: 'peer_reply'
      senderName: string
      senderBotId?: string
      body: string
    }

export function parseBotSystemTurnMessage(
  content: string | undefined | null,
): ParsedBotSystemTurn | null {
  if (!content) return null
  const trimmed = content.trim()
  if (!trimmed) return null
  if (trimmed.startsWith(BOT_KICKOFF_PREFIX)) {
    return { kind: 'kickoff' }
  }
  if (trimmed.startsWith('[事项看板唤醒 · ')) {
    const nl = trimmed.indexOf('\n')
    const rawHeader = (nl >= 0 ? trimmed.slice(0, nl) : trimmed).replace(/^\[|\]$/g, '').trim()
    const rest = nl >= 0 ? trimmed.slice(nl + 1) : ''
    const beforeFooter = rest.split(/\n\n请根据上述最新进展继续推进事项/)[0] ?? rest
    const lines = beforeFooter
      .split('\n')
      .map((l) => l.trim())
      .filter((l) => l.length > 0 && l !== '主人选择的答复：{}')
    return {
      kind: 'item_wakeup',
      header: rawHeader,
      lines,
    }
  }
  const isWorkConvRequest = trimmed.startsWith('[工作会话协同请求 · ')
  if (trimmed.startsWith('[跨数字员工请求 · ') || isWorkConvRequest) {
    const nl = trimmed.indexOf('\n')
    const head = nl >= 0 ? trimmed.slice(0, nl) : trimmed
    const senderName =
      head.match(/来自(?:对话)?「([^」]+)」/)?.[1]?.trim() ||
      (isWorkConvRequest ? '当前工作会话' : '其他数字员工')
    const senderBotId = head.match(/\(id:\s*`([^`]+)`\)/)?.[1]?.trim()
    const sourceConversationId = head.match(/\(conv:\s*`([^`]+)`\)/)?.[1]?.trim()
    const purpose = head.match(/类型：([a-z_]+)/i)?.[1]?.trim() || 'question'
    const subject = head.match(/主题：([^\]]+)/)?.[1]?.trim() || ''
    const xmlBody = trimmed.match(/<peer_bot_message[^>]*>([\s\S]*?)<\/peer_bot_message>/)?.[1]?.trim()
    const body = xmlBody ?? (nl >= 0 ? trimmed.slice(nl + 1).trim() : '')
    return {
      kind: 'peer_request',
      senderName,
      ...(senderBotId ? { senderBotId } : {}),
      ...(isWorkConvRequest ? { senderKind: 'conversation' as const } : {}),
      ...(sourceConversationId ? { sourceConversationId } : {}),
      purpose,
      subject,
      body,
    }
  }
  if (trimmed.startsWith('[跨数字员工问题回执 · ')) {
    const nl = trimmed.indexOf('\n')
    const head = nl >= 0 ? trimmed.slice(0, nl) : trimmed
    const senderName = head.match(/来自「([^」]+)」/)?.[1]?.trim() || '其他数字员工'
    const senderBotId = head.match(/\(id:\s*`([^`]+)`\)/)?.[1]?.trim()
    const xmlBody = trimmed.match(/<peer_bot_reply[^>]*>([\s\S]*?)<\/peer_bot_reply>/)?.[1]?.trim()
    const body = xmlBody ?? (nl >= 0 ? trimmed.slice(nl + 1).trim() : '')
    return {
      kind: 'peer_reply',
      senderName,
      ...(senderBotId ? { senderBotId } : {}),
      body,
    }
  }
  return null
}

export function isBotSyntheticUserMessage(content: string | undefined | null): boolean {
  return parseBotSystemTurnMessage(content) !== null
}

export function summarizeBotSystemTurnPreview(content: string | undefined | null): string | null {
  const parsed = parseBotSystemTurnMessage(content)
  if (!parsed) return null
  switch (parsed.kind) {
    case 'kickoff':
      return '初始建档引导'
    case 'item_wakeup':
      return parsed.header
    case 'peer_request': {
      const action = parsed.purpose === 'handoff' ? '任务移交' : '协同提问'
      const prefix =
        parsed.senderKind === 'conversation'
          ? `来自对话「${parsed.senderName}」的${action}`
          : `来自「${parsed.senderName}」的${action}`
      return parsed.subject ? `${prefix}：${parsed.subject}` : prefix
    }
    case 'peer_reply':
      return `来自「${parsed.senderName}」的协同答复`
  }
}

export type BotAvatar =
  | { kind: 'mascot'; id: string }
  | { kind: 'emoji'; emoji: string }
  | { kind: 'image'; dataUrl: string }

export interface BotRuntimeSelection {
  followDefault: boolean
  agentRuntime: AgentRuntimeConfig
  providerId?: string | null
  model?: string | null
  thinkingLevel?: string | null
}

export type TidyUpFrequency = 'night' | 'week'

export interface BotTidyUpConfig {
  enabled: boolean
  every: TidyUpFrequency
  lastRunAt?: number | null
  throughAt?: number | null
  consecutiveFailures: number
  lastError?: string | null
}

export type BotConnectorKind =
  | 'feishu'
  | 'wechat'
  | 'telegram'
  | 'slack'
  | 'discord'
  | 'webhook_custom'

export type BotConnectorSessionRouting = 'home_chat' | 'per_external_thread'

export interface BotConnectorSlot {
  kind: BotConnectorKind
  enabled: boolean
  displayName: string
  credentialRef?: string | null
  sessionRouting: BotConnectorSessionRouting
  allowedSenders: string[]
  requireApprovalForUnknown: boolean
}

export interface BotSummary {
  id: string
  slug: string
  name: string
  avatar: BotAvatar
  color: string
  homeConversationId?: string | null
  runtime: BotRuntimeSelection
  inheritGlobalL1: boolean
  paused: boolean
  firstRun: boolean
  templateId?: string | null
  tidyUp: BotTidyUpConfig
  itemsStaleDays: number
  itemsSeenEventId: number
  connector?: BotConnectorSlot | null
  sortOrder: number
  createdAt: number
  updatedAt: number
  homePath: string
  soulSummary?: string | null
  soulSignature?: string
  memorySignature?: string
  itemsLastEventId?: number
  needsYouCount: number
  workingCount: number
  waitingCount: number
  unseenItemActivity: boolean
}

export interface BotsSnapshot {
  bots: BotSummary[]
}

export interface BotCreateInput {
  name: string
  purpose?: string | null
  avatar?: BotAvatar | null
  color?: string | null
  runtime?: BotRuntimeSelection | null
  inheritGlobalL1?: boolean
  templateId?: string | null
  selectedSkills?: string[] | null
  includeSchedules?: boolean
}

export interface BotUpdateInput {
  name?: string
  avatar?: BotAvatar
  color?: string
  runtime?: BotRuntimeSelection
  inheritGlobalL1?: boolean
  paused?: boolean
  tidyUp?: BotTidyUpConfig
  itemsStaleDays?: number
  connector?: BotConnectorSlot | null
}

export type BotTemplateCategory = 'daily' | 'coding' | 'content'

export interface BotTemplateSkill {
  id: string
  name: string
  line: string
}

export interface BotTemplateSchedule {
  id: string
  name: string
  whenLabel: string
  whatLabel: string
  schedule: ScheduleRule
  prompt: string
}

export interface BotTemplate {
  id: string
  category: BotTemplateCategory
  name: string
  line: string
  purpose: string
  watches: string
  does: string
  reports: string
  firstChat: string
  mascot: string
  color: string
  examples: string[]
  skills: BotTemplateSkill[]
  schedules: BotTemplateSchedule[]
}

export type BotItemStatus =
  | 'planned'
  | 'working'
  | 'waiting'
  | 'needs_you'
  | 'done'
  | 'canceled'

export interface BotItemAsk {
  id: string
  question: string
  options: string[]
  multi?: boolean
  recommended?: string | null
}

export interface BotItemQuestion {
  comment?: string | null
  asks: BotItemAsk[]
}

export type BotItemLinkKind = 'delegation' | 'schedule' | 'automation' | 'url' | 'file'

export interface BotItemLink {
  kind: BotItemLinkKind
  ref: string
  targetConversationId?: string | null
  label?: string | null
  addedEventId: number
}

export interface BotItem {
  uid: string
  number: number
  ownerBotId: string
  conversationId: string
  title: string
  description: string
  doneMeans: string
  status: BotItemStatus
  question?: BotItemQuestion | null
  waitSummary?: string | null
  closeNote?: string | null
  snoozedUntil?: number | null
  version: number
  lastEventId: number
  lastActivityAt: number
  createdAt: number
  updatedAt: number
  closedAt?: number | null
  links: BotItemLink[]
}

export interface BotItemEvent {
  id: number
  itemUid: string
  actionGroupId: number
  kind: string
  actor: Record<string, unknown> | null
  data: Record<string, unknown> | null
  createdAt: number
}

export interface BotItemDetail {
  item: BotItem
  events: BotItemEvent[]
}

export interface OwnerSaveItemInput {
  number?: number | null
  title?: string | null
  description?: string | null
  doneMeans?: string | null
  status?: BotItemStatus | null
  question?: BotItemQuestion | null
  waitSummary?: string | null
  closeNote?: string | null
  expectedVersion?: number | null
}

export interface BotHomeDocument {
  content: string
  signature: string
  lineCount: number
}

export interface MemoryLineDiff {
  line: string
  after?: string | null
}

export interface BotMemoryHistoryEntry {
  id: string
  botId: string
  actorKind: string
  actorDetail?: string | null
  added: MemoryLineDiff[]
  removed: MemoryLineDiff[]
  undoable: boolean
  undoneBy?: string | null
  createdAt: number
}

export interface TidyUpOutcome {
  appliedOps: number
  mergedRemoved: number
  retiredRemoved: number
  demotedMoved: number
  skippedInvalidOps: number
  historyId?: string | null
}

export interface BotCreatedResult {
  bot: BotSummary
  homeConversation: BotConversationRef
}
