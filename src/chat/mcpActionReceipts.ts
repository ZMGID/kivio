import { record } from '../api/subagents'
import { kivioMcpInvocation, kivioMcpResult } from './kivioMcpTool'
import { normalizeToolCallStatus } from './toolStatus'
import type { ToolCallRecord } from './types'

type ConversationReceiptRow = {
  index: number
  title: string
} & (
  | { kind: 'created'; conversationId: string; taskId?: string; warning?: string }
  | { kind: 'forked'; conversationId: string; warning?: string }
  | { kind: 'failed'; error: string }
)

export type McpActionReceiptData =
  | { resource: 'conversation'; rows: ConversationReceiptRow[] }
  | { resource: 'schedule'; action: 'create' | 'update' | 'run_now'; title?: string; nextRunAt?: string }

function nonempty(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value : undefined
}

function localConversationId(value: unknown): string | undefined {
  const id = nonempty(value)
  return id && !id.startsWith('peer:') ? id : undefined
}

export function mcpActionReceipt(tool: ToolCallRecord): McpActionReceiptData | null {
  if (normalizeToolCallStatus(tool.status) !== 'completed') return null
  const call = kivioMcpInvocation(tool)
  if (!call) return null
  const fork = call.name === 'kivio_thread_transfer' && call.args.action === 'fork'
  if (!fork && !['kivio_thread_launch', 'create_threads', 'schedule'].includes(call.name)) return null
  const result = kivioMcpResult(tool)
  if (!result) return null
  if (call.name === 'schedule') {
    const action = call.args.action
    if (action === 'create' || action === 'update') {
      const task = record(action === 'create' ? result.created : result.updated)
      if (!nonempty(task.id)) return null
      return { resource: 'schedule', action, title: nonempty(task.name), nextRunAt: nonempty(task.nextRunAt) }
    }
    if (action === 'run_now' && nonempty(record(result.run).taskId)) {
      return { resource: 'schedule', action }
    }
    return null
  }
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
