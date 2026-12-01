import type { ChatRetryStatusPayload } from '../generated/chatProtocol'
import { record } from '../api/subagents'

export interface ConversationStreamSnapshot {
  runId: string | null
  /** 当前流对应的持久化 assistant 消息 id。恢复运行时用于避免历史草稿和实时预览双渲染。 */
  messageId: string | null
  streaming: boolean
  /** Local cancellation is visible immediately, before the backend terminal. */
  streamOutcome?: 'cancelled'
  content: string
  reasoning: string
  reasoningStreaming: boolean
  toolCalls: import('./types').ToolCallRecord[]
  segments: import('./types').ChatMessageSegment[]
  startedAt: number | null
  reasoningStartedAt: number | null
  reasoningDurationMs: number | null
  reasoningStartedAtBySegmentId: Record<string, number>
  reasoningDurationMsBySegmentId: Record<string, number>
  /** 流状态行上的瞬态一行字（上游重试等，status_note_updated 事件）。正文一恢复流动就清。 */
  statusNote: string | null
  retryStatus: ChatRetryStatusPayload | null
  cliConnectingAgent?: string
}

/** Bind a display snapshot to its first identified run. Events from an older
 * run may arrive after a new turn starts; they must not mutate this preview. */
export function acceptStreamRun(
  snapshot: ConversationStreamSnapshot,
  incomingRunId: string | null | undefined,
): boolean {
  if (!incomingRunId) return true
  if (snapshot.runId && snapshot.runId !== incomingRunId) return false
  snapshot.runId = incomingRunId
  return true
}

export function isTerminalSubagentStatus(status: unknown): boolean {
  return status === 'completed' || status === 'failed' || status === 'aborted' || status === 'cancelled'
}

export function mergeSubagentEntry(previous: unknown, next: unknown): Record<string, unknown> {
  const before = record(previous)
  const after = record(next)
  const oldGeneration = typeof before.generation === 'number' ? before.generation : null
  const newGeneration = typeof after.generation === 'number' ? after.generation : null
  if (oldGeneration !== null && newGeneration !== null && newGeneration < oldGeneration) return before
  if (oldGeneration !== null && newGeneration !== null && newGeneration > oldGeneration) return after
  if (before.runId && after.runId && before.runId !== after.runId) return before
  if (isTerminalSubagentStatus(before.status)
    || (before.status === 'running' && (after.status === 'pending' || after.status === 'queued'))) return before
  return { ...before, ...after }
}

function mergeSubagentEntries(previous: unknown, next: unknown): Record<string, unknown> {
  const merged = { ...record(previous) }
  for (const [id, value] of Object.entries(record(next))) {
    merged[id] = mergeSubagentEntry(merged[id], value)
  }
  return merged
}

/** 后到的 tool record 覆盖已有的，但**不许用「没有」覆盖「有」**（目前只针对
 *  `structured_content`：那是各类专属卡片的载荷）。
 *
 *  踩过的坑：问用户答完之后，claude 回的 `tool_result` 会再发一条不带 `structured_content`
 *  的 tool 更新，直接展开就把那张卡的 `askUser` 载荷（问题 + 用户选的答案）抹了 ——
 *  消息流里只剩一行几乎看不见的灰字，看着像「答完什么都没留下」。 */
export function mergeToolRecord(
  previous: import('./types').ToolCallRecord,
  next: import('./types').ToolCallRecord,
): import('./types').ToolCallRecord {
  const merged = { ...previous, ...next }
  if ('result_preview' in next || 'resultPreview' in next) {
    merged.result_preview = merged.resultPreview = next.result_preview ?? next.resultPreview
    if (!next.deferredToolResult) delete merged.deferredToolResult
  }
  const previousStructured = previous.structured_content ?? previous.structuredContent
  const nextStructured = next.structured_content ?? next.structuredContent
  let structured = nextStructured ?? previousStructured
  if (previousStructured && typeof previousStructured === 'object' && !Array.isArray(previousStructured)
    && 'subagentProgressByTask' in previousStructured
    && nextStructured && typeof nextStructured === 'object' && !Array.isArray(nextStructured)) {
    structured = {
      ...nextStructured,
      subagentProgressByTask: mergeSubagentEntries(
        previousStructured.subagentProgressByTask,
        'subagentProgressByTask' in nextStructured ? nextStructured.subagentProgressByTask : undefined,
      ),
    }
  }
  if (structured !== undefined) {
    merged.structured_content = structured
    merged.structuredContent = structured
  }
  return merged
}

export function createEmptyStreamSnapshot(): ConversationStreamSnapshot {
  return {
    runId: null,
    messageId: null,
    streaming: true,
    content: '',
    reasoning: '',
    reasoningStreaming: false,
    toolCalls: [],
    segments: [],
    startedAt: Date.now(),
    reasoningStartedAt: null,
    reasoningDurationMs: null,
    reasoningStartedAtBySegmentId: {},
    reasoningDurationMsBySegmentId: {},
    statusNote: null,
    retryStatus: null,
  }
}
