import type { ChatStreamPayload } from '../api/tauri'
import { acceptStreamRun, createEmptyStreamSnapshot, type ConversationStreamSnapshot } from './conversationRuns'
import {
  applyStreamDeltaToSnapshot,
  finalizeReasoningDurationOnDone,
  isStreamTerminal,
  streamPayloadToSegment,
  streamReasoningDelta,
  streamTextDelta,
} from './streamApply'

/** One run's display projection. The caller owns scheduling and persistence;
 * this boundary owns which event is allowed to mutate the preview and how
 * text, reasoning, segments and terminal timing are accumulated. */
export function applyConversationStreamEvent(
  snapshot: ConversationStreamSnapshot,
  payload: ChatStreamPayload,
  now = Date.now(),
): boolean {
  if (!acceptStreamRun(snapshot, payload.runId)) return false
  if (payload.messageId) snapshot.messageId = payload.messageId
  if (payload.type === 'cli_connection_updated') {
    snapshot.cliConnectingAgent = payload.agent ?? undefined
    return true
  }
  if (payload.type === 'run_cancelled') snapshot.streamOutcome = 'cancelled'
  if (payload.type === 'text_segment_replaced') {
    if (!snapshot.segments.some(segment => segment.id === payload.segmentId)) return true
    snapshot.segments = snapshot.segments.map(segment => segment.id === payload.segmentId
      ? { ...segment, text: payload.text }
      : segment)
    snapshot.content = payload.content
    snapshot.statusNote = null
    snapshot.retryStatus = null
    return true
  }
  if (streamTextDelta(payload) || streamReasoningDelta(payload) || isStreamTerminal(payload)) {
    snapshot.statusNote = null
    snapshot.retryStatus = null
  }
  if (payload.type === 'stream_attempt_discarded') {
    const trimTail = (text: string, count: number) => {
      const chars = Array.from(text)
      return chars.slice(0, Math.max(0, chars.length - count)).join('')
    }
    snapshot.content = trimTail(snapshot.content, payload.textChars)
    snapshot.reasoning = trimTail(snapshot.reasoning, payload.reasoningChars)
    snapshot.segments = snapshot.segments.filter((segment) => !payload.segmentIds.includes(segment.id))
    snapshot.toolCalls = snapshot.toolCalls.filter((tool) => !payload.toolIds.includes(tool.id))
    for (const id of payload.segmentIds) {
      delete snapshot.reasoningStartedAtBySegmentId[id]
      delete snapshot.reasoningDurationMsBySegmentId[id]
    }
    snapshot.reasoningStreaming = false
    return true
  }
  applyStreamDeltaToSnapshot(snapshot, payload, streamPayloadToSegment(payload), now)
  if (isStreamTerminal(payload)) {
    snapshot.cliConnectingAgent = undefined
    finalizeReasoningDurationOnDone(snapshot, now)
  }
  return true
}

export function beginRunSnapshot(now = Date.now()): ConversationStreamSnapshot {
  return { ...createEmptyStreamSnapshot(), startedAt: now }
}

export function restoreRunSnapshot(payload: ChatStreamPayload, now = Date.now()): ConversationStreamSnapshot {
  return { ...beginRunSnapshot(now), runId: payload.runId, messageId: payload.messageId }
}
