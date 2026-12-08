import type {
  ChatStreamPayload,
  ChatSubagentPayload,
  ChatToolProgressPayload,
  ChatUserPromptPayload,
} from '../api/tauri'
import { mergeSubagentEntry, mergeToolRecord, type ConversationStreamSnapshot } from './conversationRuns'
import { record } from '../api/subagents'
import { canonicalToolName, compareTimelineSegments, isSubagentTimelineSegment, segmentStepNumber, segmentToolCallId } from './segments'
import { normalizeToolCallStatus } from './toolStatus'
import type { ChatMessage, ChatMessageSegment, ToolCallRecord } from './types'

export function toolEventToRecord(payload: ChatToolProgressPayload): ToolCallRecord {
  return {
    id: payload.id || payload.toolCallId,
    toolCallId: payload.toolCallId,
    conversationId: payload.conversationId,
    runId: payload.runId,
    messageId: payload.messageId,
    name: payload.name,
    source: payload.source,
    serverId: payload.serverId ?? undefined,
    status: normalizeToolCallStatus(payload.status),
    arguments: payload.argumentsPreview,
    argumentPreview: payload.argumentsPreview,
    argumentsPreview: payload.argumentsPreview,
    resultPreview: payload.resultPreview ?? undefined,
    error: payload.error ?? undefined,
    startedAt: payload.startedAt ?? undefined,
    completedAt: payload.completedAt ?? undefined,
    durationMs: payload.durationMs ?? undefined,
    round: payload.round,
    sensitive: payload.sensitive,
    artifacts: payload.artifacts ?? [],
    traceId: payload.traceId ?? undefined,
    spanId: payload.spanId ?? undefined,
    structuredContent: payload.structuredContent,
  }
}

export function userPromptEventToRecord(payload: ChatUserPromptPayload): ToolCallRecord {
  return {
    id: payload.id || payload.toolCallId,
    toolCallId: payload.toolCallId,
    conversationId: payload.conversationId,
    runId: payload.runId,
    messageId: payload.messageId,
    name: payload.name || 'ask_user',
    source: payload.source || 'native',
    status: 'running',
    arguments: payload.prompt,
    args: payload.prompt,
    input: payload.prompt,
    sensitive: false,
    artifacts: [],
    structuredContent: payload.structuredContent ?? {
      askUser: {
        phase: 'awaiting',
        title: payload.prompt.title,
        questions: payload.prompt.questions,
        answers: {},
      },
    },
  }
}

export function streamPayloadToSegment(payload: ChatStreamPayload): ChatMessageSegment | null {
  const raw = payload.type === 'text_delta' || payload.type === 'reasoning_delta'
    ? payload.segment
    : null
  const id = raw?.id
  const kind = raw?.kind
  const phase = raw?.phase
  const order = raw?.order
  if (!id || !kind || !phase || order == null) return null

  const stepNumber = raw?.stepNumber ?? null
  const toolCallId = raw?.toolCallId ?? null
  return {
    id,
    kind,
    phase,
    order,
    step_number: stepNumber,
    stepNumber,
    round: raw?.round ?? null,
    text: raw?.text ?? null,
    tool_call_id: toolCallId,
    toolCallId,
  }
}

export function streamTextDelta(payload: ChatStreamPayload): string {
  return payload.type === 'text_delta' ? payload.delta : ''
}

export function streamReasoningDelta(payload: ChatStreamPayload): string {
  return payload.type === 'reasoning_delta' ? payload.delta : ''
}

export function isStreamTerminal(payload: ChatStreamPayload): boolean {
  return payload.type === 'run_completed'
    || payload.type === 'run_cancelled'
    || payload.type === 'run_failed'
}

export function streamTerminalReason(payload: ChatStreamPayload): 'done' | 'cancelled' | 'error' | undefined {
  if (payload.type === 'run_completed') return 'done'
  if (payload.type === 'run_cancelled') return 'cancelled'
  if (payload.type === 'run_failed') return 'error'
  return undefined
}

export function hasStreamPreview(snapshot: ConversationStreamSnapshot | null | undefined): boolean {
  return Boolean(
    snapshot
    && (snapshot.content
      || snapshot.reasoning
      || snapshot.toolCalls.length > 0
      || snapshot.segments.length > 0),
  )
}

export function upsertStreamSegment(
  segments: ChatMessageSegment[],
  incoming: ChatMessageSegment,
  delta = '',
): ChatMessageSegment[] {
  const incomingToolCallId = segmentToolCallId(incoming)
  const tail = segments.at(-1)
  let index = -1
  for (let i = segments.length - 1; i >= 0; i -= 1) {
    const segment = segments[i]
    if (
      segment.id === incoming.id ||
      (incoming.kind === 'tool' &&
        segment.kind === 'tool' &&
        Boolean(incomingToolCallId) &&
        segmentToolCallId(segment) === incomingToolCallId)
    ) {
      index = i
      break
    }
  }
  const existing = index >= 0 ? segments[index] : null
  const nextText = incoming.kind === 'tool'
    ? incoming.text ?? existing?.text ?? null
    : (() => {
        const base = existing?.text ?? incoming.text ?? ''
        const append = !existing && incoming.text && incoming.text === delta ? '' : delta
        return `${base}${append}`
      })()
  const existingStepNumber = existing ? segmentStepNumber(existing) : null
  const incomingStepNumber = segmentStepNumber(incoming)
  const nextSegment: ChatMessageSegment = {
    ...existing,
    ...incoming,
    step_number: incomingStepNumber ?? existingStepNumber ?? null,
    stepNumber: incomingStepNumber ?? existingStepNumber ?? null,
    tool_call_id: incoming.tool_call_id ?? incoming.toolCallId ?? existing?.tool_call_id ?? existing?.toolCallId ?? null,
    toolCallId: incoming.toolCallId ?? incoming.tool_call_id ?? existing?.toolCallId ?? existing?.tool_call_id ?? null,
    text: nextText,
  }
  // Keep previously published previews immutable. Updating text on an existing
  // segment cannot move it unless one of the comparator's inputs changed.
  if (existing) {
    const next = segments.slice()
    next[index] = nextSegment
    if (existing.order === nextSegment.order && existing.kind === nextSegment.kind
      && existing.phase === nextSegment.phase && existing.round === nextSegment.round
      && existingStepNumber === segmentStepNumber(nextSegment)) return next
    return next.sort(compareTimelineSegments)
  }
  const next = [...segments, nextSegment]
  return !tail || compareTimelineSegments(tail, nextSegment) <= 0 ? next : next.sort(compareTimelineSegments)
}

export function nextSegmentOrder(segments: ChatMessageSegment[]): number {
  return segments.reduce((order, segment) => isSubagentTimelineSegment(segment)
    ? order : Math.max(order, segment.order), 0) + 1
}

export function upsertToolStreamSegment(
  segments: ChatMessageSegment[],
  record: ToolCallRecord,
): ChatMessageSegment[] {
  const toolCallId = record.id || record.toolCallId || ''
  if (!toolCallId) return segments
  for (let i = segments.length - 1; i >= 0; i -= 1) {
    const segment = segments[i]
    if (segment.kind === 'tool' && segmentToolCallId(segment) === toolCallId) {
      return segments
    }
  }
  return upsertStreamSegment(segments, {
    id: `seg_tool_${toolCallId}`,
    kind: 'tool',
    phase: 'tool_loop',
    order: nextSegmentOrder(segments),
    round: record.round ?? 1,
    tool_call_id: toolCallId,
    toolCallId,
  })
}

function sameSegmentField<T>(left: T | null | undefined, right: T | null | undefined): boolean {
  return (left ?? null) === (right ?? null)
}

export function findReasoningSegmentForText(
  segments: ChatMessageSegment[],
  textSegment: ChatMessageSegment,
): ChatMessageSegment | null {
  const reversedReasoning = [...segments]
    .reverse()
    .filter((item) => item.kind === 'reasoning')
  const textStepNumber = segmentStepNumber(textSegment)
  const textRound = textSegment.round ?? null

  return reversedReasoning.find((item) => (
    segmentStepNumber(item) === textStepNumber &&
    sameSegmentField(item.round, textRound) &&
    item.phase === textSegment.phase
  ))
    ?? reversedReasoning.find((item) => (
      segmentStepNumber(item) === textStepNumber &&
      sameSegmentField(item.round, textRound)
    ))
    ?? reversedReasoning.find((item) => segmentStepNumber(item) === textStepNumber)
    ?? reversedReasoning[0]
    ?? null
}

export function updateReasoningSegmentDuration(
  snapshot: ConversationStreamSnapshot,
  segmentId: string,
  now = Date.now(),
) {
  const startedAt = snapshot.reasoningStartedAtBySegmentId[segmentId]
  if (startedAt == null) return
  snapshot.reasoningDurationMsBySegmentId = {
    ...snapshot.reasoningDurationMsBySegmentId,
    [segmentId]: Math.max(
      snapshot.reasoningDurationMsBySegmentId[segmentId] ?? 0,
      now - startedAt,
    ),
  }
}

export function applyStreamDeltaToSnapshot(
  snapshot: ConversationStreamSnapshot,
  payload: ChatStreamPayload,
  segment: ChatMessageSegment | null,
  now = Date.now(),
) {
  const textDelta = streamTextDelta(payload)
  const reasoningDelta = streamReasoningDelta(payload)
  if (segment) {
    snapshot.segments = upsertStreamSegment(
      snapshot.segments,
      segment,
      segment.kind === 'reasoning' ? reasoningDelta : textDelta,
    )
  }
  if (reasoningDelta) {
    if (snapshot.reasoningStartedAt == null) {
      snapshot.reasoningStartedAt = now
    }
    if (segment?.kind === 'reasoning') {
      const segmentStartedAt = snapshot.reasoningStartedAtBySegmentId[segment.id] ?? now
      snapshot.reasoningStartedAtBySegmentId[segment.id] = segmentStartedAt
      updateReasoningSegmentDuration(snapshot, segment.id, now)
    }
    snapshot.streaming = true
    snapshot.reasoningStreaming = true
    snapshot.reasoning += reasoningDelta
    snapshot.reasoningDurationMs = Math.max(
      snapshot.reasoningDurationMs ?? 0,
      now - snapshot.reasoningStartedAt,
    )
  }
  if (textDelta) {
    if (snapshot.reasoningStreaming && snapshot.reasoningStartedAt != null) {
      snapshot.reasoningDurationMs = Math.max(
        snapshot.reasoningDurationMs ?? 0,
        now - snapshot.reasoningStartedAt,
      )
      if (segment?.kind === 'text') {
        const activeReasoningSegment = findReasoningSegmentForText(snapshot.segments, segment)
        if (activeReasoningSegment) updateReasoningSegmentDuration(snapshot, activeReasoningSegment.id, now)
      }
    }
    snapshot.streaming = true
    snapshot.reasoningStreaming = false
    snapshot.content += textDelta
  }
}

export function finalizeReasoningDurationOnDone(snapshot: ConversationStreamSnapshot, now = Date.now()) {
  if (snapshot.reasoningStartedAt != null && snapshot.reasoningStreaming) {
    snapshot.reasoningDurationMs = Math.max(
      snapshot.reasoningDurationMs ?? 0,
      now - snapshot.reasoningStartedAt,
    )
    const activeReasoningSegment = [...snapshot.segments]
      .reverse()
      .find((item) => item.kind === 'reasoning')
    if (activeReasoningSegment) {
      updateReasoningSegmentDuration(snapshot, activeReasoningSegment.id, now)
    }
  }
}

export function applyToolRecordToSnapshot(
  snapshot: ConversationStreamSnapshot,
  record: ToolCallRecord,
) {
  snapshot.streaming = true
  snapshot.reasoningStreaming = false
  let index = -1
  for (let i = snapshot.toolCalls.length - 1; i >= 0; i -= 1) {
    if (snapshot.toolCalls[i].id === record.id) {
      index = i
      break
    }
  }
  if (index < 0) {
    snapshot.toolCalls = [...snapshot.toolCalls, record]
  } else {
    const next = snapshot.toolCalls.slice()
    next[index] = mergeToolRecord(snapshot.toolCalls[index], record)
    snapshot.toolCalls = next
  }
  snapshot.segments = upsertToolStreamSegment(snapshot.segments, record)
}

export function messageToolCalls(message: ChatMessage): ToolCallRecord[] {
  return message.toolCalls ?? message.tool_calls ?? []
}

function toolStructured(tool: ToolCallRecord): Record<string, unknown> {
  const value = tool.structuredContent ?? tool.structured_content
  return value && typeof value === 'object' ? { ...(value as Record<string, unknown>) } : {}
}

function matchesSubagentTool(tool: ToolCallRecord, payload: ChatSubagentPayload): boolean {
  const structured = toolStructured(tool)
  if (payload.externalSessionId !== undefined && structured.externalSessionId !== payload.externalSessionId) return false
  if (payload.parentToolCallId && tool.id === payload.parentToolCallId) return true
  if (structured.backgroundTaskId === payload.taskId) return true
  if (structured.childSessionId === payload.taskId) return true
  if (tool.source === 'native' && canonicalToolName(tool) === 'task' && Array.isArray(structured.agents)
    && structured.agents.some(agent => agent && typeof agent === 'object' && agent.agentId === payload.taskId)) return true
  if (structured.subagentProgressByTask && typeof structured.subagentProgressByTask === 'object'
    && Object.prototype.hasOwnProperty.call(structured.subagentProgressByTask, payload.taskId)) return true
  const progress = structured.subagentProgress
  return Boolean(
    progress
    && typeof progress === 'object'
    && (progress as { taskId?: unknown }).taskId === payload.taskId,
  )
}

export function findSubagentToolIndex(tools: ToolCallRecord[], payload: ChatSubagentPayload): number {
  return tools.findIndex((item) => matchesSubagentTool(item, payload))
}

export function mergeSubagentProgress(
  tool: ToolCallRecord,
  payload: ChatSubagentPayload,
): ToolCallRecord {
  if (tool.source === 'external_cli'
    && (payload.status === 'running' || payload.status === 'pending')
    && !['running', 'pending'].includes(normalizeToolCallStatus(tool.status))) return tool
  const existing = toolStructured(tool)
  if (tool.source === 'native' && canonicalToolName(tool) === 'task') {
    const byTask = record(existing.subagentProgressByTask)
    const previous = Object.prototype.hasOwnProperty.call(byTask, payload.taskId) ? byTask[payload.taskId] : undefined
    const progress = mergeSubagentEntry(previous, {
      ...record(payload.progress),
      taskId: payload.taskId, name: payload.name, model: payload.model ?? '', depth: payload.depth, status: payload.status,
      ...(payload.generation != null ? { generation: payload.generation } : {}),
      ...(payload.childRunId ? { runId: payload.childRunId } : {}),
      ...(payload.preview ? { preview: payload.preview } : {}),
      ...(payload.steps?.length ? { steps: payload.steps } : {}),
    })
    if (progress === previous) return tool
    const nextStructured = {
      ...existing,
      subagentProgressByTask: {
        ...byTask,
        [payload.taskId]: progress,
      },
    }
    return { ...tool, structuredContent: nextStructured, structured_content: nextStructured }
  }
  const previous = existing.subagentProgress && typeof existing.subagentProgress === 'object'
    ? existing.subagentProgress as { preview?: string; steps?: string[] }
    : {}
  const steps = payload.steps?.length ? payload.steps : previous.steps ?? []
  const preview = payload.preview || previous.preview || ''
  const nextStructured = {
    ...existing,
    ...(payload.taskId
      && existing.backgroundTaskId !== payload.taskId
      ? { childSessionId: payload.taskId }
      : {}),
    subagentProgress: {
      taskId: existing.backgroundTaskId ?? payload.taskId,
      name: payload.name,
      model: payload.model ?? '',
      depth: payload.depth,
      status: payload.status,
      preview,
      steps,
    },
  }
  const terminal = payload.status !== 'running' && payload.status !== 'pending'
  return {
    ...tool,
    status: terminal
      ? payload.status === 'failed'
        ? 'error'
        : payload.status === 'cancelled' || payload.status === 'aborted' || payload.status === 'stopped'
          ? 'cancelled'
          : 'success'
      : tool.status,
    result_preview: terminal && payload.preview ? payload.preview : tool.result_preview,
    structuredContent: nextStructured,
    structured_content: nextStructured,
  }
}
