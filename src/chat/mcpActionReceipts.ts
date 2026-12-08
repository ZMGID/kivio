import { createContext } from 'react'
import { parsedRecord, record } from '../api/subagents'
import {
  botDirectMessageRef,
  parseBotAvatarValue,
  type BotAvatar,
  type BotDirectMessageRef,
} from '../api/botContracts'
import { kivioMcpInvocation, kivioMcpResult, kivioMcpResultFailed, kivioMcpResultText } from './kivioMcpTool'
import { normalizeToolCallStatus } from './toolStatus'
import type { ToolCallRecord } from './types'

export const BotDirectReceiptOwners = createContext<ReadonlyMap<string, { messageId: string; toolId: string }>>(new Map())

export const BotDirectReplyTargets = createContext<ReadonlyMap<string, { peerBotId?: string; peerName?: string }>>(new Map())

export const BotWorkRequestTargets = createContext<
  ReadonlyMap<string, { sourceConversationId?: string; senderName: string; subject?: string }>
>(new Map())

type ConversationReceiptRow = {
  index: number
  title: string
} & (
  | { kind: 'created'; conversationId: string; taskId?: string; warning?: string }
  | { kind: 'forked'; conversationId: string; warning?: string }
  | { kind: 'failed'; error: string }
)

export type ScheduleTimelineAction =
  | 'create'
  | 'pause'
  | 'resume'
  | 'update'
  | 'delete'
  | 'run_now'
  | 'webhook_enable'
  | 'webhook_disable'
  | 'manage'

export type ScheduleReceiptPhase = 'running' | 'confirmed' | 'unconfirmed' | 'failed' | 'cancelled'

export type ScheduleReceiptData = {
  resource: 'schedule'
  action: ScheduleTimelineAction
  phase: ScheduleReceiptPhase
  taskId?: string
  runId?: string
  runStatus?: string
  title?: string
  fallbackTarget?: string
  nextRunAt?: string
  error?: string
}

export type BotCallReceiptData = {
  resource: 'bot-call'
  phase: 'running' | 'failed'
  action: 'send' | 'reply' | 'create'
  peerRef?: string
  peerName?: string
  replyTo?: string
  requestId?: string
  subject?: string
  embeddedAvatar?: BotAvatar
  embeddedColor?: string
  error?: string
  silent?: boolean
}

export type BotWorkReplyReceiptData = {
  resource: 'bot-work-reply'
  requestId: string
  messageId?: string
  replyKind?: 'completed' | 'needs_input' | 'failed'
  targetConversationId?: string
  targetConversationTitle?: string
}

export type McpActionReceiptData =
  | { resource: 'conversation'; rows: ConversationReceiptRow[] }
  | ScheduleReceiptData
  | {
      resource: 'bot-direct-message'
      reference: BotDirectMessageRef
      peerName?: string
      subject?: string
      targetConversationId?: string
      embeddedAvatar?: BotAvatar
      embeddedColor?: string
      silent?: boolean
    }
  | {
      resource: 'bot-send'
      toBotId?: string
      toBotName: string
      purpose: 'handoff' | 'question' | 'status'
      delivery?: 'queued' | 'deduplicated' | 'recorded_quietly' | 'created' | 'created_and_dispatched'
      requestId?: string
      subject?: string
      targetConversationId?: string
      embeddedAvatar?: BotAvatar
      embeddedColor?: string
    }
  | BotWorkReplyReceiptData
  | BotCallReceiptData

function nonempty(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value.trim() : undefined
}

function localConversationId(value: unknown): string | undefined {
  const id = nonempty(value)
  return id && !id.startsWith('peer:') ? id : undefined
}

function extractEmbeddedBotVisual(
  sources: ReadonlyArray<Record<string, unknown> | undefined>,
  incoming = false,
): { embeddedAvatar?: BotAvatar; embeddedColor?: string } {
  const avatarKeys = incoming
    ? ['fromBotAvatar', 'senderAvatar', 'peerAvatar', 'avatar']
    : ['toBotAvatar', 'recipientAvatar', 'peerAvatar', 'avatar']
  const colorKeys = incoming
    ? ['fromBotColor', 'senderColor', 'peerColor', 'color']
    : ['toBotColor', 'recipientColor', 'peerColor', 'color']
  let embeddedAvatar: BotAvatar | undefined
  let embeddedColor: string | undefined
  for (const src of sources) {
    if (!src) continue
    if (!embeddedAvatar) {
      for (const key of avatarKeys) {
        const parsed = parseBotAvatarValue(src[key])
        if (parsed) {
          embeddedAvatar = parsed
          break
        }
      }
    }
    if (!embeddedColor) {
      for (const key of colorKeys) {
        const c = nonempty(src[key])
        if (c) {
          embeddedColor = c
          break
        }
      }
    }
  }
  return { embeddedAvatar, embeddedColor }
}

function extractToolErrorText(tool: ToolCallRecord, result?: Record<string, unknown>): string | undefined {
  const fromResult = nonempty(result?.error)
  if (fromResult) return fromResult
  const fromTool = nonempty(tool.error)
  if (fromTool) return fromTool
  const wireText = nonempty(kivioMcpResultText(tool))
  if (wireText) {
    const parsed = parsedRecord(wireText)
    const nestedErr = nonempty(parsed.error) ?? nonempty(parsed.message)
    if (nestedErr) return nestedErr
    if (!wireText.startsWith('{')) return wireText
  }
  return undefined
}

function isSilentBotReplyArgs(args: Record<string, unknown>): boolean {
  const kind = nonempty(args.kind) ?? nonempty(args.reply_kind)
  return kind === 'progress' || kind === 'acknowledged' || kind === 'accepted'
}

function botSendRetryKey(call: NonNullable<ReturnType<typeof kivioMcpInvocation>>): string | null {
  if (call.name !== 'bot_send') return null
  const action = nonempty(call.args.action)
  if (action !== 'send' && action !== 'reply' && action !== 'create') return null
  const opKey = nonempty(call.args.operation_key)
  if (opKey) return `op:${opKey}`
  const target = action === 'send'
    ? nonempty(call.args.to)?.replace(/^@+/, '').toLowerCase()
    : action === 'create'
      ? nonempty(call.args.name)?.toLowerCase()
      : (nonempty(call.args.reply_to) ?? nonempty(call.args.request_id))
  return target ? `${action}:${target}` : null
}

/**
 * Returns failed `bot_send` calls that were retried and succeeded later in the same turn,
 * so their transient failure stays inside the Work disclosure instead of remaining a top-level error notice.
 */
export function supersededBotCallErrors(tools: readonly ToolCallRecord[]): Set<ToolCallRecord> {
  const succeededKeys = new Set<string>()
  const superseded = new Set<ToolCallRecord>()
  for (let i = tools.length - 1; i >= 0; i -= 1) {
    const tool = tools[i]
    const call = kivioMcpInvocation(tool)
    const key = call ? botSendRetryKey(call) : null
    if (!key) continue
    const receipt = mcpActionReceipt(tool)
    if (receipt?.resource === 'bot-call' && receipt.phase === 'failed') {
      if (succeededKeys.has(key)) superseded.add(tool)
    } else if (
      receipt?.resource === 'bot-send'
      || receipt?.resource === 'bot-direct-message'
      || receipt?.resource === 'bot-work-reply'
      || (call?.args.action === 'reply' && normalizeToolCallStatus(tool.status) === 'completed' && !kivioMcpResultFailed(tool))
    ) {
      succeededKeys.add(key)
    }
  }
  return superseded
}

export function directMessageReceipt(tool: ToolCallRecord, call?: ReturnType<typeof kivioMcpInvocation>) {
  const structured = record(tool.structured_content ?? tool.structuredContent)
  const hostResult = record(structured.kivioMcpResult)
  // Imported tool calls can be numerous. Only inspect payloads from Bot tooling,
  // or the host's explicit receipt attached when a CLI omitted its result.
  const name = tool.tool_name || tool.toolName || tool.name || ''
  if (!structured.botDirectMessage && !hostResult.botDirectMessage) {
    if (!call && !/bot_send|tool_call|use_tool|write/i.test(name)) return null
    call ??= kivioMcpInvocation(tool)
    if (call?.name !== 'bot_send') return null
  }
  const result = kivioMcpResult(tool) ?? hostResult
  const reference = botDirectMessageRef(structured.botDirectMessage ?? result.botDirectMessage)
  if (!reference || kivioMcpResultFailed(tool)) return null
  const { embeddedAvatar, embeddedColor } = extractEmbeddedBotVisual([result, structured, call?.args], false)
  const targetConversationId = localConversationId(result.targetConversationId ?? structured.targetConversationId)
  const peerName = nonempty(result.toBotName) ?? nonempty(structured.toBotName) ?? nonempty(call?.args.to)
  const subject = nonempty(result.subject) ?? nonempty(structured.subject) ?? nonempty(call?.args.subject)
  return {
    resource: 'bot-direct-message' as const,
    reference,
    ...(peerName ? { peerName } : {}),
    ...(subject ? { subject } : {}),
    ...(targetConversationId ? { targetConversationId } : {}),
    ...(embeddedAvatar ? { embeddedAvatar } : {}),
    ...(embeddedColor ? { embeddedColor } : {}),
    silent: (result.deliveryState ?? structured.deliveryState) === 'silent'
      || Boolean(call && isSilentBotReplyArgs(call.args)),
  }
}

const PURE_SCHEDULE_QUERY_ACTIONS = new Set(['list', 'get', 'runs', 'preview', 'view', 'status'])

const SUPPORTED_SCHEDULE_ACTIONS = new Set([
  'create',
  'update',
  'delete',
  'run_now',
  'pause',
  'disable',
  'resume',
  'enable',
  'set_enabled',
  'manage',
])

function hasNonEnableSchedulePatch(args: Record<string, unknown>): boolean {
  return Boolean(
    nonempty(args.name)
    || nonempty(args.prompt)
    || args.schedule != null
    || args.delay_minutes != null
    || args.missed_run_grace_minutes != null
    || args.missedRunGraceMinutes != null
    || args.precheck != null,
  )
}

function classifyScheduleIntent(rawAction: string, args: Record<string, unknown>): ScheduleTimelineAction {
  if (rawAction === 'pause' || rawAction === 'disable') return 'pause'
  if (rawAction === 'resume' || rawAction === 'enable') return 'resume'
  if (rawAction === 'set_enabled') {
    if (args.enabled === false) return 'pause'
    if (args.enabled === true) return 'resume'
    return 'update'
  }
  if (rawAction === 'update') {
    if (args.enabled === false) return 'pause'
    if (args.enabled === true && !hasNonEnableSchedulePatch(args)) return 'resume'
    return 'update'
  }
  if (rawAction === 'create' || rawAction === 'delete' || rawAction === 'run_now') return rawAction
  return 'manage'
}

function resolveWebhookScheduleReceipt(
  tool: ToolCallRecord,
  call: NonNullable<ReturnType<typeof kivioMcpInvocation>>,
): ScheduleReceiptData | null {
  const args = call.args
  const rawAction = nonempty(args.action)
  if (!rawAction || rawAction === 'status') return null
  if (rawAction !== 'create' && rawAction !== 'issue' && rawAction !== 'revoke') return null
  const action: ScheduleTimelineAction = rawAction === 'revoke' ? 'webhook_disable' : 'webhook_enable'
  const rawStatus = normalizeToolCallStatus(tool.status)
  const effectiveStatus = rawStatus === 'running' || rawStatus === 'completed' ? call.nestedStatus ?? rawStatus : rawStatus
  const taskId = nonempty(args.id) ?? nonempty(args.task_id)
  const argTitle = nonempty(args.name) ?? nonempty(args.task)
  const fallbackTarget = !argTitle ? taskId : undefined

  if (effectiveStatus === 'running' || effectiveStatus === 'pending') {
    return { resource: 'schedule', action, phase: 'running', taskId, title: argTitle, fallbackTarget }
  }
  if (effectiveStatus === 'cancelled' || effectiveStatus === 'skipped') {
    return { resource: 'schedule', action, phase: 'cancelled', taskId, title: argTitle, fallbackTarget }
  }
  if (call.nestedStatus) {
    return {
      resource: 'schedule',
      action,
      phase: effectiveStatus === 'error' ? 'failed' : 'unconfirmed',
      taskId,
      title: argTitle,
      fallbackTarget,
    }
  }
  const result = kivioMcpResult(tool) ?? record(tool.structured_content ?? tool.structuredContent)
  if (effectiveStatus === 'error' || Boolean(nonempty(result.error)) || kivioMcpResultFailed(tool)) {
    return {
      resource: 'schedule',
      action,
      phase: 'failed',
      taskId,
      title: argTitle,
      fallbackTarget,
      error: extractToolErrorText(tool, result),
    }
  }
  const title = nonempty(result.taskName) ?? argTitle
  const confirmed = action === 'webhook_enable'
    ? Boolean(nonempty(result.webhook_url) || nonempty(result.url) || result.active === true)
    : ('revoked' in result || result.active === false)
  return {
    resource: 'schedule',
    action,
    phase: confirmed ? 'confirmed' : 'unconfirmed',
    taskId,
    title,
    fallbackTarget: !title ? taskId : undefined,
  }
}

function resolveScheduleReceipt(
  tool: ToolCallRecord,
  call: ReturnType<typeof kivioMcpInvocation>,
  nativeSchedule: RegExpExecArray | null,
): ScheduleReceiptData | null {
  const args = call?.args ?? parsedRecord(tool.arguments ?? tool.args ?? tool.input)
  const rawAction = nativeSchedule?.[1] ?? (typeof args.action === 'string' ? args.action.trim() : call?.name === 'schedule' ? 'manage' : undefined)
  if (!rawAction || PURE_SCHEDULE_QUERY_ACTIONS.has(rawAction)) return null
  if (!SUPPORTED_SCHEDULE_ACTIONS.has(rawAction)) return null

  const intentAction = classifyScheduleIntent(rawAction, args)
  const rawStatus = normalizeToolCallStatus(tool.status)
  const effectiveStatus = rawStatus === 'running' || rawStatus === 'completed' ? call?.nestedStatus ?? rawStatus : rawStatus
  const argTaskId = nonempty(args.id) ?? nonempty(args.task_id)
  const argTitle = nonempty(args.name)
  const fallbackTarget = !argTitle ? argTaskId : undefined

  if (effectiveStatus === 'running' || effectiveStatus === 'pending') {
    return {
      resource: 'schedule',
      action: intentAction,
      phase: 'running',
      taskId: argTaskId,
      title: argTitle,
      fallbackTarget,
    }
  }
  if (effectiveStatus === 'cancelled' || effectiveStatus === 'skipped') {
    return {
      resource: 'schedule',
      action: intentAction,
      phase: 'cancelled',
      taskId: argTaskId,
      title: argTitle,
      fallbackTarget,
    }
  }
  // Code Mode lets the script replace the outer result. Only the nested status belongs to the scheduled task call.
  if (call?.nestedStatus) {
    return {
      resource: 'schedule',
      action: intentAction,
      phase: effectiveStatus === 'error' ? 'failed' : 'unconfirmed',
      taskId: argTaskId,
      title: argTitle,
      fallbackTarget,
    }
  }

  const result = kivioMcpResult(tool) ?? record(tool.structured_content ?? tool.structuredContent)
  if (intentAction === 'manage' && Array.isArray(result.tasks) && !result.created && !result.updated && !result.deleted && !result.run) {
    return null
  }
  if (effectiveStatus === 'error' || Boolean(nonempty(result.error)) || kivioMcpResultFailed(tool)) {
    return {
      resource: 'schedule',
      action: intentAction,
      phase: 'failed',
      taskId: argTaskId,
      title: argTitle,
      fallbackTarget,
      error: extractToolErrorText(tool, result),
    }
  }

  if (intentAction === 'create' || intentAction === 'manage') {
    const created = record(result.created)
    const createdId = nonempty(created.id)
    if (createdId) {
      const title = nonempty(created.name) ?? argTitle
      return {
        resource: 'schedule',
        action: 'create',
        phase: 'confirmed',
        taskId: createdId,
        title,
        nextRunAt: nonempty(created.nextRunAt),
      }
    }
  }

  if (intentAction === 'update' || intentAction === 'pause' || intentAction === 'resume' || intentAction === 'manage') {
    const updated = record(result.updated)
    const updatedId = nonempty(updated.id)
    if (updatedId) {
      let confirmedAction: 'pause' | 'resume' | 'update' = 'update'
      if (updated.enabled === false && (result.previousEnabled === true || args.enabled === false || intentAction === 'pause')) {
        confirmedAction = 'pause'
      } else if (
        updated.enabled === true && (
          result.previousEnabled === false
          || (result.previousEnabled === undefined && intentAction === 'resume')
        )
      ) {
        confirmedAction = 'resume'
      }
      const title = nonempty(updated.name) ?? argTitle
      return {
        resource: 'schedule',
        action: confirmedAction,
        phase: 'confirmed',
        taskId: updatedId,
        title,
        nextRunAt: confirmedAction === 'pause' ? undefined : nonempty(updated.nextRunAt),
      }
    }
  }

  if (intentAction === 'delete' || intentAction === 'manage') {
    const deletedObj = record(result.deleted)
    const deletedId = nonempty(result.deleted) ?? nonempty(deletedObj.id)
    if (deletedId || result.deleted === true) {
      const taskId = deletedId ?? argTaskId
      const title = nonempty(result.taskName) ?? nonempty(deletedObj.name) ?? argTitle
      return {
        resource: 'schedule',
        action: 'delete',
        phase: 'confirmed',
        taskId,
        title,
        fallbackTarget: !title ? taskId : undefined,
      }
    }
  }

  if (intentAction === 'run_now' || intentAction === 'manage') {
    const runObj = record(result.run)
    const runTaskId = nonempty(runObj.taskId) ?? nonempty(runObj.task_id)
    if (runTaskId) {
      const runStatus = nonempty(runObj.status)
      const runError = nonempty(runObj.error)
      const title = nonempty(result.taskName) ?? nonempty(runObj.taskName) ?? argTitle
      const fallback = !title ? runTaskId : undefined
      if (runStatus === 'failed') {
        return {
          resource: 'schedule',
          action: 'run_now',
          phase: 'failed',
          taskId: runTaskId,
          runId: nonempty(runObj.id),
          runStatus,
          title,
          fallbackTarget: fallback,
          error: runError,
        }
      }
      if (runStatus === 'cancelled' || runStatus === 'skipped' || runStatus === 'interrupted') {
        return {
          resource: 'schedule',
          action: 'run_now',
          phase: 'cancelled',
          taskId: runTaskId,
          runId: nonempty(runObj.id),
          runStatus,
          title,
          fallbackTarget: fallback,
          error: runError,
        }
      }
      return {
        resource: 'schedule',
        action: 'run_now',
        phase: 'confirmed',
        taskId: runTaskId,
        runId: nonempty(runObj.id),
        runStatus,
        title,
        fallbackTarget: fallback,
      }
    }
  }

  return {
    resource: 'schedule',
    action: intentAction,
    phase: 'unconfirmed',
    taskId: argTaskId,
    title: argTitle,
    fallbackTarget,
  }
}

const receiptCache = new WeakMap<ToolCallRecord, {
  rawName: string
  source: unknown
  serverId: unknown
  serverName: unknown
  status: unknown
  rawArgs: unknown
  rawResult: unknown
  rawStructured: unknown
  error: unknown
  value: McpActionReceiptData | null
}>()

export function mcpActionReceipt(tool: ToolCallRecord): McpActionReceiptData | null {
  const rawName = tool.tool_name || tool.toolName || tool.name || ''
  const serverId = tool.server_id ?? tool.serverId
  const serverName = tool.server_name ?? tool.serverName
  const rawArgs = tool.arguments ?? tool.args ?? tool.input
  const rawResult = tool.result_preview ?? tool.resultPreview ?? tool.result ?? tool.output
  const rawStructured = tool.structured_content ?? tool.structuredContent
  const cached = receiptCache.get(tool)
  if (
    cached
    && cached.rawName === rawName
    && cached.source === tool.source
    && cached.serverId === serverId
    && cached.serverName === serverName
    && cached.status === tool.status
    && cached.rawArgs === rawArgs
    && cached.rawResult === rawResult
    && cached.rawStructured === rawStructured
    && cached.error === tool.error
  ) {
    return cached.value
  }
  const value = computeMcpActionReceipt(tool, rawName)
  receiptCache.set(tool, {
    rawName,
    source: tool.source,
    serverId,
    serverName,
    status: tool.status,
    rawArgs,
    rawResult,
    rawStructured,
    error: tool.error,
    value,
  })
  return value
}

function computeMcpActionReceipt(tool: ToolCallRecord, name: string): McpActionReceiptData | null {
  const call = kivioMcpInvocation(tool)
  const nativeSchedule = tool.source === 'native' ? /^(?:native__)?schedule(?:_(\w+))?$/.exec(name) : null
  const direct = directMessageReceipt(tool, call)
  if (direct) return direct

  if (call?.name === 'kivio_schedule_webhook') {
    return resolveWebhookScheduleReceipt(tool, call)
  }
  if (call?.name === 'schedule' || nativeSchedule) {
    return resolveScheduleReceipt(tool, call, nativeSchedule)
  }

  if (call?.name === 'bot_send') {
    const botAction = nonempty(call.args.action)
    if (!botAction || botAction === 'list' || botAction === 'templates' || botAction === 'items' || botAction === 'chats') return null
    if (botAction !== 'send' && botAction !== 'reply' && botAction !== 'create') return null

    const status = normalizeToolCallStatus(tool.status)
    const silent = isSilentBotReplyArgs(call.args)
    const structured = record(tool.structured_content ?? tool.structuredContent)
    const result = kivioMcpResult(tool) ?? structured
    const createdBotObj = record(result.bot)
    const deliveryObj = record(result.delivery)
    const { embeddedAvatar, embeddedColor } = extractEmbeddedBotVisual(
      [createdBotObj, result, structured, call.args],
      false,
    )
    const replyTo = nonempty(call.args.reply_to)
    const workRequestId = nonempty(call.args.request_id) ?? nonempty(result.requestId)
    const createName = nonempty(createdBotObj.name) ?? nonempty(call.args.name)

    if (status === 'running' || status === 'pending') {
      return {
        resource: 'bot-call',
        phase: 'running',
        action: botAction,
        peerRef: botAction === 'create' ? createName : nonempty(call.args.to),
        ...(botAction === 'create' && createName ? { peerName: createName } : {}),
        ...(replyTo ? { replyTo } : {}),
        ...(workRequestId ? { requestId: workRequestId } : {}),
        subject: nonempty(call.args.subject),
        ...(embeddedAvatar ? { embeddedAvatar } : {}),
        ...(embeddedColor ? { embeddedColor } : {}),
        ...(silent ? { silent: true } : {}),
      }
    }

    if (status === 'error' || Boolean(nonempty(result.error)) || kivioMcpResultFailed(tool)) {
      return {
        resource: 'bot-call',
        phase: 'failed',
        action: botAction,
        peerRef: botAction === 'create'
          ? (nonempty(createdBotObj.id) ?? createName)
          : (nonempty(result.toBotId) ?? nonempty(call.args.to)),
        peerName: botAction === 'create' ? createName : nonempty(result.toBotName),
        ...(replyTo ? { replyTo } : {}),
        ...(workRequestId ? { requestId: workRequestId } : {}),
        subject: nonempty(call.args.subject),
        ...(embeddedAvatar ? { embeddedAvatar } : {}),
        ...(embeddedColor ? { embeddedColor } : {}),
        error: extractToolErrorText(tool, result),
        ...(silent ? { silent: true } : {}),
      }
    }

    if (status !== 'completed') return null
    if (botAction === 'create') {
      if (result.receiptKind !== 'bot_created' || !createName) return null
      const toBotId = nonempty(createdBotObj.id)
      const dispatched = result.status === 'created_and_dispatched'
      const rawPurpose = nonempty(deliveryObj.purpose) ?? nonempty(call.args.purpose) ?? 'handoff'
      const purpose: 'handoff' | 'question' | 'status' =
        rawPurpose === 'question' || rawPurpose === 'status' ? rawPurpose : 'handoff'
      const requestId = nonempty(deliveryObj.messageId) ?? nonempty(result.messageId)
      const subject = nonempty(call.args.subject)
      const targetConversationId =
        localConversationId(deliveryObj.targetConversationId)
        ?? localConversationId(deliveryObj.thread_id)
        ?? localConversationId(createdBotObj.homeConversationId)
      return {
        resource: 'bot-send',
        delivery: dispatched ? 'created_and_dispatched' : 'created',
        ...(requestId ? { requestId } : {}),
        ...(toBotId ? { toBotId } : {}),
        toBotName: createName,
        purpose,
        ...(subject ? { subject } : {}),
        ...(targetConversationId ? { targetConversationId } : {}),
        ...(embeddedAvatar ? { embeddedAvatar } : {}),
        ...(embeddedColor ? { embeddedColor } : {}),
      }
    }
    if (botAction === 'reply') {
      if (silent || result.replyKind === 'accepted' || result.replyKind === 'progress') return null
      if (!workRequestId || (result.receiptKind !== 'work_reply' && result.status !== 'saved')) return null
      const rawReplyKind = nonempty(result.replyKind) ?? nonempty(call.args.reply_kind)
      const replyKind: BotWorkReplyReceiptData['replyKind'] =
        rawReplyKind === 'completed' || rawReplyKind === 'needs_input' || rawReplyKind === 'failed'
          ? rawReplyKind
          : undefined
      const messageId = nonempty(result.messageId)
      const targetConversationId = localConversationId(result.targetConversationId)
      const targetConversationTitle = nonempty(result.targetConversationTitle)
      return {
        resource: 'bot-work-reply',
        requestId: workRequestId,
        ...(messageId ? { messageId } : {}),
        ...(replyKind ? { replyKind } : {}),
        ...(targetConversationId ? { targetConversationId } : {}),
        ...(targetConversationTitle ? { targetConversationTitle } : {}),
      }
    }
    if (botAction !== 'send') return null
    const legacyWorkReceipt = result.receiptKind === undefined
      && (result.status === 'queued' || result.status === 'deduplicated' || result.status === 'recorded_quietly')
      && Boolean(nonempty(result.toBotId))
    if (result.receiptKind !== 'work_request' && result.receiptKind !== 'item_note' && !legacyWorkReceipt) return null

    const toBotName = nonempty(result.toBotName) ?? nonempty(call.args.to)
    if (!toBotName) return null
    const rawPurpose = nonempty(result.purpose) ?? nonempty(call.args.purpose) ?? 'handoff'
    const purpose: 'handoff' | 'question' | 'status' =
      rawPurpose === 'question' || rawPurpose === 'status' ? rawPurpose : 'handoff'
    const toBotId = nonempty(result.toBotId)
    const delivery = result.status
    const requestId = nonempty(result.messageId)
    const subject = nonempty(call.args.subject)
    const targetConversationId = localConversationId(result.targetConversationId)
    return {
      resource: 'bot-send',
      ...(delivery === 'queued' || delivery === 'deduplicated' || delivery === 'recorded_quietly' ? { delivery } : {}),
      ...(requestId ? { requestId } : {}),
      ...(toBotId ? { toBotId } : {}),
      toBotName,
      purpose,
      ...(subject ? { subject } : {}),
      ...(targetConversationId ? { targetConversationId } : {}),
      ...(embeddedAvatar ? { embeddedAvatar } : {}),
      ...(embeddedColor ? { embeddedColor } : {}),
    }
  }

  if (!call || normalizeToolCallStatus(tool.status) !== 'completed') return null
  const fork = call.name === 'kivio_thread_transfer' && call.args.action === 'fork'
  if (!fork && !['kivio_thread_launch', 'create_threads'].includes(call.name)) return null
  const result = kivioMcpResult(tool)
  if (!result) return null
  if (call.name === 'create_threads') {
    if (!Array.isArray(result.threads)) return null
    const requested: unknown[] = Array.isArray(call.args.threads) ? call.args.threads : []
    const rows: ConversationReceiptRow[] = []
    for (const [position, item] of result.threads.entries()) {
      const { index: itemIndex, id, thread_id, error: issue } = record(item)
      const index = typeof itemIndex === 'number' && Number.isInteger(itemIndex) && itemIndex >= 0
        ? itemIndex : position
      const title = nonempty(record(requested[index]).title) ?? ''
      const conversationId = localConversationId(thread_id)
      const error = nonempty(issue)
      if (conversationId) rows.push({ kind: 'created', index, title, conversationId, taskId: nonempty(id), warning: error })
      else if (error) rows.push({ kind: 'failed', index, title, error })
    }
    return rows.length ? { resource: 'conversation', rows } : null
  }
  const conversationId = localConversationId(result.thread_id)
  if (!conversationId) return null
  return { resource: 'conversation', rows: [{
    kind: fork ? 'forked' : 'created',
    index: 0,
    title: nonempty(call.args.title) ?? '',
    conversationId,
    warning: nonempty(result.warning),
  }] }
}
