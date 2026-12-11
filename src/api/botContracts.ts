import type { AgentRuntimeConfig } from './externalCliSettings'
import type { ScheduleRule, ScheduledTaskPrecheck } from './scheduledTaskContracts'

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
      kind: 'work_request'
      senderName: string
      sourceConversationId?: string
      sourceMessageId?: string
      purpose: string
      subject: string
      body: string
    }
  | {
      kind: 'work_reply'
      senderName: string
      senderBotId?: string
      sourceConversationId?: string
      sourceMessageId?: string
      replyKind?: 'needs_input' | 'completed' | 'failed'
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
  if (trimmed.startsWith('[工作会话协同请求 · ')) {
    const nl = trimmed.indexOf('\n')
    const head = nl >= 0 ? trimmed.slice(0, nl) : trimmed
    const senderName =
      head.match(/来自对话「([^」]+)」/)?.[1]?.trim() || '当前工作会话'
    const sourceConversationId = head.match(/\(conv:\s*`([^`]+)`\)/)?.[1]?.trim()
    const sourceMessageId = head.match(/\(message:\s*`([^`]+)`\)/)?.[1]?.trim()
    const purpose = head.match(/类型：([a-z_]+)/i)?.[1]?.trim() || 'question'
    const subject = head.match(/主题：([^\]]+)/)?.[1]?.trim() || ''
    const xmlBody = trimmed.match(/<peer_bot_message[^>]*>([\s\S]*?)<\/peer_bot_message>/)?.[1]?.trim()
    const body = xmlBody ?? (nl >= 0 ? trimmed.slice(nl + 1).trim() : '')
    return {
      kind: 'work_request',
      senderName,
      ...(sourceConversationId ? { sourceConversationId } : {}),
      ...(sourceMessageId ? { sourceMessageId } : {}),
      purpose,
      subject,
      body,
    }
  }
  if (trimmed.startsWith('[工作会话咨询回执 · ') || trimmed.startsWith('[跨数字员工问题回执 · ')) {
    const nl = trimmed.indexOf('\n')
    const head = nl >= 0 ? trimmed.slice(0, nl) : trimmed
    const senderName = head.match(/来自「([^」]+)」/)?.[1]?.trim() || '其他数字员工'
    const senderBotId = head.match(/\(id:\s*`([^`]+)`\)/)?.[1]?.trim()
    const sourceConversationId = head.match(/\(conv:\s*`([^`]+)`\)/)?.[1]?.trim()
    const sourceMessageId = head.match(/\(message:\s*`([^`]+)`\)/)?.[1]?.trim()
    const replyKind = head.match(/类型：([a-z_]+)/)?.[1]
    const xmlBody = trimmed.match(/<peer_bot_reply[^>]*>([\s\S]*?)<\/peer_bot_reply>/)?.[1]?.trim()
    const body = xmlBody ?? (nl >= 0 ? trimmed.slice(nl + 1).trim() : '')
    return {
      kind: 'work_reply',
      senderName,
      ...(senderBotId ? { senderBotId } : {}),
      ...(sourceConversationId ? { sourceConversationId } : {}),
      ...(sourceMessageId ? { sourceMessageId } : {}),
      ...(replyKind === 'needs_input' || replyKind === 'completed' || replyKind === 'failed' ? { replyKind } : {}),
      body,
    }
  }
  return null
}

export function parseBotDirectPromptHeader(
  content: string | undefined | null,
): { senderName: string; subject: string } | null {
  if (!content) return null
  const match = /^\[Bot 私聊\]\r?\n>\s*来自「([^」\r\n]+)」(?:\s*·\s*([^\r\n]*))?/.exec(content.trimStart())
  if (!match) return null
  return {
    senderName: match[1]?.trim() || '数字员工',
    subject: match[2]?.trim() || '',
  }
}

export function parseBotDirectPromptMessageId(content: string | undefined | null): string | undefined {
  if (!content) return undefined
  return /^本条消息 ID：(msg_dm_[A-Za-z0-9_-]+)(?=。|\s|$)/m.exec(content)?.[1]
}

export function parseBotWorkRequestId(content: string | undefined | null): string | undefined {
  if (!content) return undefined
  return /^协作请求 ID：(msg_(?:peer|ord)_[A-Za-z0-9_-]+)(?=。|\s|$)/m.exec(content)?.[1]
}

const RETIRED_BOT_RELAY_HEADERS = [
  { prefix: '[跨数字员工请求 · ', bodyTag: '<peer_bot_message', botOnly: false },
  { prefix: '[跨数字员工问题回执 · ', bodyTag: '<peer_bot_reply', botOnly: true },
]

export function isRetiredBotRelayTitle(title: string, inBotConversation = true): boolean {
  const trimmed = title.trimStart()
  return RETIRED_BOT_RELAY_HEADERS.some(({ prefix, botOnly }) => (!botOnly || inBotConversation) && trimmed.startsWith(prefix))
}

export function isRetiredBotRelay(content: string | undefined | null, inBotConversation = true): boolean {
  const text = content?.trimStart() ?? ''
  return RETIRED_BOT_RELAY_HEADERS.some(
    ({ prefix, bodyTag, botOnly }) => (!botOnly || inBotConversation) && text.startsWith(prefix) && text.includes(bodyTag),
  )
}

export function isBotSyntheticUserMessage(content: string | undefined | null): boolean {
  return isRetiredBotRelay(content) || parseBotSystemTurnMessage(content) !== null || parseBotDirectPromptHeader(content) !== null
}

export function summarizeBotSystemTurnPreview(content: string | undefined | null): string | null {
  const direct = parseBotDirectPromptHeader(content)
  if (direct) {
    return direct.subject
      ? `来自「${direct.senderName}」的私聊：${direct.subject}`
      : `来自「${direct.senderName}」的私聊`
  }
  const parsed = parseBotSystemTurnMessage(content)
  if (!parsed) return null
  switch (parsed.kind) {
    case 'kickoff':
      return '初始建档引导'
    case 'item_wakeup':
      return parsed.header
    case 'work_request': {
      const action = parsed.purpose === 'handoff' ? '任务移交' : '协同提问'
      const prefix = `来自对话「${parsed.senderName}」的${action}`
      return parsed.subject ? `${prefix}：${parsed.subject}` : prefix
    }
    case 'work_reply':
      return `消息来自「${parsed.senderName}」`
  }
}

export type BotAvatar =
  | { kind: 'mascot'; id: string }
  | { kind: 'emoji'; emoji: string }
  | { kind: 'image'; dataUrl: string }

export function parseBotAvatarValue(value: unknown): BotAvatar | undefined {
  if (!value) return undefined
  if (typeof value === 'string') {
    const trimmed = value.trim()
    if (!trimmed) return undefined
    if (/^(?:data:image\/|https?:\/\/|blob:|\/)/i.test(trimmed)) {
      return { kind: 'image', dataUrl: trimmed }
    }
    if ([...trimmed].length <= 4 && /\p{Extended_Pictographic}/u.test(trimmed)) {
      return { kind: 'emoji', emoji: trimmed }
    }
    return undefined
  }
  if (typeof value !== 'object') return undefined
  const obj = value as Record<string, unknown>
  if (obj.kind === 'mascot' && typeof obj.id === 'string' && obj.id.trim()) {
    return { kind: 'mascot', id: obj.id.trim() }
  }
  if (obj.kind === 'emoji' && typeof obj.emoji === 'string' && obj.emoji.trim()) {
    return { kind: 'emoji', emoji: obj.emoji.trim() }
  }
  if (obj.kind === 'image') {
    const url = typeof obj.dataUrl === 'string' ? obj.dataUrl.trim()
      : typeof obj.url === 'string' ? obj.url.trim() : ''
    if (url) return { kind: 'image', dataUrl: url }
  }
  if (typeof obj.mascot === 'string' && obj.mascot.trim()) {
    return { kind: 'mascot', id: obj.mascot.trim() }
  }
  if (typeof obj.emoji === 'string' && obj.emoji.trim()) {
    return { kind: 'emoji', emoji: obj.emoji.trim() }
  }
  if (typeof obj.dataUrl === 'string' && obj.dataUrl.trim()) {
    return { kind: 'image', dataUrl: obj.dataUrl.trim() }
  }
  return undefined
}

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

export interface BotExclusiveSkill {
  id: string
  name: string
  description: string
  path: string
}

export type BotApprovalPolicyMode =
  | 'inherit'
  | 'auto'
  | 'readonly_auto_sensitive_confirm'
  | 'always_confirm'

export interface BotToolPolicy {
  approvalPolicy: BotApprovalPolicyMode
  gateIrreversibleActions: boolean
  allowedTools: string[]
}

export const DEFAULT_BOT_TOOL_POLICY: BotToolPolicy = {
  approvalPolicy: 'inherit',
  gateIrreversibleActions: true,
  allowedTools: [],
}

export interface BotUsageBucket {
  inputTokens: number
  cachedInputTokens: number
  outputTokens: number
  totalTokens: number
  costUsd: number
  requestCount: number
  cacheHitRate: number | null
}

export interface BotUsageReport {
  botId: string
  days: number
  total: BotUsageBucket
  scheduled: BotUsageBucket
  interactive: BotUsageBucket
  routineRunsTotal: number
  routineRunsFailed: number
  routineRunsSilent: number
}

export interface VaultSecretMeta {
  id: string
  name: string
  description: string
  maskedPreview: string
  allowedBotIds: string[]
  createdAt: number
  updatedAt: number
}

export interface VaultSecretUpsertInput {
  id?: string | null
  name: string
  value?: string | null
  description?: string | null
  allowedBotIds: string[]
}

export interface BotPageSummary {
  id: string
  botId: string
  slug: string
  title: string
  height: number
  revision: number
  sourceConversationId?: string | null
  updatedAt: number
}

export interface BotPagePreview {
  id: string
  url: string
  slug: string
  title: string
  height: number
  revision: number
  updatedAt: number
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
  knowledgeBaseIds?: string[]
  paused: boolean
  firstRun: boolean
  templateId?: string | null
  tidyUp: BotTidyUpConfig
  itemsStaleDays: number
  itemsSeenEventId: number
  toolPolicy?: BotToolPolicy | null
  connector?: BotConnectorSlot | null
  sortOrder: number
  createdAt: number
  updatedAt: number
  homePath: string
  skillsPath?: string
  exclusiveSkills?: BotExclusiveSkill[]
  soulSummary?: string | null
  soulSignature?: string
  memorySignature?: string
  itemsLastEventId?: number
  needsYouCount: number
  workingCount: number
  waitingCount: number
  unseenItemActivity: boolean
}

export interface BotPeerRequestStatus {
  phase: 'queued' | 'working' | 'waiting' | 'reply_pending' | 'needs_input' | 'completed' | 'failed' | 'reply_failed'
  detail?: string | null
  automation?: boolean
}

export interface BotDirectMessageRef {
  messageId: string
  threadId: string
  senderBotId: string
  recipientBotId: string
}

export type BotDirectDeliveryState = 'pending' | 'waiting_paused' | 'needs_topic' | 'failed' | 'delivered' | 'silent' | 'needs_human'

export interface BotDirectMessage extends BotDirectMessageRef {
  replyTo?: string | null
  body: string
  subject: string
  kind: string
  sequence: number
  createdAt: number
  deliveryState: BotDirectDeliveryState
  error?: string | null
  bindingVersion: number
  targetConversationId: string
  roundFinished?: boolean
  hasReply?: boolean
  canRetry?: boolean
}

export interface BotDirectContact {
  botId: string
  name: string
}

export interface BotReceivingTopic {
  id: string
  title: string
  isHome: boolean
}

export interface BotDirectMessageQuery {
  botId: string
  peerBotId: string
  threadId?: string
  messageId?: string
  before?: number
  after?: number
  limit?: number
}

export interface BotDirectMessagePage {
  messages: BotDirectMessage[]
  hasEarlier: boolean
  hasLater: boolean
}

export function botDirectMessageRef(value: unknown): BotDirectMessageRef | undefined {
  if (!value || typeof value !== 'object') return
  if (!('messageId' in value) || !('threadId' in value) || !('senderBotId' in value) || !('recipientBotId' in value)) return
  const { messageId, threadId, senderBotId, recipientBotId } = value
  if (typeof messageId === 'string' && messageId && typeof threadId === 'string' && threadId
    && typeof senderBotId === 'string' && senderBotId && typeof recipientBotId === 'string' && recipientBotId) {
    return { messageId, threadId, senderBotId, recipientBotId }
  }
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
  knowledgeBaseIds?: string[] | null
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
  knowledgeBaseIds?: string[]
  paused?: boolean
  tidyUp?: BotTidyUpConfig
  itemsStaleDays?: number
  toolPolicy?: BotToolPolicy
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
  precheck?: ScheduledTaskPrecheck | null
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
