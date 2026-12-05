import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { House, MessageSquare, MessagesSquare, Plus } from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import type { BotDirectContact } from '../../api/botContracts'
import { Button } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { chatApi } from '../api'
import { displayConversationTitle } from '../conversationTitle'
import { useTauriEvent } from '../hooks/useTauriEvent'
import type { ConversationListItem } from '../types'
import { BotAvatar } from './BotAvatar'
import { botErrorMessage, findBotById, useBotsSnapshot } from './botsStore'
import { BotDirectHistoryContext } from './botDirectHistoryContext'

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
  const history = useContext(BotDirectHistoryContext)
  const [contacts, setContacts] = useState<BotDirectContact[]>([])
  const contactQuery = useRef(0)
  const reloadContacts = useCallback(() => {
    if (!active || !botId || !isTauriRuntime()) return
    const revision = ++contactQuery.current
    void api.botDirectContacts(botId).then(rows => {
      if (revision === contactQuery.current) setContacts(rows)
    }).catch(() => {})
  }, [active, botId])
  useEffect(() => {
    if (!active || !botId || !isTauriRuntime()) return
    let disposed = false
    let cleanup: (() => void) | undefined
    void api.onBotDirectMessageChanged(() => { if (!disposed) reloadContacts() }).then(dispose => {
      if (disposed) { dispose(); return }
      cleanup = dispose
      reloadContacts()
    }).catch(() => { if (!disposed) reloadContacts() })
    return () => { disposed = true; contactQuery.current += 1; cleanup?.() }
  }, [active, botId, reloadContacts])

  const reload = useCallback(async () => {
    try {
      setConversations(await chatApi.getBotConversations(botId))
    } catch {
      // 忽略静默列表读取异常
    }
  }, [botId])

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

  const topicChats = conversations.filter(conv => conv.id !== bot?.homeConversationId)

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
          className={`kv-bot-ghost-hover flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[var(--text)] ${
            isHomeCurrent ? 'is-selected font-medium' : ''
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

        {history && contacts.length > 0 && <div className="pt-2">
          <div className="px-2.5 pb-1 text-[11px] font-medium text-[var(--text-muted)]">
            {zh ? `私聊联系人 (${contacts.length})` : `Private chat contacts (${contacts.length})`}
          </div>
          <div className="space-y-0.5">
            {contacts.map(contact => {
              const peer = findBotById(bots, contact.botId)
              const peerLabel = peer?.name ?? contact.name
              return <button key={contact.botId} type="button"
                title={zh ? `查看与「${peerLabel}」的私聊记录` : `Open private chat with ${peerLabel}`}
                className="kv-bot-ghost-hover flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[var(--text)]"
                onClick={event => history.open({ botId, peerBotId: contact.botId, peerName: peerLabel }, event.currentTarget)}>
                <span className="inline-flex shrink-0 items-center" aria-hidden="true">
                  {peer ? <BotAvatar avatar={peer.avatar} color={peer.color} size={18} paused={peer.paused} />
                    : <MessagesSquare size={14} strokeWidth={1.75} className="text-[var(--text-muted)]" />}
                </span>
                <span className="min-w-0 flex-1 truncate text-[12.5px]">{peerLabel}</span>
                {peer && <MessagesSquare size={13} strokeWidth={1.75} className="shrink-0 text-[var(--text-faint)]" aria-hidden="true" />}
              </button>
            })}
          </div>
        </div>}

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
                    className={`kv-bot-ghost-hover flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[var(--text)] ${
                      selected ? 'is-selected font-medium' : ''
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
