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

export type BotItemLinkKind = 'delegation' | 'schedule' | 'url' | 'file'

export interface BotItemLink {
  kind: BotItemLinkKind
  ref: string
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
