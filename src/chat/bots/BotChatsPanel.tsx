import { useCallback, useEffect, useMemo, useState } from 'react'
import { House, MessageSquare, Plus } from 'lucide-react'
import { api } from '../../api/tauri'
import { Button } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { chatApi } from '../api'
import { displayConversationTitle } from '../conversationTitle'
import { useTauriEvent } from '../hooks/useTauriEvent'
import type { ConversationListItem } from '../types'
import { botErrorMessage, findBotById, useBotsSnapshot } from './botsStore'

export function BotChatsPanel({
  botId,
  active,
  currentConversationId,
  lang,
  onOpenConversation,
}: {
  botId: string
  active: boolean
  currentConversationId: string | null
  lang: Lang
  onOpenConversation?: (id: string) => void
}) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])
  const [conversations, setConversations] = useState<ConversationListItem[]>([])
  const [creating, setCreating] = useState(false)

  const reload = useCallback(async () => {
    try {
      const res = await chatApi.getSidebarConversations()
      setConversations(res.conversations)
    } catch {
      // 忽略静默列表读取异常
    }
  }, [])

  useEffect(() => {
    if (!active || !botId) return
    void reload()
  }, [active, botId, reload])

  useTauriEvent(
    api.onChatConversationsChanged,
    () => {
      if (active && botId) void reload()
    },
    [active, botId, reload],
  )

  const topicChats = useMemo(() => {
    return conversations
      .filter((conv) => {
        const ownerId = conv.bot_id ?? conv.botId ?? null
        if (ownerId !== botId) return false
        if (bot?.homeConversationId && conv.id === bot.homeConversationId) return false
        return true
      })
      .sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0))
  }, [bot?.homeConversationId, botId, conversations])

  const handleCreateTopic = async () => {
    if (creating || !botId) return
    setCreating(true)
    try {
      const created = await api.botsCreateTopicChat(botId)
      await reload()
      onOpenConversation?.(created.conversation.id)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setCreating(false)
    }
  }

  const handleOpenHome = async () => {
    if (!bot) return
    try {
      if (bot.homeConversationId) {
        onOpenConversation?.(bot.homeConversationId)
      } else {
        const home = await api.botsOpenHomeChat(bot.id)
        onOpenConversation?.(home.conversation.id)
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const isHomeCurrent =
    Boolean(bot?.homeConversationId) && currentConversationId === bot?.homeConversationId

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <div className="flex shrink-0 items-center justify-between gap-2 px-3.5 pb-1.5 pt-3">
        <span className="text-[12px] font-medium text-[var(--text-muted)]">
          {zh ? '所属对话' : 'Chats'}
        </span>
        <Button
          size="sm"
          variant="ghost"
          disabled={creating}
          onClick={() => void handleCreateTopic()}
        >
          <Plus size={13} />
          <span>{zh ? '新建子话题' : 'New Topic'}</span>
        </Button>
      </div>

      <div className="custom-scrollbar min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 pb-3">
        {/* 主对话固定置顶 */}
        <button
          type="button"
          onClick={() => void handleOpenHome()}
          className={`flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left transition-colors duration-[var(--kv-dur-fast)] ${
            isHomeCurrent
              ? 'bg-[var(--theme-surface-active)] font-medium text-[var(--text)]'
              : 'text-[var(--text)] hover:bg-[var(--bg-hover)]'
          }`}
        >
          <House size={14} strokeWidth={1.75} className="shrink-0 text-[var(--text-muted)]" />
          <div className="min-w-0 flex-1">
            <div className="truncate text-[13px]">
              {bot?.name || (zh ? '主对话' : 'Home Chat')}
            </div>
            <div className="truncate text-[11px] font-normal text-[var(--text-muted)]">
              {zh ? '主对话 · 常驻跟进入口' : 'Home Chat'}
            </div>
          </div>
        </button>

        {topicChats.length > 0 ? (
          <div className="pt-2">
            <div className="px-2.5 pb-1 text-[11px] font-medium text-[var(--text-muted)]">
              {zh ? `子话题 (${topicChats.length})` : `Topics (${topicChats.length})`}
            </div>
            <div className="space-y-0.5">
              {topicChats.map((conv) => {
                const selected = currentConversationId === conv.id
                const title =
                  displayConversationTitle(conv.title, lang) || (zh ? '新对话' : 'New chat')
                return (
                  <button
                    key={conv.id}
                    type="button"
                    onClick={() => onOpenConversation?.(conv.id)}
                    className={`flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left transition-colors duration-[var(--kv-dur-fast)] ${
                      selected
                        ? 'bg-[var(--theme-surface-active)] font-medium text-[var(--text)]'
                        : 'text-[var(--text)] hover:bg-[var(--bg-hover)]'
                    }`}
                  >
                    <MessageSquare
                      size={13.5}
                      strokeWidth={1.75}
                      className="shrink-0 text-[var(--text-muted)]"
                    />
                    <span className="min-w-0 flex-1 truncate text-[12.5px]">{title}</span>
                  </button>
                )
              })}
            </div>
          </div>
        ) : (
          <p className="px-2.5 pt-4 text-[12px] leading-relaxed text-[var(--text-muted)]">
            {zh
              ? '需要把某项独立专项拆开聊时，可点击右上角「新建子话题」，它们共享同一份灵魂与长期记忆。'
              : 'Create topic chats for separate workstreams sharing the same Soul & Memory.'}
          </p>
        )}
      </div>
    </div>
  )
}
