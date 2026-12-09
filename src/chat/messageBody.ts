import { compareTimelineSegments } from './segments'
import type { ChatMessage, ChatMessageSegment } from './types'

/** Display/copy projection only: never rewrite stored content or model transcripts. */
export function messageBodySegments(message: Pick<ChatMessage, 'content' | 'segments'>): ChatMessageSegment[] {
  const parts: string[] = []
  const rawParts: string[] = []
  const finalParts: string[] = []
  const segments = [...(message.segments ?? [])].sort(compareTimelineSegments).filter(segment => {
    if (segment.kind !== 'text') return true
    const text = segment.text?.trim() ?? ''
    const bodyPhase = isBodyPhase(segment.phase)
    // normalize_assistant_segments appended this known fallback when there was no
    // Plain/Synthesis text. Only suppress a proven copy of preceding body text.
    if (bodyPhase && /^seg_\d+_synthesis_text$/.test(segment.id)
      && text && (text === parts.join('\n\n') || text === rawParts.join('').trim())) return false
    rawParts.push(segment.text ?? '')
    if (!text) return true
    parts.push(text)
    if (bodyPhase) finalParts.push(text)
    return !/^seg_\d+_cancelled_synthesis$/.test(segment.id)
  })
  // The stored content may be a mirror of a segment, a full body, or an answer
  // absent from an older/partial timeline. Preserve the last case as a fallback.
  const content = message.content.trim()
  const isContentMirror = parts.includes(content)
    || content === parts.join('\n\n')
    || content === parts.join('\n')
    // Live content concatenates raw deltas; persisted content joins only
    // Plain/Synthesis text. Neither mirror is an additional body segment.
    || content === rawParts.join('').trim()
    || content === finalParts.join('\n\n')
  if (segments.length && content && !isContentMirror) {
    segments.push({
      id: 'body-content-fallback', kind: 'text', phase: 'plain',
      order: segments.reduce((max, segment) => Math.max(max, segment.order), 0) + 1,
      text: message.content,
    })
  }
  return segments
}

export function messageBodyText(message: Pick<ChatMessage, 'role' | 'content' | 'segments'>): string {
  if (message.role !== 'assistant') return message.content
  const body = messageBodySegments(message)
    .filter(segment => segment.kind === 'text')
    .map(segment => (segment.text ?? '').trim())
    .filter(Boolean)
    .join('\n\n')
  if (body) return body
  // An old stop-only reply has no visible segments after filtering. Do not
  // reintroduce its synthetic notice through the plain-content fallback.
  if (message.segments?.some(segment => segment.kind === 'text'
    && /^seg_\d+_cancelled_synthesis$/.test(segment.id)
    && segment.text?.trim() === message.content.trim())) return ''
  return message.content
}

function isBodyPhase(phase: ChatMessageSegment['phase']): boolean {
  return phase === 'plain' || phase === 'synthesis' || phase === 'answer' || phase === 'partial_answer'
}

function isMarkdownTableSeparatorLine(trimmed: string): boolean {
  if (!trimmed.includes('|')) return false
  const inner = trimmed.replace(/^\|+|\|+$/g, '').trim()
  if (!inner) return false
  const cells = inner.split('|')
  const validCells = cells.every(cell => /^:?-{3,}:?$/.test(cell.trim()))
  return validCells && (cells.length >= 2 || (trimmed.startsWith('|') && trimmed.endsWith('|')))
}

/**
 * Read-side compatibility counterpart to backend `promote_completed_answer_segments`:
 * new Kivio Agent replies stamp `phase: 'answer'` at turn completion, while already-saved
 * conversations and unphased CLI transcripts still rely on structural answer detection so
 * full reports/tables are never collapsed as brief interim handoffs.
 */
export function isSubstantiveAnswerText(text: string): boolean {
  const trimmed = text.trim()
  if (!trimmed) return false
  if (Array.from(trimmed).length >= 360) return true
  let listItems = 0
  for (const rawLine of trimmed.split('\n')) {
    const line = rawLine.trim()
    if (!line) continue
    if (line.startsWith('```') || line.startsWith('~~~')) return true
    if (/^#{1,6}\s+\S/.test(line)) return true
    if (isMarkdownTableSeparatorLine(line)) return true
    if (/^(?:[-*+]|\d+[.)])\s+\S/.test(line)) {
      listItems += 1
      if (listItems >= 2) return true
    }
  }
  return false
}

export function hasExplicitOrSubstantiveAnswer(
  message: Pick<ChatMessage, 'content' | 'segments'>,
): boolean {
  if (message.segments?.some(segment => segment.kind === 'text'
    && segment.phase === 'answer' && Boolean(segment.text?.trim()))) return true
  const projected = messageBodySegments(message)
  const finalReply = projected.length > 0 || (message.segments?.length ?? 0) > 0
    ? projected
      .filter(segment => segment.kind === 'text' && isBodyPhase(segment.phase))
      .map(segment => (segment.text ?? '').trim())
      .filter(Boolean)
      .join('\n\n')
    : message.content.trim()
  return isSubstantiveAnswerText(finalReply)
}
