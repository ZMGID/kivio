import { useCallback, useMemo, useRef, useState } from 'react'
import { chatApi, normalizeAgentRuntime } from '../api'
import type { BotDirectReplyQuote } from '../composerDraft'
import { isCodexGoalControl } from '../externalCliSlashCommands'
import { userFollowUpId, userSteerId } from '../segments'
import type { Conversation, PendingAttachment, ContextCompactionResult } from '../types'

/** 排队中的一条消息。`id` 一路带到后端并回到插话卡上，用来对账出队。 */
export interface QueuedMessage {
  kind?: 'compact'
  id: string
  content: string
  attachments: PendingAttachment[]
  botDirectReply?: BotDirectReplyQuote
  /** 已提交「立刻引导」、等下一个轮次边界生效。仍在队列里（见下方自愈规则）。 */
  steering: boolean
  /** 正在提交原生 follow-up；确认前不能撤回或被普通 drain 抢走。 */
  followingUp?: boolean
  /** 对端拒绝 follow-up 后显示一次降级提示，消息仍由本地队列轮末发送。 */
  followUpRejected?: boolean
  /**
   * 上一次「立刻引导」没被受理（此刻没有在跑的轮次 / 该轮次不可注入）。
   * 仅用于在条目上说一句话 —— 消息本身照旧留在队列里等轮末发出。
   */
  steerRejected?: boolean
}

export function isQueuedSubmitted(message: QueuedMessage): boolean {
  return message.steering || Boolean(message.followingUp)
}

interface UseMessageQueueParams {
  onCompactContext?: (conversation: Conversation) => Promise<ContextCompactionResult>
  /**
   * 发出一条排队消息；返回 false = 此刻发不出去（仍在生成 / 模型未配置），条目留在队首。
   * 与 `useExternalSendQueue` 同一约定。
   */
  onSendMessage: (
    content: string,
    attachments: PendingAttachment[],
    options: { conversationOverride: Conversation; botDirectReplyTo?: string },
  ) => Promise<boolean>
  onRestoreToComposer: (message: QueuedMessage) => void
  onPendingChange?: (conversationId: string, pending: boolean) => void
}

let steerSeq = 0
function nextQueuedId(): string {
  steerSeq += 1
  return `steer-${Date.now().toString(36)}-${steerSeq}`
}

/**
 * 运行中发送先排队；用户可将其中一条提升为当前运行的插入消息。
 *
 * 只在内存里。`steer` / `followUp` 成功只标记已提交，**不出队**；出队等插话卡
 * （实时事件或落库对账）。收尾一律走 `settleAfterRun`。
 */
export function useMessageQueue({ onSendMessage, onRestoreToComposer, onPendingChange, onCompactContext }: UseMessageQueueParams) {
  const [queued, setQueued] = useState<Record<string, QueuedMessage[]>>({})
  const queuedRef = useRef(queued)
  /** 每会话只能有一条正在交付；run 收尾会显式转交下一条的交付权。 */
  const deliveringRef = useRef<Map<string, string>>(new Map())
  const clearedEpochRef = useRef<Map<string, number>>(new Map())
  const callbacksRef = useRef({ onSendMessage, onRestoreToComposer, onPendingChange, onCompactContext })
  callbacksRef.current = { onSendMessage, onRestoreToComposer, onPendingChange, onCompactContext }

  const patch = useCallback((
    conversationId: string,
    update: (items: QueuedMessage[]) => QueuedMessage[],
  ) => {
    const previous = queuedRef.current
    const nextItems = update(previous[conversationId] ?? [])
    let next: Record<string, QueuedMessage[]>
    if (nextItems.length === 0) {
      if (!(conversationId in previous)) return
      next = { ...previous }
      delete next[conversationId]
    } else {
      next = { ...previous, [conversationId]: nextItems }
    }
    queuedRef.current = next
    setQueued(next)
    callbacksRef.current.onPendingChange?.(
      conversationId,
      nextItems.some((item) => !isQueuedSubmitted(item)),
    )
  }, [])

  const find = (conversationId: string, messageId: string) => (
    (queuedRef.current[conversationId] ?? []).find((item) => item.id === messageId)
  )

  const enqueue = useCallback((
    conversationId: string,
    content: string,
    attachments: PendingAttachment[],
    prioritize = false,
    botDirectReply?: BotDirectReplyQuote,
  ): QueuedMessage | null => {
    const trimmed = content.trim()
    if (!trimmed && attachments.length === 0) return null
    const message: QueuedMessage = {
      id: nextQueuedId(),
      content: trimmed,
      attachments,
      steering: false,
      ...(botDirectReply && { botDirectReply }),
    }
    patch(conversationId, (items) => {
      if (!prioritize) return [...items, message]
      const index = items.findIndex(item => (
        !isQueuedSubmitted(item) && (item.attachments.length > 0 || !isCodexGoalControl(item.content))
      ))
      return index < 0 ? [...items, message] : [...items.slice(0, index), message, ...items.slice(index)]
    })
    return message
  }, [patch])

  const enqueueCompact = useCallback((conversationId: string) => {
    const id = `compact-${conversationId}`
    if (deliveringRef.current.get(conversationId) === id
      || queuedRef.current[conversationId]?.some((item) => item.kind === 'compact')) return
    patch(conversationId, (items) => [...items, {
      id, kind: 'compact', content: '/compact', attachments: [], steering: false,
    }])
  }, [patch])

  const remove = useCallback((conversationId: string, messageId: string) => {
    const message = find(conversationId, messageId)
    if (!message || isQueuedSubmitted(message)) return
    patch(conversationId, (items) => items.filter((item) => item.id !== messageId))
  }, [patch])

  const restoreToComposer = useCallback((conversationId: string, messageId: string) => {
    const message = find(conversationId, messageId)
    if (!message || isQueuedSubmitted(message)) return
    patch(conversationId, (items) => items.filter((item) => item.id !== messageId))
    callbacksRef.current.onRestoreToComposer(message)
  }, [patch])

  /** Pi `clear_queue` 退回的原文：出队（含已提交）并写回输入框。 */
  const restoreClearedQueue = useCallback((conversationId: string, texts: string[]) => {
    const trimmed = texts.map((text) => text.trim()).filter(Boolean)
    if (trimmed.length === 0) return
    const pending = new Set(trimmed)
    patch(conversationId, (items) => items.filter((item) => {
      const content = item.content.trim()
      if (!pending.has(content)) return true
      pending.delete(content)
      return false
    }))
    callbacksRef.current.onRestoreToComposer({
      id: nextQueuedId(),
      content: trimmed.join('\n\n'),
      attachments: [],
      steering: false,
    })
  }, [patch])

  const clearConversation = useCallback((conversationId: string) => {
    clearedEpochRef.current.set(conversationId, (clearedEpochRef.current.get(conversationId) ?? 0) + 1)
    deliveringRef.current.delete(conversationId)
    patch(conversationId, () => [])
  }, [patch])

  const hasQueued = useCallback((conversationId: string) => Boolean(queuedRef.current[conversationId]?.length), [])

  /**
   * 一轮结束后发出队首一条。已提交的条目留给 `settleAfterRun` 先对账/解开，
   * 运行中不能把 CLI 已接住的那条再发一遍。
   */
  const drain = useCallback(async (conversation: Conversation, messageId?: string): Promise<void> => {
    const conversationId = conversation.id
    if (deliveringRef.current.has(conversationId)) return
    const next = (queuedRef.current[conversationId] ?? [])
      .find((item) => !isQueuedSubmitted(item) && (!messageId || item.id === messageId))
    if (!next) return
    const clearedEpoch = clearedEpochRef.current.get(conversationId) ?? 0
    deliveringRef.current.set(conversationId, next.id)
    patch(conversationId, (items) => items.filter((item) => item.id !== next.id))
    let accepted = false
    try {
      if (next.kind === 'compact') {
        const outcome = await callbacksRef.current.onCompactContext?.(conversation)
        // Every outcome consumes the entry. A failure is reported by the context panel and,
        // as in ZCode, does not hold back later work; a stop also stops later work.
        accepted = true
        if (outcome?.status !== 'cancelled' && clearedEpoch === (clearedEpochRef.current.get(conversationId) ?? 0)) {
          deliveringRef.current.delete(conversationId)
          await drain(outcome?.status === 'completed' ? outcome.conversation : conversation)
        }
      } else {
        accepted = await callbacksRef.current.onSendMessage(
          next.content,
          next.attachments,
          { conversationOverride: conversation, ...(next.botDirectReply && { botDirectReplyTo: next.botDirectReply.messageId }) },
        )
      }
    } catch (err) {
      console.error('Failed to send a queued message:', err)
    } finally {
      if (deliveringRef.current.get(conversationId) === next.id) {
        deliveringRef.current.delete(conversationId)
      }
    }
    if (!accepted && clearedEpoch === (clearedEpochRef.current.get(conversationId) ?? 0)) {
      patch(conversationId, (items) => [next, ...items])
    }
  }, [patch])

  const steer = useCallback(async (
    conversationId: string,
    messageId: string,
  ): Promise<boolean> => {
    const message = find(conversationId, messageId)
    if (!message || message.kind === 'compact' || message.botDirectReply || isQueuedSubmitted(message)) return false
    patch(conversationId, (items) => items.map((item) => (
      item.id === messageId ? { ...item, steering: true, steerRejected: false } : item
    )))
    const submitted = find(conversationId, messageId)
    let accepted = false
    try {
      accepted = await chatApi.steerMessage(
        conversationId,
        message.id,
        message.content,
        message.attachments,
      )
    } catch (err) {
      console.error('Failed to steer the running turn:', err)
    }
    patch(conversationId, (items) => items.map((item) => (
      item === submitted
        ? { ...item, steering: accepted, steerRejected: !accepted }
        : item
    )))
    return accepted
  }, [patch])

  const followUp = useCallback(async (
    conversation: Conversation,
    messageId: string,
  ): Promise<boolean> => {
    const conversationId = conversation.id
    const message = find(conversationId, messageId)
    if (!message || message.kind === 'compact' || message.botDirectReply || isQueuedSubmitted(message)) return false
    patch(conversationId, (items) => items.map((item) => (
      item.id === messageId
        ? { ...item, followingUp: true, followUpRejected: false }
        : item
    )))
    let accepted = false
    try {
      accepted = await chatApi.followUpMessage(
        conversationId,
        message.id,
        message.content,
        message.attachments,
      )
    } catch (err) {
      console.error('Failed to queue a follow-up:', err)
    }
    if (accepted) return true
    patch(conversationId, (items) => items.map((item) => (
      item.id === messageId
        ? { ...item, followingUp: false, followUpRejected: true }
        : item
    )))
    await drain(conversation)
    return false
  }, [drain, patch])

  /** 插话卡到了才出队。找不到则 no-op（卡可能比 ack 先到）。 */
  const confirm = useCallback((conversationId: string, injectionId: string) => {
    patch(conversationId, (items) => items.filter((item) => item.id !== injectionId))
  }, [patch])

  const releaseSubmitted = useCallback((conversationId: string) => {
    patch(conversationId, (items) => {
      if (!items.some(isQueuedSubmitted)) return items
      return items.map((item) => (
        isQueuedSubmitted(item)
          ? { ...item, followingUp: false, steering: false }
          : item
      ))
    })
  }, [patch])

  /**
   * run 收尾的唯一入口。有落库对话就先按插话卡对账，剩下的解开转圈；
   * 再 drain 一条。硬失败只传 conversationId，只解开、不自动发。
   */
  const settleAfterRun = useCallback((
    conversationId: string,
    conversation?: Conversation | null,
  ) => {
    if (!hasQueued(conversationId)) return
    if (conversation) {
      for (const message of conversation.messages ?? []) {
        for (const record of message.tool_calls ?? message.toolCalls ?? []) {
          const injectionId = userSteerId(record) ?? userFollowUpId(record)
          if (injectionId) confirm(conversation.id, injectionId)
        }
      }
      releaseSubmitted(conversation.id)
      // The prior delivery awaits the whole run. Its settlement transfers ownership
      // before that promise resolves so the next queued message can start.
      deliveringRef.current.delete(conversation.id)
      return drain(conversation)
    }
    releaseSubmitted(conversationId)
  }, [confirm, drain, hasQueued, releaseSubmitted])

  const sendWhileRunning = useCallback((
    conversation: Conversation,
    content: string,
    attachments: PendingAttachment[],
    botDirectReply?: BotDirectReplyQuote,
  ) => {
    const goalControl = !botDirectReply && !attachments.length
      && isCodexGoalControl(content)
      && normalizeAgentRuntime(conversation).externalAgentId === 'codex'
    const message = enqueue(conversation.id, content, attachments, goalControl, botDirectReply)
    if (message && goalControl) {
      // Let the actor stop the current turn if needed. Settlement sends the queued command.
      void chatApi.steerMessage(conversation.id, message.id, message.content, attachments)
        .catch((err) => console.error('Failed to notify Codex of a queued goal command:', err))
    }
    return message
  }, [enqueue])

  const commands = useMemo(() => ({
    enqueue, enqueueCompact, remove, restoreToComposer, restoreClearedQueue, clearConversation,
    hasQueued, drain, steer, followUp, confirm, settleAfterRun, sendWhileRunning,
  }), [enqueue, enqueueCompact, remove, restoreToComposer, restoreClearedQueue, clearConversation,
    hasQueued, drain, steer, followUp, confirm, settleAfterRun, sendWhileRunning])

  return {
    queued,
    commands,
    enqueue,
    enqueueCompact,
    remove,
    restoreToComposer,
    restoreClearedQueue,
    clearConversation,
    drain,
    steer,
    followUp,
    confirm,
    settleAfterRun,
  }
}
