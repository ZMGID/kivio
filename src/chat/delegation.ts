import { createContext, useCallback, useSyncExternalStore } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { record, text } from '../api/subagents'
import { isTauriRuntime } from '../api/tauri'
import { kivioMcpInvocation, kivioMcpResult } from './kivioMcpTool'
import { mcpActionReceipt, type McpActionReceiptData } from './mcpActionReceipts'
import { normalizeToolCallStatus } from './toolStatus'
import type { ToolCallRecord } from './types'
import type { SharedSubagentMember } from './SharedSubagentGroup'

export const OpenDelegatedConversation = createContext<((id: string, focusMessageId?: string) => void) | undefined>(undefined)

const statuses = {
  queued: ['已排队', 'Queued'],
  steering: ['进行中', 'Running'],
  waiting_for_children: ['等待子任务', 'Waiting for subtasks'],
  running: ['进行中', 'Running'],
  completed: ['已完成', 'Completed'],
  failed: ['失败', 'Failed'],
  cancelled: ['已取消', 'Cancelled'],
  interrupted: ['已中断', 'Interrupted'],
}
type Status = keyof typeof statuses
const peerStatuses = {
  awaiting_approval: ['等待远端确认', 'Awaiting approval in linked environment'],
  submitted: ['已提交到远端', 'Submitted to linked environment'],
  declined: ['远端已拒绝', 'Declined in linked environment'],
}
type PeerStatus = keyof typeof peerStatuses

function isStatus(value: unknown): value is Status {
  return typeof value === 'string' && Object.hasOwn(statuses, value)
}

function isPeerStatus(value: unknown): value is PeerStatus {
  return typeof value === 'string' && Object.hasOwn(peerStatuses, value)
}

export function isDelegationPending(status: Status): boolean {
  return status === 'queued' || status === 'steering' || status === 'running' || status === 'waiting_for_children'
}

type TaskIdentity = { taskId: string; threadId: string }
type Receipt = TaskIdentity & {
  title: string
  runtime: string
  error?: string
} & ({ remote: true; status: Status | PeerStatus } | { remote: false; status: Status })
type PeerReceipt = Extract<Receipt, { remote: true }>

export function delegationReceipt(tool: ToolCallRecord): Receipt | null {
  const toolStatus = normalizeToolCallStatus(tool.status)
  if (toolStatus !== 'running' && toolStatus !== 'completed') return null
  const call = kivioMcpInvocation(tool)
  if (call?.name !== 'delegate_task') return null
  const result = kivioMcpResult(tool)
  if (!result) return null
  const { id: taskId, thread_id: threadId, status } = result
  if (typeof taskId !== 'string' || !taskId || typeof threadId !== 'string' || !threadId) return null
  const receipt = {
    taskId,
    threadId,
    title: typeof call.args.title === 'string' ? call.args.title
      : text(call.args.task).slice(0, 120),
    runtime: text(record(call.args.target).agent) || text(call.args.agent),
    error: text(result.error) || undefined,
  }
  if (threadId.startsWith('peer:')) return isPeerStatus(status) || isStatus(status) ? { ...receipt, remote: true, status } : null
  return isStatus(status) ? { ...receipt, remote: false, status } : null
}

type DelegationTurn = {
  status: Status
  result: string | null
  error: string | null
  startedAt: number | null
  finishedAt: number | null
}

export type DelegationChild = TaskIdentity & DelegationTurn & {
  currentTaskId?: string
  originalTurn?: DelegationTurn
  parentMessageId: string | null
  title: string
  runtime: string | null
  model: string | null
  waitingForInput: boolean
  activity: string | null
  createdAt: number
}

type DelegationProjection = {
  children: readonly DelegationChild[]
  parent: { threadId: string; title: string; agentId?: string | null; agentName?: string | null } | null
}

const empty: DelegationProjection = { children: [], parent: null }
type Subscription = {
  snapshot: DelegationProjection
  fingerprint: string
  listeners: Set<() => void>
  refresh: () => void
  dispose: () => void
}
const subscriptions = new Map<string, Subscription>()
const pendingStops = new Map<string, Promise<void>>()
let projectionEvents: Promise<UnlistenFn | undefined> | undefined

export async function watchPendingDelegationParents(notify: (parents: string[]) => void) {
  if (!isTauriRuntime()) return () => {}
  let receivedEvent = false
  const unlisten = await listen<string[]>('chat-delegation-changed', ({ payload }) => {
    if (!Array.isArray(payload)) return
    receivedEvent = true
    notify(payload)
  })
  void invoke<string[]>('chat_get_pending_delegation_parents').then(parents => {
    if (!receivedEvent && Array.isArray(parents)) notify(parents)
  }).catch(() => {})
  return unlisten
}

function listenForProjectionChanges() {
  if (projectionEvents) return projectionEvents
  const events = listen('chat-delegation-changed', () => {
    if (projectionEvents !== events) return
    subscriptions.forEach(entry => entry.refresh())
  }).catch(() => {
    if (projectionEvents === events) projectionEvents = undefined
    return undefined
  })
  projectionEvents = events
  return events
}

function subscribe(conversationId: string, listener: () => void) {
  let subscription = subscriptions.get(conversationId)
  if (!subscription) {
    let timer: ReturnType<typeof setTimeout> | undefined
    let loading = false
    let refreshRequested = false
    const update = async () => {
      clearTimeout(timer)
      if (loading || document.hidden || subscriptions.get(conversationId) !== entry) return
      loading = true
      try {
        const projection = await invoke<DelegationProjection>('chat_get_delegation_projection', { conversationId })
        if (subscriptions.get(conversationId) !== entry || !projection) return
        const fingerprint = JSON.stringify(projection)
        if (fingerprint !== entry.fingerprint) {
          entry.snapshot = projection
          entry.fingerprint = fingerprint
          entry.listeners.forEach(notify => notify())
        }
      } catch {
        // Keep the last queue snapshot through transient desktop IPC errors.
      } finally {
        loading = false
        const refresh = refreshRequested
        refreshRequested = false
        if (entry.listeners.size && !document.hidden && subscriptions.get(conversationId) === entry) {
          if (refresh) timer = setTimeout(update, 0)
          else if (entry.snapshot.children.some(child => isDelegationPending(child.status))) timer = setTimeout(update, 500)
        }
      }
    }
    const onVisibility = () => { if (document.hidden) clearTimeout(timer); else entry.refresh() }
    const entry: Subscription = {
      snapshot: empty,
      fingerprint: JSON.stringify(empty),
      listeners: new Set(),
      refresh: () => { if (loading) refreshRequested = true; else void update() },
      dispose: () => { clearTimeout(timer); document.removeEventListener('visibilitychange', onVisibility) },
    }
    document.addEventListener('visibilitychange', onVisibility)
    subscriptions.set(conversationId, entry)
    subscription = entry
    // Register before reading so a child created during initial load cannot be missed.
    void listenForProjectionChanges().then(() => {
      if (entry.listeners.size) entry.refresh()
    })
  }
  const entry = subscription
  entry.listeners.add(listener)
  return () => {
    entry.listeners.delete(listener)
    queueMicrotask(() => {
      if (entry.listeners.size || subscriptions.get(conversationId) !== entry) return
      entry.dispose()
      subscriptions.delete(conversationId)
      if (!subscriptions.size && projectionEvents) {
        const events = projectionEvents
        projectionEvents = undefined
        void events.then(unlisten => unlisten?.()).catch(() => {})
      }
    })
  }
}

export function useDelegationProjection(conversationId: string | null, active = true): DelegationProjection {
  const id = active ? conversationId : null
  const listen = useCallback((listener: () => void) => id ? subscribe(id, listener) : () => {}, [id])
  const snapshot = useCallback(() => id ? subscriptions.get(id)?.snapshot ?? empty : empty, [id])
  return useSyncExternalStore(listen, snapshot, () => empty)
}

export function cancelDelegatedTask(conversationId: string, taskId: string): Promise<void> {
  const key = JSON.stringify([conversationId, taskId])
  const pending = pendingStops.get(key)
  if (pending) return pending
  const request = Promise.resolve().then(async () => {
    await invoke('chat_cancel_delegated_task', { conversationId, taskId })
    subscriptions.get(conversationId)?.refresh()
  }).finally(() => { pendingStops.delete(key) })
  pendingStops.set(key, request)
  return request
}

export function delegationStatusLabel(status: Status, zh: boolean, awaitingInput: boolean, remote: boolean): string {
  if (awaitingInput) return zh ? '等待确认' : 'Awaiting input'
  if (remote && isDelegationPending(status)) return zh ? '已提交到远端' : 'Submitted to linked environment'
  return statuses[status][zh ? 0 : 1]
}

export function asSubagentMember(child: DelegationChild, openConversation?: (id: string) => void, zh = false): SharedSubagentMember {
  const state = child.status === 'queued' ? 'queued'
    : isDelegationPending(child.status) ? 'running'
      : child.status === 'completed' || child.status === 'failed' ? child.status : 'cancelled'
  return {
    id: child.taskId,
    name: child.title,
    provider: child.runtime ?? undefined,
    state,
    statusLabel: child.waitingForInput || child.status === 'waiting_for_children' || child.status === 'interrupted'
      ? delegationStatusLabel(child.status, zh, child.waitingForInput, false) : undefined,
    activity: child.activity ?? undefined,
    result: child.result ?? undefined,
    error: child.error ?? undefined,
    model: child.model ?? undefined,
    startedAt: child.startedAt ?? undefined,
    completedAt: child.finishedAt ?? undefined,
    onOpen: openConversation ? () => openConversation(child.threadId) : undefined,
  }
}

export const DelegationProjectionContext = createContext<DelegationProjection>(empty)

function normalizeEpochMs(value: number | undefined): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value <= 0) return null
  return value < 1e12 ? value * 1000 : value
}

function toolResultHaystack(tool: ToolCallRecord): string {
  const parts: string[] = []
  if (typeof tool.result_preview === 'string') parts.push(tool.result_preview)
  if (typeof tool.result === 'string') parts.push(tool.result)
  const structured = tool.structured_content ?? tool.structuredContent
  if (structured !== undefined && structured !== null) {
    try {
      parts.push(JSON.stringify(structured))
    } catch {
      // Ignore non-serializable tool payloads.
    }
  }
  return parts.join('\n')
}

function toolArgsHaystack(tool: ToolCallRecord): string {
  if (typeof tool.arguments === 'string') return tool.arguments
  if (tool.input !== undefined && tool.input !== null) {
    try {
      return JSON.stringify(tool.input)
    } catch {
      return ''
    }
  }
  return ''
}

function isToolSearchCall(tool: ToolCallRecord): boolean {
  const name = kivioMcpInvocation(tool)?.name ?? tool.name
  return Boolean(name && (name === 'tool_search' || name.endsWith('__tool_search')))
}

function isStatusCheckOnlyArgs(args: string): boolean {
  return /\b(task_status|kivio_thread_wait|kivio_thread_read)\b/.test(args)
    && !/\b(delegate_task|create_threads)\b/.test(args)
}

/** Locate the wrapper tool (e.g. PTC `run_code`) that dispatched delegated children when no direct
 * `delegate_task` / `create_threads` tool call matched. Never hides the host tool itself. */
function findHostDelegationTool(owned: readonly DelegationChild[], tools: readonly ToolCallRecord[]): ToolCallRecord | undefined {
  if (!owned.length || !tools.length) return undefined
  const identities = owned.flatMap(child => [child.taskId, child.threadId]).filter(Boolean)
  if (identities.length) {
    const byReceipt = tools.find(tool => {
      if (isStatusCheckOnlyArgs(toolArgsHaystack(tool))) return false
      const result = toolResultHaystack(tool)
      return Boolean(result) && identities.some(id => result.includes(id))
    })
    if (byReceipt) return byReceipt
  }
  const byDispatchArgs = tools.find(tool => {
    if (isToolSearchCall(tool)) return false
    const args = toolArgsHaystack(tool)
    return /\b(delegate_task|create_threads)\b/.test(args)
  })
  if (byDispatchArgs) return byDispatchArgs

  const createdTimes = owned.map(child => normalizeEpochMs(child.createdAt)).filter((n): n is number => n !== null)
  if (!createdTimes.length) return undefined
  const earliest = Math.min(...createdTimes)
  const covering = tools.find(tool => {
    const start = normalizeEpochMs(tool.startedAt ?? tool.started_at)
    if (start === null || start > earliest) return false
    const end = normalizeEpochMs(tool.completedAt ?? tool.completed_at)
    return end === null || end >= earliest
  })
  if (covering) return covering
  return [...tools].reverse().find(tool => {
    const start = normalizeEpochMs(tool.startedAt ?? tool.started_at)
    return start !== null && start <= earliest
  })
}

export function delegationForMessage(children: readonly DelegationChild[], messageId: string, tools: readonly ToolCallRecord[], live: boolean) {
  const localTasks = new Map<string, string>()
  const batchReceipts = new Map<ToolCallRecord, Extract<McpActionReceiptData, { resource: 'conversation' }>>()
  const remote = new Map<string, PeerReceipt>()
  const calls = tools.flatMap(tool => {
    const receipt = delegationReceipt(tool)
    if (receipt) {
      if (receipt.remote) remote.set(receipt.taskId, receipt)
      else localTasks.set(receipt.taskId, receipt.threadId)
      return [{ tool, receipt }]
    }
    if (!children.length) return []
    const batch = mcpActionReceipt(tool)
    if (batch?.resource === 'conversation' && batch.rows.some(row => row.kind === 'created' && row.taskId)) {
      batchReceipts.set(tool, batch)
      for (const row of batch.rows) {
        if (row.kind === 'created' && row.taskId) localTasks.set(row.taskId, row.conversationId)
      }
    }
    return []
  })
  const owned = children.filter(child => child.parentMessageId === messageId
    || (child.parentMessageId === null && localTasks.get(child.taskId) === child.threadId))
  const ownedTasks = new Map(owned.map(child => [child.taskId, child.threadId]))
  const matchedCalls = calls.filter(({ receipt }) => receipt.remote || ownedTasks.get(receipt.taskId) === receipt.threadId)
  const represented = new Set(matchedCalls.map(({ tool }) => tool))
  const remainingReceipts = new Map<ToolCallRecord, McpActionReceiptData>()
  for (const [tool, batch] of batchReceipts) {
    const rows = batch.rows.filter(row => row.kind !== 'created' || !row.taskId
      || ownedTasks.get(row.taskId) !== row.conversationId)
    if (!rows.length) represented.add(tool)
    else if (rows.length < batch.rows.length) remainingReceipts.set(tool, { ...batch, rows })
  }
  if (live && owned.length) {
    // A queue update can arrive before the CLI receipt. Only replace an unambiguous
    // pending dispatch in this reply. Completed calls reconcile by task ID above.
    const titles = tools.flatMap(tool => {
      const call = kivioMcpInvocation(tool)
      if (call?.name !== 'delegate_task') return []
      const title = text(call.args.title).trim() || 'Delegated task'
      return [{ tool, title, args: call.args }]
    })
    for (const { tool, title, args } of titles) {
      if (tool.requires_confirmation || tool.requiresConfirmation) continue
      const status = normalizeToolCallStatus(tool.status)
      if (status !== 'pending' && status !== 'running') continue
      const target = record(args.target)
      if (args.environment_id || target.environment_id || kivioMcpResult(tool)) continue
      if (titles.filter(call => call.title === title).length !== 1) continue
      const matches = owned.filter(child => child.title === title && !localTasks.has(child.taskId))
      const agent = text(target.agent) || text(args.agent)
      if (matches.length === 1 && (!agent || matches[0].runtime === agent)) represented.add(tool)
    }
  }
  const hostAnchorTool = represented.size === 0 && remainingReceipts.size === 0 && owned.length > 0
    ? findHostDelegationTool(owned, tools)
    : undefined
  return { owned, remote: [...remote.values()], represented, remainingReceipts, hostAnchorTool }
}

export function asRemoteSubagentMember(receipt: PeerReceipt, zh: boolean): SharedSubagentMember {
  const status = receipt.status
  return {
    id: receipt.taskId,
    name: receipt.title || (zh ? '远端子代理' : 'Remote subagent'),
    provider: receipt.runtime,
    state: status === 'completed' || status === 'failed' ? status
      : status === 'cancelled' || status === 'interrupted' || status === 'declined' ? 'cancelled'
        : status === 'awaiting_approval' ? 'queued' : 'unknown',
    statusLabel: isPeerStatus(status) ? peerStatuses[status][zh ? 0 : 1]
      : delegationStatusLabel(status, zh, false, true),
    error: receipt.error,
  }
}
