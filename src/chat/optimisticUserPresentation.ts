import type { ChatMessage, PendingAttachment } from './types'

/** Accepted-but-not-yet-persisted user messages are per conversation, not per
 * current page. A token makes a late completion unable to clear a newer send. */
export function createOptimisticUserPresentation() {
  const pending = new Map<string, { token: number; message: ChatMessage }>()
  const listeners = new Set<() => void>()
  let sequence = 0
  let revision = 0

  const publish = () => {
    revision += 1
    listeners.forEach((listener) => listener())
  }

  return {
    subscribe: (listener: () => void) => {
      listeners.add(listener)
      return () => { listeners.delete(listener) }
    },
    getRevision: () => revision,
    begin: (
      conversationId: string,
      content: string,
      attachments: PendingAttachment[],
      now = Date.now(),
    ) => {
      const token = ++sequence
      const message: ChatMessage = {
        id: `msg_${crypto.randomUUID()}`,
        role: 'user',
        optimistic: true,
        content,
        attachments: attachments.map(({ id, type, name, path }) => ({ id, type, name, path })),
        timestamp: Math.floor(now / 1000),
      }
      pending.set(conversationId, { token, message })
      publish()
      return { token, message }
    },
    updateTurnModel: (conversationId: string, messageId: string, turnModel: NonNullable<ChatMessage['turn_model']>) => {
      const claim = pending.get(conversationId)
      if (!claim || claim.message.id !== messageId) return false
      claim.message = { ...claim.message, turn_model: turnModel }
      publish()
      return true
    },
    settle: (conversationId: string, token: number) => {
      if (pending.get(conversationId)?.token !== token) return
      pending.delete(conversationId)
      publish()
    },
    clear: (conversationId: string) => {
      if (!pending.delete(conversationId)) return
      publish()
    },
    overlay: (conversationId: string | null | undefined, stored: ChatMessage[]): ChatMessage[] => {
      const claimed = conversationId ? pending.get(conversationId) : null
      if (!claimed) return stored
      const { message } = claimed
      const alreadyStored = stored.some((item) => item.id === message.id)
      return alreadyStored ? stored : [...stored, message]
    },
  }
}
