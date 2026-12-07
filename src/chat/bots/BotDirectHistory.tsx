import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from 'react'
import { ArrowLeft, ArrowLeftRight, ArrowUpRight, Bot, TextQuote } from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import type {
  BotAvatar as BotAvatarType,
  BotDirectMessage,
  BotDirectMessageRef,
  BotSummary,
  BotReceivingTopic,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { useLang } from '../../components/i18n'
import { Select } from '../../settings/public/controls'
import { draftKey, updateComposerDraft } from '../composerDraft'
import { displayConversationTitle } from '../conversationTitle'
import { BotAvatar } from './BotAvatar'
import { BotDirectHistoryContext, type BotDirectHistoryTarget } from './botDirectHistoryContext'
import { botErrorMessage, findBotById, resolveBotByRef, useBotsSnapshot } from './botsStore'
import '../AgentHub.css'
import './botDirectHistory.css'

const HISTORY_LIMIT = 25

export function BotDirectHistoryProvider({ botId, conversationId, children, onOpen, onOpenTopic }: {
  botId: string | null
  conversationId: string | null
  children: ReactNode
  onOpen?: () => void
  onOpenTopic?: (conversationId: string, messageId: string) => void
}) {
  const [selection, setSelection] = useState<(BotDirectHistoryTarget & { conversationId: string | null }) | null>(null)
  const returnFocus = useRef<HTMLElement | null>(null)
  const open = useCallback((target: BotDirectHistoryTarget, trigger: HTMLElement) => {
    returnFocus.current = trigger
    setSelection({ ...target, conversationId })
    onOpen?.()
  }, [conversationId, onOpen])
  const close = useCallback(() => setSelection(null), [])
  const active = selection?.botId === botId && selection.conversationId === conversationId ? selection : null
  useLayoutEffect(() => {
    if (selection && !active) {
      returnFocus.current = null
      setSelection(null)
    } else if (!selection && returnFocus.current) {
      const trigger = returnFocus.current
      returnFocus.current = null
      const frame = requestAnimationFrame(() => trigger.focus({ preventScroll: true }))
      return () => cancelAnimationFrame(frame)
    }
  }, [selection, active])
  const context = useMemo(() => ({ botId, conversationId, open, active, close, openTopic: onOpenTopic }), [botId, conversationId, open, active, close, onOpenTopic])
  return <BotDirectHistoryContext.Provider value={context}>{children}</BotDirectHistoryContext.Provider>
}

export function BotDirectHistorySurface({ children }: { children: ReactNode }) {
  const history = useContext(BotDirectHistoryContext)
  const active = history?.active
  return <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
    <div className={`relative flex min-h-0 flex-1 flex-col${active ? ' opacity-0' : ''}`}
      {...(active ? { inert: '' } : {})}>
      {children}
    </div>
    {history && active && <BotDirectChat
      key={JSON.stringify([active.botId, active.peerBotId, active.messageId])}
      target={active} onClose={history.close} />}
  </div>
}

function deliveryLabel(message: BotDirectMessage, recipientName: string, zh: boolean) {
  switch (message.deliveryState) {
    case 'pending': return zh ? '等待投递' : 'Awaiting delivery'
    case 'waiting_paused': return zh ? `等待${recipientName}恢复` : `Waiting for ${recipientName} to resume`
    case 'needs_topic': return zh ? '接收话题已失效' : 'The receiving topic is unavailable'
    case 'failed': return zh ? '投递失败' : 'Delivery failed'
    case 'needs_human': return zh ? '等待人工补充' : 'Awaiting a user follow-up'
    case 'silent': return zh ? '已记录' : 'Recorded'
    case 'delivered': {
      if (message.hasReply) return zh ? '已送达' : 'Delivered'
      if (message.error) return zh ? '回合执行失败' : 'Turn failed'
      if (message.roundFinished) return zh ? '本轮未答复' : 'No reply this turn'
      return zh ? '已送达，尚无答复' : 'Delivered · Awaiting reply'
    }
  }
}

function kindBadgeLabel(kind: string, zh: boolean): string | null {
  switch (kind) {
    case 'handoff': return zh ? '移交' : 'Handoff'
    case 'follow_up': return zh ? '追问' : 'Follow-up'
    case 'correction': return zh ? '更正' : 'Correction'
    case 'blocked': return zh ? '受阻' : 'Blocked'
    case 'progress': return zh ? '进度' : 'Progress'
    case 'acknowledged': return zh ? '已收到' : 'Acknowledged'
    default: return null
  }
}

export function BotDirectReceipt({
  reference,
  fallbackMessageId,
  incoming = false,
  standalone = false,
  peerName,
  subject,
  targetConversationId,
  embeddedAvatar,
  embeddedColor,
}: {
  reference?: BotDirectMessageRef
  fallbackMessageId?: string
  incoming?: boolean
  standalone?: boolean
  peerName?: string
  subject?: string
  targetConversationId?: string
  embeddedAvatar?: BotAvatarType
  embeddedColor?: string
}) {
  const zh = useLang() === 'zh'
  const history = useContext(BotDirectHistoryContext)
  const { bots } = useBotsSnapshot()
  const { open, conversationId, botId: currentBotId } = history ?? {}
  const botId = reference
    ? (incoming ? reference.recipientBotId : reference.senderBotId)
    : (currentBotId ?? '')
  const rawPeerBotId = reference
    ? (incoming ? reference.senderBotId : reference.recipientBotId)
    : undefined
  const peer = resolveBotByRef(bots, {
    id: rawPeerBotId,
    name: peerName,
    homeConversationId: !incoming ? targetConversationId : undefined,
  })
  const peerBotId = peer?.id ?? rawPeerBotId
  const messageId = reference?.messageId ?? fallbackMessageId
  const name = peer?.name || peerName || (zh ? '数字员工' : 'Bot')
  const avatar = peer?.avatar ?? embeddedAvatar
  const avatarColor = peer?.color ?? embeddedColor
  const [snapshot, setSnapshot] = useState<BotDirectMessage>()
  const message = messageId && snapshot?.messageId === messageId ? snapshot : undefined
  const actionText = incoming
    ? (zh ? '消息来自' : 'Message from')
    : (zh ? '已发消息给' : 'Message sent to')
  const title = `${actionText} ${name}`
  const canOpenHistory = Boolean(open && botId && peerBotId && currentBotId === botId)
  const showHistory = (event: MouseEvent<HTMLButtonElement>) => {
    if (botId && peerBotId) open?.({ botId, peerBotId, messageId, peerName: name }, event.currentTarget)
  }
  const canQuote = Boolean(messageId && currentBotId && currentBotId === botId && conversationId)
  const quoteSubject = message?.subject || subject
  const buttonTitle = quoteSubject ? `${title} · ${quoteSubject}` : title

  useEffect(() => {
    if (incoming || !messageId || !peerBotId || currentBotId !== botId || !isTauriRuntime()) return
    let active = true
    let request = 0
    let dispose: (() => void) | undefined
    const refresh = (changedId: string) => {
      if (changedId !== messageId || !active) return
      const sequence = ++request
      void api.botDirectPage({ botId, peerBotId, messageId, limit: 1 }).then(({ messages }) => {
        if (active && sequence === request) setSnapshot(messages.find(row => row.messageId === messageId))
      }).catch(() => {})
    }
    void api.onBotDirectMessageChanged(refresh).then(cleanup => {
      if (!active) { cleanup(); return }
      dispose = cleanup
      refresh(messageId)
    }).catch(() => refresh(messageId))
    return () => { active = false; dispose?.() }
  }, [incoming, currentBotId, botId, peerBotId, messageId])

  const turnFailed = message?.deliveryState === 'delivered' && !message.hasReply && Boolean(message.error)
  const failed = message?.deliveryState === 'failed' || message?.deliveryState === 'needs_topic' || turnFailed
  const noReply = message?.deliveryState === 'delivered' && !message.hasReply && Boolean(message.roundFinished)
  const abnormalStatus = message && (
    failed || noReply || message.deliveryState === 'waiting_paused' || message.deliveryState === 'needs_human'
  )
    ? deliveryLabel(message, name, zh)
    : null

  const pillContent = (
    <>
      <span className="shrink-0">{actionText}</span>
      <span className="kv-timeline-notice-entity">
        <span className="inline-flex shrink-0 items-center" aria-hidden="true">
          {avatar
            ? <BotAvatar avatar={avatar} color={avatarColor} size={16} roundedFull />
            : <Bot size={14} />}
        </span>
        <span className="kv-timeline-notice-name">{name}</span>
      </span>
    </>
  )

  return (
    <div
      className="not-prose kv-timeline-notice"
      data-standalone={standalone || undefined}
      data-timeline-notice={incoming ? 'bot-incoming' : 'bot-outgoing'}
    >
      <div className="kv-timeline-notice-row">
        {canOpenHistory ? (
          <button type="button" className="kv-timeline-notice-pill" onClick={showHistory} title={buttonTitle}>
            {pillContent}
          </button>
        ) : (
          <span className="kv-timeline-notice-pill" title={buttonTitle}>
            {pillContent}
          </span>
        )}
        {abnormalStatus && (
          <span className="kv-timeline-notice-status" data-tone={failed ? 'danger' : undefined}>
            · {abnormalStatus}
          </span>
        )}
        {canQuote && conversationId && messageId && (
          <span className="kv-timeline-notice-side">
            <IconButton
              size="xs"
              variant="ghost"
              label={zh ? '引用这条私聊消息' : 'Quote this private message'}
              onClick={() => updateComposerDraft(draftKey(conversationId), draft => ({
                ...draft,
                botDirectReply: { messageId, label: quoteSubject ? `${name} · ${quoteSubject}` : title },
              }))}
            >
              <TextQuote size={13} aria-hidden="true" />
            </IconButton>
          </span>
        )}
      </div>
      {failed && (
        <div className="kv-timeline-notice-detail" data-tone="danger">
          {message?.error && <span>{message.error}</span>}
          {canOpenHistory && (
            <Button size="sm" variant="ghost" onClick={showHistory}>
              {message?.deliveryState === 'needs_topic'
                ? (zh ? '选择接收话题' : 'Choose receiving topic')
                : turnFailed && !message?.canRetry
                  ? (zh ? '查看往来' : 'View exchange')
                  : (zh ? '查看并重试' : 'Review and retry')}
            </Button>
          )}
        </div>
      )}
    </div>
  )
}

function useDirectParticipants(target: BotDirectHistoryTarget) {
  const zh = useLang() === 'zh'
  const { bots } = useBotsSnapshot()
  const owner = findBotById(bots, target.botId)
  const peer = resolveBotByRef(bots, { id: target.peerBotId, name: target.peerName })
  const ownerName = owner?.name || (zh ? '当前数字员工' : 'Current Bot')
  const peerName = peer?.name || target.peerName || (zh ? '数字员工' : 'Bot')
  return { owner, peer, ownerName, peerName, title: `${ownerName} ⇄ ${peerName}` }
}

export function BotDirectHistoryTitlebar({ children }: { children: ReactNode }) {
  const active = useContext(BotDirectHistoryContext)?.active
  return active ? <BotPairTitle target={active} /> : <>{children}</>
}

function BotPairTitle({ target }: { target: BotDirectHistoryTarget }) {
  const { owner, peer, ownerName, peerName, title } = useDirectParticipants(target)
  return <div className="kv-bot-direct-header" data-tauri-drag-region>
    <h2 className="kv-bot-direct-pair" title={title} aria-label={title}>
      {owner ? <BotAvatar avatar={owner.avatar} color={owner.color} size={21} /> : <Bot size={18} />}
      <span className="truncate">{ownerName}</span>
      <ArrowLeftRight size={14} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
      {peer ? <BotAvatar avatar={peer.avatar} color={peer.color} size={21} /> : <Bot size={18} />}
      <span className="truncate">{peerName}</span>
    </h2>
  </div>
}

function BotDirectChat({ target, onClose }: { target: BotDirectHistoryTarget; onClose: () => void }) {
  const zh = useLang() === 'zh'
  const { owner, peer, ownerName, peerName, title } = useDirectParticipants(target)
  const closeRef = useRef<HTMLButtonElement>(null)
  useLayoutEffect(() => {
    closeRef.current?.focus({ preventScroll: true })
  }, [])

  return (
    <section className="kv-bot-direct-chat chat-themed-surface" aria-label={title}
      onKeyDown={event => {
        if (event.key === 'Escape' && !event.defaultPrevented) {
          event.preventDefault()
          event.stopPropagation()
          onClose()
        }
      }}>
      <BotDirectTranscript target={target} owner={owner} peer={peer} ownerName={ownerName} peerName={peerName} />
      <footer className="kv-bot-direct-footer">
        <Button ref={closeRef} onClick={onClose} variant="chat-return" aria-keyshortcuts="Escape">
          <ArrowLeft aria-hidden="true" />
          {zh ? '关闭聊天' : 'Close chat'}
          <kbd aria-hidden="true">Esc</kbd>
        </Button>
      </footer>
    </section>
  )
}

function BotDirectTranscript({ target, owner, peer, ownerName, peerName }: {
  target: BotDirectHistoryTarget
  owner?: BotSummary
  peer?: BotSummary
  ownerName: string
  peerName: string
}) {
  const lang = useLang()
  const zh = lang === 'zh'
  const history = useContext(BotDirectHistoryContext)
  const { botId, peerBotId, messageId } = target
  const [messages, setMessages] = useState<BotDirectMessage[]>()
  const [error, setError] = useState('')
  const viewportRef = useRef<HTMLDivElement>(null)
  const articleRefs = useRef(new Map<string, HTMLElement>())
  const positioned = useRef(false)
  const request = useRef(0)

  const load = useCallback(async () => {
    const revision = ++request.current
    const query = { botId, peerBotId, limit: HISTORY_LIMIT }
    try {
      let page = await api.botDirectPage(query)
      if (revision !== request.current) return
      // An older receipt should still open the message the user clicked.
      if (messageId && !page.messages.some(row => row.messageId === messageId)) {
        page = await api.botDirectPage({ ...query, messageId })
      }
      if (revision === request.current) {
        setMessages(page.messages)
        setError('')
      }
    } catch (reason) {
      if (revision === request.current) setError(botErrorMessage(reason))
    }
  }, [botId, peerBotId, messageId])

  useEffect(() => {
    let disposed = false
    const pendingRequest = request
    const subscription = api.onBotDirectMessageChanged(() => { if (!disposed) void load() })
    void subscription.catch(() => {}).then(() => { if (!disposed) void load() })
    return () => {
      disposed = true
      pendingRequest.current++
      void subscription.then(unlisten => unlisten()).catch(() => {})
    }
  }, [load])

  useLayoutEffect(() => {
    const scroll = viewportRef.current
    if (!scroll || !messages?.length || positioned.current) return
    positioned.current = true
    const row = messageId && articleRefs.current.get(messageId)
    scroll.scrollTop = row
      ? row.offsetTop - Math.max(0, (scroll.clientHeight - row.offsetHeight) / 2)
      : scroll.scrollHeight
  }, [messages, messageId])

  const formatter = useMemo(() => new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en', {
    month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit',
  }), [zh])

  return <div ref={viewportRef} tabIndex={-1} className="kv-bot-direct-transcript custom-scrollbar" aria-busy={!messages && !error}>
    {!messages && !error && <p className="kv-bot-direct-empty" role="status">{zh ? '正在读取私聊…' : 'Loading private messages…'}</p>}
    {error && <div className="kv-bot-direct-empty" role="alert">
      <p className="text-[var(--danger)]">{error}</p>
      <Button size="sm" variant="ghost" className="mt-2" onClick={() => void load()}>{zh ? '重新读取' : 'Reload'}</Button>
    </div>}
    {messages?.length === 0 && <p className="kv-bot-direct-empty">
      {zh ? '暂无私聊消息。' : 'No private messages yet.'}
    </p>}
    {messages?.map(message => {
      const sent = message.senderBotId === botId
      const sender = sent ? ownerName : peerName
      const author = sent ? owner : peer
      const recipient = sent ? peerName : ownerName
      const focused = message.messageId === messageId
      const date = new Date(message.createdAt * 1000)
      const turnFailed = message.deliveryState === 'delivered' && !message.hasReply && Boolean(message.error)
      const failed = message.deliveryState === 'needs_topic' || message.deliveryState === 'failed' || turnFailed
      const recoverable = message.deliveryState === 'needs_topic' || message.deliveryState === 'failed' || Boolean(message.canRetry)
      const kindLabel = kindBadgeLabel(message.kind, zh)
      const showReplyTopic = Boolean(message.replyTo) && Boolean(message.subject)
      return <article
        key={message.messageId}
        ref={node => {
          if (node) articleRefs.current.set(message.messageId, node)
          else articleRefs.current.delete(message.messageId)
        }}
        tabIndex={-1}
        aria-current={focused ? 'true' : undefined}
        className="kv-bot-direct-message"
        data-sent={sent || undefined}
        data-recovering={(sent && recoverable) || undefined}
      >
        <span className="kv-bot-direct-avatar" aria-hidden="true">
          {author ? <BotAvatar avatar={author.avatar} color={author.color} size={26} /> : <Bot size={18} />}
        </span>
        <div className="kv-bot-direct-message-content">
          <div className="kv-bot-direct-meta">
            <span className="font-semibold text-[var(--text)] [overflow-wrap:anywhere]">{sender}</span>
            {kindLabel && <span className="kv-bot-direct-kind">{kindLabel}</span>}
            <time dateTime={date.toISOString()}>{formatter.format(date)}</time>
          </div>
          <div className="kv-bot-direct-bubble">
            {message.subject && !message.replyTo && <h3 className="kv-bot-direct-subject">{message.subject}</h3>}
            {showReplyTopic && (
              <p className="kv-bot-direct-reply-subject">
                {zh ? `回复 · ${message.subject}` : `Re · ${message.subject}`}
              </p>
            )}
            <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{message.body}</p>
            {(sent || message.deliveryState === 'silent') && <p className={failed ? 'mt-2 [overflow-wrap:anywhere] text-xs text-[var(--danger)]' : 'mt-2 text-xs text-[var(--text-muted)]'}>
              {deliveryLabel(message, recipient, zh)}{failed && message.error && ` · ${message.error}`}
            </p>}
            {focused && message.deliveryState === 'delivered' && history?.openTopic
              && history.conversationId !== message.targetConversationId && (
              <Button size="sm" variant="ghost" className="mt-1" onClick={() => history.openTopic?.(message.targetConversationId, message.messageId)}>
                <ArrowUpRight size={13} aria-hidden="true" />
                {zh ? '打开接收话题' : 'Open receiving topic'}
              </Button>
            )}
            {sent && recoverable && (
              <BotDirectRecovery
                key={`${message.deliveryState}:${message.bindingVersion}:${message.roundFinished ? 1 : 0}`}
                botId={botId}
                message={message}
                onChanged={async () => {
                  const hadFocus = articleRefs.current.get(message.messageId)?.contains(document.activeElement)
                  await load()
                  if (hadFocus) {
                    queueMicrotask(() => {
                      const article = articleRefs.current.get(message.messageId)
                      if (article && !article.contains(document.activeElement)) {
                        article.focus({ preventScroll: true })
                      }
                    })
                  }
                }}
              />
            )}
          </div>
        </div>
      </article>
    })}
  </div>
}

function BotDirectRecovery({ botId, message, onChanged }: {
  botId: string
  message: BotDirectMessage
  onChanged: () => Promise<void>
}) {
  const lang = useLang()
  const zh = lang === 'zh'
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [topics, setTopics] = useState<BotReceivingTopic[]>()
  const [topicId, setTopicId] = useState('')
  const [choosing, setChoosing] = useState(false)
  const chooseBtnRef = useRef<HTMLButtonElement>(null)
  const selectRef = useRef<HTMLButtonElement>(null)
  const cancelBtnRef = useRef<HTMLButtonElement>(null)
  const focusTarget = useRef<'select' | 'choose' | null>(null)

  useLayoutEffect(() => {
    if (busy) return
    const target = focusTarget.current
    if (!target) return
    focusTarget.current = null
    if (target === 'select') {
      const el = topics && topics.length > 0 ? selectRef.current : cancelBtnRef.current
      el?.focus({ preventScroll: true })
    } else {
      chooseBtnRef.current?.focus({ preventScroll: true })
    }
  }, [busy, choosing, topics])

  const run = async (action: () => Promise<unknown>) => {
    setBusy(true)
    setError('')
    try { await action() }
    catch (reason) { setError(botErrorMessage(reason)) }
    finally { setBusy(false) }
  }
  const options = (topics ?? []).map(topic => {
    const title = displayConversationTitle(topic.title, lang) || (zh ? '新对话' : 'New chat')
    return {
      value: topic.id,
      label: topic.isHome ? `${zh ? '主对话' : 'Home Chat'} · ${title}` : title,
    }
  })
  const canRetry = message.deliveryState === 'failed' || Boolean(message.canRetry)
  return <div className="kv-bot-direct-recovery mt-2.5 flex w-full flex-wrap items-center gap-2 text-left">
    {canRetry && <Button size="sm" disabled={busy} onClick={() => void run(async () => {
      await api.botDirectRetry(botId, message.messageId)
      await onChanged()
    })}>{zh ? '重试' : 'Retry'}</Button>}
    {message.deliveryState === 'needs_topic' && !choosing && <Button ref={chooseBtnRef} size="sm" disabled={busy} onClick={() => void run(async () => {
      const conversations = await api.botDirectReceivingTopics(message.recipientBotId)
      setTopics(conversations.filter(conversation => conversation.id !== message.targetConversationId))
      focusTarget.current = 'select'
      setChoosing(true)
    })}>{zh ? '选择接收话题' : 'Choose receiving topic'}</Button>}
    {choosing && <div className="flex w-full min-w-0 flex-col gap-2">
      <Select
        ref={selectRef}
        className="w-full min-w-0"
        menuMinWidth={240}
        value={topicId}
        onChange={setTopicId}
        disabled={busy}
        ariaLabel={zh ? '接收话题' : 'Receiving topic'}
        placeholder={zh ? '选择接收话题' : 'Choose receiving topic'}
        options={options}
      />
      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" variant="primary" disabled={busy || !topicId} onClick={() => void run(async () => {
          await api.botDirectRebind(botId, message.messageId, topicId, message.bindingVersion)
          await onChanged()
        })}>{zh ? '重新投递' : 'Deliver to this topic'}</Button>
        <Button ref={cancelBtnRef} size="sm" variant="ghost" disabled={busy} onClick={() => {
          focusTarget.current = 'choose'
          setChoosing(false)
        }}>{zh ? '取消' : 'Cancel'}</Button>
      </div>
      {topics?.length === 0 && <p className="text-xs text-[var(--text-muted)]">{zh ? '暂无可用接收话题。' : 'No receiving topics are available.'}</p>}
    </div>}
    {error && <p className="basis-full [overflow-wrap:anywhere] text-xs text-[var(--danger)]" role="alert">{error}</p>}
  </div>
}
