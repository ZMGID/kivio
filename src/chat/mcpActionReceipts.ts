import { parsedRecord, record } from '../api/subagents'
import type { I18n } from '../components/i18n'
import { kivioMcpInvocation, kivioMcpResult, kivioMcpResultFailed } from './kivioMcpTool'
import { normalizeToolCallStatus } from './toolStatus'
import type { ToolCallRecord, ToolCallStatus } from './types'

type ConversationReceiptRow = {
  index: number
  title: string
} & (
  | { kind: 'created'; conversationId: string; taskId?: string; warning?: string }
  | { kind: 'forked'; conversationId: string; warning?: string }
  | { kind: 'failed'; error: string }
)

export type ScheduleCall = {
  resource: 'schedule-call'
  action: keyof typeof scheduleLabels
  status: ToolCallStatus
  target: string
}

export type McpActionReceiptData =
  | { resource: 'conversation'; rows: ConversationReceiptRow[] }
  | { resource: 'schedule'; action: 'create' | 'update' | 'run_now'; taskId?: string; title?: string; nextRunAt?: string }
  | { resource: 'bot-send'; toBotId?: string; toBotName: string; purpose: 'handoff' | 'question' | 'status'; subject?: string; targetConversationId?: string }
  | ScheduleCall

const scheduleLabels = {
  manage: ['chatToolScheduleManage', 'chatToolScheduleManaging'],
  create: ['chatToolScheduleCreate', 'chatToolScheduling'],
  list: ['chatToolScheduleList', 'chatToolScheduleListing'],
  update: ['chatToolScheduleUpdate', 'chatToolScheduleUpdating'],
  delete: ['chatToolScheduleDelete', 'chatToolScheduleDeleting'],
  run_now: ['chatToolScheduleRun', 'chatToolScheduleRequestingRun'],
} as const

export function scheduleCallLabel(t: I18n, call: ScheduleCall) {
  const [label, active] = scheduleLabels[call.action]
  if (call.status === 'running') return t[active]
  const status = {
    pending: t.chatSchedulesQueued,
    skipped: t.chatSchedulesSkipped,
    cancelled: t.toolCardCancelled,
    error: t.chatSchedulesFailed,
    completed: t.chatToolCallCompleted,
    success: t.chatToolCallCompleted,
  }
  return `${t[label]} · ${status[call.status]}`
}

function nonempty(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value : undefined
}

function localConversationId(value: unknown): string | undefined {
  const id = nonempty(value)
  return id && !id.startsWith('peer:') ? id : undefined
}

export function mcpActionReceipt(tool: ToolCallRecord): McpActionReceiptData | null {
  const call = kivioMcpInvocation(tool)
  const name = tool.tool_name || tool.toolName || tool.name || ''
  const nativeSchedule = tool.source === 'native' ? /^(?:native__)?schedule(?:_(\w+))?$/.exec(name) : null
  if (call?.name === 'schedule' || nativeSchedule) {
    const args = call?.args ?? parsedRecord(tool.arguments ?? tool.args ?? tool.input)
    const action = nativeSchedule?.[1] ?? args.action ?? (call?.name === 'schedule' ? 'manage' : undefined)
    if (typeof action !== 'string' || !Object.hasOwn(scheduleLabels, action)) return null
    const status = normalizeToolCallStatus(tool.status)
    const activity: ScheduleCall = {
      resource: 'schedule-call',
      action: action as ScheduleCall['action'],
      status: status === 'running' || status === 'completed' ? call?.nestedStatus ?? status : status,
      target: nonempty(args.name) ?? nonempty(args.id) ?? '',
    }
    // Code Mode lets the script replace the result. Only the nested status belongs to the scheduled task call.
    if (activity.status !== 'completed' || call?.nestedStatus) return activity
    const result = kivioMcpResult(tool) ?? (nativeSchedule ? record(tool.structured_content ?? tool.structuredContent) : {})
    if (result.error || kivioMcpResultFailed(tool)) return { ...activity, status: 'error' }
    for (const confirmed of ['create', 'update'] as const) {
      if (action !== confirmed && action !== 'manage') continue
      const task = record(confirmed === 'create' ? result.created : result.updated)
      const taskId = nonempty(task.id)
      if (taskId) {
        return { resource: 'schedule', action: confirmed, taskId, title: nonempty(task.name) ?? nonempty(args.name), nextRunAt: nonempty(task.nextRunAt) }
      }
    }
    const runTaskId = nonempty(record(result.run).taskId)
    if ((action === 'run_now' || action === 'manage') && runTaskId) {
      return { resource: 'schedule', action: 'run_now', taskId: runTaskId }
    }
    return activity
  }
  if (!call || normalizeToolCallStatus(tool.status) !== 'completed') return null
  if (call.name === 'bot_send' && call.args.action === 'send') {
    if (kivioMcpResultFailed(tool)) return null
    const result = kivioMcpResult(tool) ?? record(tool.structured_content ?? tool.structuredContent)
    const toBotName = nonempty(result.toBotName) ?? nonempty(call.args.to)
    if (!toBotName) return null
    const rawPurpose = nonempty(result.purpose) ?? nonempty(call.args.purpose) ?? 'handoff'
    const purpose: 'handoff' | 'question' | 'status' =
      rawPurpose === 'question' || rawPurpose === 'status' ? rawPurpose : 'handoff'
    const toBotId = nonempty(result.toBotId)
    return {
      resource: 'bot-send',
      ...(toBotId ? { toBotId } : {}),
      toBotName,
      purpose,
      subject: nonempty(call.args.subject),
      targetConversationId: localConversationId(result.targetConversationId),
    }
  }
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
