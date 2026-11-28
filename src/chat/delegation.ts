import { createContext, useCallback, useSyncExternalStore } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { kivioMcpInvocation, kivioMcpResult } from './kivioMcpTool'
import { normalizeToolCallStatus } from './toolStatus'
import type { ToolCallRecord } from './types'
import type { SharedSubagentMember } from './SharedSubagentGroup'

export const OpenDelegatedConversation = createContext<((id: string) => void) | undefined>(undefined)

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

function isStatus(value: unknown): value is Status {
  return typeof value === 'string' && Object.hasOwn(statuses, value)
}

export function isDelegationPending(status: Status): boolean {
  return status === 'queued' || status === 'steering' || status === 'running' || status === 'waiting_for_children'
}

type TaskIdentity = { taskId: string; threadId: string }
type Receipt = TaskIdentity & {
  status: Status
  title: string
  runtime: string
  remote: boolean
  error?: string
}

export function delegationReceipt(tool: ToolCallRecord): Receipt | null {
  if (normalizeToolCallStatus(tool.status) !== 'completed') return null
  const call = kivioMcpInvocation(tool)
  if (call?.name !== 'delegate_task') return null
  const result = kivioMcpResult(tool)
  if (!result || typeof result.id !== 'string' || !result.id || typeof result.thread_id !== 'string'
    || !result.thread_id || !isStatus(result.status)) return null
  return {
    taskId: result.id,
    threadId: result.thread_id,
    status: result.status,
    remote: result.thread_id.startsWith('peer:'),
    title: typeof call.args.title === 'string' ? call.args.title
      : typeof call.args.task === 'string' ? call.args.task.slice(0, 120) : '',
    runtime: typeof call.args.agent === 'string' ? call.args.agent : '',
    error: typeof result.error === 'string' ? result.error : undefined,
  }
}

export type DelegationChild = TaskIdentity & {
  parentMessageId: string | null
  title: string
  runtime: string | null
  model: string | null
  status: Status
  waitingForInput: boolean
  activity: string | null
  result: string | null
  error: string | null
  createdAt: number
  startedAt: number | null
  finishedAt: number | null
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
        if (entry.listeners.size && !document.hidden && subscriptions.get(conversationId) === entry) {
          const delay = refreshRequested ? 0 : entry.snapshot.children.some(child => isDelegationPending(child.status)) ? 500 : 2000
          refreshRequested = false
          timer = setTimeout(update, delay)
        }
      }
    }
    const onVisibility = () => { if (document.hidden) clearTimeout(timer); else void update() }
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
  }
  const entry = subscription
  entry.listeners.add(listener)
  if (entry.listeners.size === 1) entry.refresh()
  return () => {
    entry.listeners.delete(listener)
    queueMicrotask(() => {
      if (entry.listeners.size || subscriptions.get(conversationId) !== entry) return
      entry.dispose()
      subscriptions.delete(conversationId)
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

export function delegationForMessage(children: readonly DelegationChild[], messageId: string, tools: readonly ToolCallRecord[]) {
  const calls = tools.flatMap(tool => {
    const receipt = delegationReceipt(tool)
    return receipt ? [{ tool, receipt }] : []
  })
  const owned = children.filter(child => child.parentMessageId === messageId
    || (child.parentMessageId === null && calls.some(({ receipt }) => receipt.taskId === child.taskId && receipt.threadId === child.threadId)))
  const remote = new Map(calls.filter(({ receipt }) => receipt.remote)
    .map(({ receipt }) => [receipt.taskId, receipt]))
  const represented = new Set(calls.filter(({ receipt }) => remote.has(receipt.taskId)
    || owned.some(child => child.taskId === receipt.taskId && child.threadId === receipt.threadId))
    .map(({ tool }) => tool))
  return { owned, remote: [...remote.values()], represented }
}

export function asRemoteSubagentMember(receipt: Receipt, zh: boolean): SharedSubagentMember {
  const terminal = !isDelegationPending(receipt.status)
  return {
    id: receipt.taskId,
    name: receipt.title || (zh ? '远端子代理' : 'Remote subagent'),
    provider: receipt.runtime,
    state: !terminal ? 'unknown'
      : receipt.status === 'completed' || receipt.status === 'failed' ? receipt.status : 'cancelled',
    statusLabel: delegationStatusLabel(receipt.status, zh, false, true),
    error: receipt.error,
  }
}
