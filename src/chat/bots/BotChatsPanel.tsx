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
      <div className="custom-scrollbar min-h-0 flex-1 space-y-4 overflow-y-auto px-3.5 pb-6 pt-3">
        {/* 主对话固定置顶 */}
        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              {zh ? '所属对话' : 'Chats'}
            </span>
            <Button
              size="sm"
              variant="ghost"
              disabled={creating}
              onClick={() => void handleCreateTopic()}
            >
              <Plus size={12.5} />
              <span>{zh ? '新建子话题' : 'New Topic'}</span>
            </Button>
          </div>
          <div className="kv-bot-panel-card">
            <button
              type="button"
              onClick={() => void handleOpenHome()}
              className={`kv-bot-panel-row kv-bot-panel-row--interactive ${
                isHomeCurrent ? 'is-selected font-medium' : ''
              }`}
            >
              <div className="flex min-w-0 flex-1 items-center gap-2.5">
                {bot ? (
                  <BotAvatar avatar={bot.avatar} color={bot.color} size={24} paused={bot.paused} />
                ) : (
                  <span className="kv-bot-icon-tile" aria-hidden="true">
                    <House size={13.5} strokeWidth={1.75} />
                  </span>
                )}
                <div className="min-w-0 flex-1">
                  <div className="truncate text-[13px] text-[var(--text)]">
                    {bot?.name || (zh ? '主对话' : 'Home Chat')}
                  </div>
                  <div className="truncate text-[11px] font-normal text-[var(--text-muted)]">
                    {zh ? '主对话 · 常驻跟进入口' : 'Home Chat'}
                  </div>
                </div>
              </div>
              <span className="kv-bot-meta-chip shrink-0">{zh ? '主对话' : 'Home'}</span>
            </button>
          </div>
        </section>

        {history && contacts.length > 0 && (
          <section>
            <div className="kv-bot-section-head">
              <span className="kv-bot-section-title">
                {zh ? `私聊联系人 (${contacts.length})` : `Private chat contacts (${contacts.length})`}
              </span>
            </div>
            <div className="kv-bot-panel-card kv-bot-panel-divide">
              {contacts.map(contact => {
                const peer = findBotById(bots, contact.botId)
                const peerLabel = peer?.name ?? contact.name
                return (
                  <button
                    key={contact.botId}
                    type="button"
                    title={zh ? `查看与「${peerLabel}」的私聊记录` : `Open private chat with ${peerLabel}`}
                    className="kv-bot-panel-row kv-bot-panel-row--interactive"
                    onClick={event => history.open({ botId, peerBotId: contact.botId, peerName: peerLabel }, event.currentTarget)}
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-2.5">
                      <span className="inline-flex shrink-0 items-center" aria-hidden="true">
                        {peer
                          ? <BotAvatar avatar={peer.avatar} color={peer.color} size={20} paused={peer.paused} />
                          : <MessagesSquare size={14} strokeWidth={1.75} className="text-[var(--text-muted)]" />}
                      </span>
                      <span className="min-w-0 flex-1 truncate text-[12.5px] text-[var(--text)]">{peerLabel}</span>
                    </div>
                    {peer && <MessagesSquare size={13} strokeWidth={1.75} className="shrink-0 text-[var(--text-faint)]" aria-hidden="true" />}
                  </button>
                )
              })}
            </div>
          </section>
        )}

        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              {topicChats.length > 0
                ? zh ? `子话题 (${topicChats.length})` : `Topics (${topicChats.length})`
                : zh ? '子话题' : 'Topics'}
            </span>
          </div>
          {topicChats.length > 0 ? (
            <div className="kv-bot-panel-card kv-bot-panel-divide">
              {topicChats.map((conv) => {
                const selected = currentConversationId === conv.id
                const title =
                  displayConversationTitle(conv.title, lang) || (zh ? '新对话' : 'New chat')
                return (
                  <button
                    key={conv.id}
                    type="button"
                    onClick={() => onOpenConversation?.(conv.id)}
                    className={`kv-bot-panel-row kv-bot-panel-row--interactive ${
                      selected ? 'is-selected font-medium' : ''
                    }`}
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-2.5">
                      <MessageSquare
                        size={13.5}
                        strokeWidth={1.75}
                        className="shrink-0 text-[var(--text-muted)]"
                      />
                      <span className="min-w-0 flex-1 truncate text-[12.5px] text-[var(--text)]">{title}</span>
                    </div>
                  </button>
                )
              })}
            </div>
          ) : (
            <div className="kv-bot-panel-card px-3 py-3">
              <p className="text-[11.5px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '需要把某项专项拆开聊时，可点击右上角「新建子话题」，它们共享同一份灵魂与长期记忆。'
                  : 'Create topic chats for separate workstreams sharing the same Soul & Memory.'}
              </p>
            </div>
          )}
        </section>
      </div>
    </div>
  )
}
