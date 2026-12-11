import { useEffect, useState } from 'react'
import { chatApi, type SideAskStreamEvent } from '../api'

export type DockSideAskRequest = {
  quote?: string
  sourceMessageId?: string
  nonce: number
} | null

export interface SideAskMessage {
  id: string
  role: 'user' | 'assistant'
  content: string
  quotedText?: string
  reasoning?: string
  streaming?: boolean
  cancelled?: boolean
  error?: string
}

export interface SideAskSession {
  messages: SideAskMessage[]
  pendingQuote: string | null
  sourceMessageId: string | null
  includeContext: boolean
  draft: string
  providerId?: string
  model?: string
  activeRequestId: string | null
}

const DRAFT_SESSION_KEY = '__draft__'
const MAX_SIDE_ASK_SESSIONS = 50

export function createEmptySideAskSession(): SideAskSession {
  return {
    messages: [],
    pendingQuote: null,
    sourceMessageId: null,
    includeContext: true,
    draft: '',
    activeRequestId: null,
  }
}

const EMPTY_SIDE_ASK_SESSION: SideAskSession = Object.freeze({
  ...createEmptySideAskSession(),
  messages: Object.freeze([]) as unknown as SideAskMessage[],
})

function pruneIdleSessions(preserveKey?: string) {
  if (sessions.size <= MAX_SIDE_ASK_SESSIONS) return
  for (const [key, session] of sessions) {
    if (sessions.size <= MAX_SIDE_ASK_SESSIONS) break
    if (key === preserveKey || session.activeRequestId !== null) continue
    sessions.delete(key)
  }
}

// 按主对话隔离的内存会话表：切换对话时保留各自的旁路追问记录与进行中的流式响应。
const sessions = new Map<string, SideAskSession>()
const requestToSession = new Map<string, { sessionKey: string; assistantId: string }>()
const subscribers = new Set<() => void>()

function emitChange() {
  for (const listener of subscribers) listener()
}

export function sideAskSessionKeyFor(conversationId: string | null): string {
  return conversationId && conversationId.trim() ? conversationId : DRAFT_SESSION_KEY
}

export function getOrCreateSideAskSession(key: string): SideAskSession {
  let session = sessions.get(key)
  if (!session) {
    session = createEmptySideAskSession()
    sessions.set(key, session)
    pruneIdleSessions(key)
  }
  return session
}

export function clearSideAskSession(key: string) {
  const existing = sessions.get(key)
  if (!existing) return
  if (existing.activeRequestId) {
    requestToSession.delete(existing.activeRequestId)
  }
  sessions.delete(key)
  emitChange()
}

export function updateSideAskSession(key: string, updater: (prev: SideAskSession) => SideAskSession) {
  const prev = getOrCreateSideAskSession(key)
  sessions.set(key, updater(prev))
  emitChange()
}

export function bindSideAskRequest(requestId: string, sessionKey: string, assistantId: string) {
  requestToSession.set(requestId, { sessionKey, assistantId })
}

export function unbindSideAskRequest(requestId: string) {
  requestToSession.delete(requestId)
}

export function hasBoundSideAskRequest(requestId: string): boolean {
  return requestToSession.has(requestId)
}

export function applySideAskStreamEvent(event: SideAskStreamEvent) {
  const binding = requestToSession.get(event.requestId)
  if (!binding) return
  const { sessionKey, assistantId } = binding
  updateSideAskSession(sessionKey, (prev) => {
    const messages = prev.messages.map((msg) => {
      if (msg.id !== assistantId) return msg
      if (event.kind === 'delta') {
        return { ...msg, content: msg.content + (event.delta ?? '') }
      }
      if (event.kind === 'reasoning') {
        return { ...msg, reasoning: (msg.reasoning ?? '') + (event.delta ?? '') }
      }
      const fullContent = event.full !== undefined && event.full.length >= msg.content.length
        ? event.full
        : msg.content
      const fullReasoning = event.reasoning !== undefined && event.reasoning.length >= (msg.reasoning?.length ?? 0)
        ? event.reasoning
        : msg.reasoning
      return {
        ...msg,
        content: fullContent,
        reasoning: fullReasoning || undefined,
        streaming: false,
        cancelled: event.reason === 'cancelled',
        error: event.reason === 'error' ? (event.error || 'Request failed') : undefined,
      }
    })
    const activeRequestId = event.kind === 'done' && prev.activeRequestId === event.requestId
      ? null
      : prev.activeRequestId
    return { ...prev, messages, activeRequestId }
  })
  if (event.kind === 'done') {
    requestToSession.delete(event.requestId)
  }
}

let streamListenPromise: Promise<void> | null = null
export function ensureSideAskStreamListener(): Promise<void> {
  if (!streamListenPromise) {
    streamListenPromise = chatApi.onSideAskStream(applySideAskStreamEvent)
      .then(() => {})
      .catch((err) => {
        console.error('[side-ask] failed to subscribe stream event:', err)
        streamListenPromise = null
      })
  }
  return streamListenPromise
}

export function resetSideAskSessionsForTest() {
  sessions.clear()
  requestToSession.clear()
  streamListenPromise = null
  emitChange()
}

export function useSideAskSession(sessionKey: string): SideAskSession {
  const [, setVersion] = useState(0)
  useEffect(() => {
    const listener = () => setVersion((v) => v + 1)
    subscribers.add(listener)
    return () => { subscribers.delete(listener) }
  }, [])
  return sessions.get(sessionKey) ?? EMPTY_SIDE_ASK_SESSION
}
