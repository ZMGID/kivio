import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowLeft,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  CornerDownLeft,
  Link2,
  MessageCircleQuestion,
  RotateCcw,
  Square,
  TextQuote,
  Trash2,
  X,
} from 'lucide-react'
import { i18n, type Lang } from '../../components/i18n'
import { Button, IconButton } from '../../components/Button'
import { copyToClipboard } from '../../utils/clipboard'
import { chatApi, type SideAskTurnInput } from '../api'
import { ChatMarkdown } from '../ChatMarkdown'
import { insertIntoComposer } from '../composerInsert'
import { ModelSelector } from '../ModelSelector'
import { isMac } from '../platform'
import {
  applySideAskStreamEvent,
  bindSideAskRequest,
  createEmptySideAskSession,
  ensureSideAskStreamListener,
  getOrCreateSideAskSession,
  hasBoundSideAskRequest,
  sideAskSessionKeyFor,
  unbindSideAskRequest,
  updateSideAskSession,
  useSideAskSession,
  type DockSideAskRequest,
  type SideAskMessage,
} from './sideAskStore'

export type { DockSideAskRequest, SideAskMessage } from './sideAskStore'

function deriveSideAskTitle(messages: readonly SideAskMessage[], pendingQuote: string | null, fallback: string): string {
  const firstUser = messages.find((m) => m.role === 'user')
  const raw = firstUser?.content.trim() || firstUser?.quotedText?.trim() || pendingQuote?.trim() || ''
  if (!raw) return fallback
  const singleLine = raw.replace(/\s+/g, ' ')
  return singleLine.length > 26 ? `${singleLine.slice(0, 26)}…` : singleLine
}

function buildBringBackSummary(messages: readonly SideAskMessage[], lang: Lang): string {
  const completedAssistants = messages.filter(
    (m) => m.role === 'assistant' && !m.streaming && !m.error && m.content.trim().length > 0,
  )
  if (completedAssistants.length === 0) return ''
  // 单轮或多轮时，以最后一条完整结论为主，附带紧邻用户问题便于主对话理解上下文。
  const lastAssistant = completedAssistants[completedAssistants.length - 1]
  const lastIdx = messages.lastIndexOf(lastAssistant)
  const prevUser = lastIdx > 0 && messages[lastIdx - 1]?.role === 'user' ? messages[lastIdx - 1] : null
  const answer = lastAssistant.content.trim()
  if (!prevUser?.content.trim()) return answer
  const qLabel = lang === 'en' ? 'Side question' : '旁路提问'
  const aLabel = lang === 'en' ? 'Conclusion' : '结论'
  const sep = lang === 'en' ? ': ' : '：'
  const blockSep = lang === 'en' ? ':' : '：'
  return `${qLabel}${sep}${prevUser.content.trim()}\n\n${aLabel}${blockSep}\n${answer}`
}

function ReasoningBlock({
  reasoning,
  streaming,
  hasContent,
  lang,
}: {
  reasoning: string
  streaming?: boolean
  hasContent: boolean
  lang: Lang
}) {
  const t = i18n[lang]
  const [manualExpanded, setManualExpanded] = useState<boolean | null>(null)
  const expanded = manualExpanded ?? Boolean(streaming && !hasContent)

  return (
    <div className="kv-side-ask__reasoning">
      <button
        type="button"
        onClick={() => setManualExpanded(!expanded)}
        aria-expanded={expanded}
        className="kv-side-ask__reasoning-trigger"
      >
        {expanded ? <ChevronDown size={13} strokeWidth={1.85} /> : <ChevronRight size={13} strokeWidth={1.85} />}
        <span className={streaming && !hasContent ? 'reasoning-shimmer-text' : ''}>
          {streaming && !hasContent ? t.sideAskThinking : t.sideAskReasoningTitle}
        </span>
      </button>
      {expanded && (
        <div className="kv-side-ask__reasoning-body">
          <ChatMarkdown content={reasoning} variant="reasoning" />
        </div>
      )}
    </div>
  )
}

interface SideAskPanelProps {
  active: boolean
  lang: Lang
  conversationId: string | null
  defaultProviderId: string
  defaultModel: string
  request: DockSideAskRequest
  /** 消费完单次划词/快捷键请求后通知宿主清空，防止面板卸载重挂或切会话时重放旧引用。 */
  onRequestHandled?: (nonce: number) => void
  /** Bot 对话中临时切入旁路提问时，提供一键返回 Bot 主页的入口。 */
  onBack?: () => void
}

export const SideAskPanel = memo(function SideAskPanel({
  active,
  lang,
  conversationId,
  defaultProviderId,
  defaultModel,
  request,
  onRequestHandled,
  onBack,
}: SideAskPanelProps) {
  const t = i18n[lang]
  const sessionKey = sideAskSessionKeyFor(conversationId)
  const session = useSideAskSession(sessionKey)
  const scrollRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const stickToBottomRef = useRef(true)
  const lastHandledNonceRef = useRef(0)
  const broughtBackTimerRef = useRef<number | null>(null)
  const copiedTimerRef = useRef<number | null>(null)
  const [copiedId, setCopiedId] = useState<string | null>(null)
  const [broughtBack, setBroughtBack] = useState(false)

  const effectiveProviderId = session.providerId ?? defaultProviderId
  const effectiveModel = session.model ?? defaultModel
  const isStreaming = session.activeRequestId !== null

  useEffect(() => {
    void ensureSideAskStreamListener()
  }, [])

  // 切换主对话会话时复位滚动跟随状态并清理临时提示定时器。
  useEffect(() => {
    stickToBottomRef.current = true
    setBroughtBack(false)
    if (broughtBackTimerRef.current !== null) {
      window.clearTimeout(broughtBackTimerRef.current)
      broughtBackTimerRef.current = null
    }
    return () => {
      if (broughtBackTimerRef.current !== null) {
        window.clearTimeout(broughtBackTimerRef.current)
        broughtBackTimerRef.current = null
      }
      if (copiedTimerRef.current !== null) {
        window.clearTimeout(copiedTimerRef.current)
        copiedTimerRef.current = null
      }
    }
  }, [sessionKey])

  // 处理来自划词浮条或全局快捷键的旁路提问请求。
  useEffect(() => {
    if (!request || request.nonce === lastHandledNonceRef.current) return
    lastHandledNonceRef.current = request.nonce
    if (request.quote) {
      updateSideAskSession(sessionKey, (prev) => ({
        ...prev,
        pendingQuote: request.quote ?? null,
        sourceMessageId: request.sourceMessageId ?? prev.sourceMessageId,
      }))
    }
    onRequestHandled?.(request.nonce)
    const raf = window.requestAnimationFrame(() => {
      textareaRef.current?.focus({ preventScroll: true })
    })
    return () => window.cancelAnimationFrame(raf)
  }, [onRequestHandled, request, sessionKey])

  // 面板激活且聚焦为空时把焦点放到输入框。
  useEffect(() => {
    if (!active) return
    const timer = window.requestAnimationFrame(() => {
      if (document.activeElement === document.body) {
        textareaRef.current?.focus({ preventScroll: true })
      }
    })
    return () => window.cancelAnimationFrame(timer)
  }, [active])

  // 自适应输入框高度。
  useEffect(() => {
    const el = textareaRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 136)}px`
  }, [session.draft])

  // 新内容到达时若用户在底部则自动跟随滚动。
  const lastMsg = session.messages[session.messages.length - 1]
  const streamSignature = `${session.messages.length}:${lastMsg?.content.length ?? 0}:${lastMsg?.reasoning?.length ?? 0}`
  useEffect(() => {
    if (!stickToBottomRef.current) return
    const el = scrollRef.current
    if (!el) return
    el.scrollTop = el.scrollHeight
  }, [streamSignature, sessionKey])

  const handleScroll = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight
    stickToBottomRef.current = distance < 48
  }, [])

  const quickPrompts = useMemo(() => ([
    { id: 'explain', label: t.sideAskQuickExplain, prompt: t.sideAskQuickExplainPrompt },
    { id: 'example', label: t.sideAskQuickExample, prompt: t.sideAskQuickExamplePrompt },
    { id: 'translate', label: t.sideAskQuickTranslate, prompt: t.sideAskQuickTranslatePrompt },
    { id: 'summary', label: t.sideAskQuickSummary, prompt: t.sideAskQuickSummaryPrompt },
  ]), [t])

  const submitQuestion = useCallback(async (overrideQuestion?: string, retryFromHistory?: SideAskMessage[]) => {
    const current = getOrCreateSideAskSession(sessionKey)
    if (current.activeRequestId) return

    const questionText = (overrideQuestion ?? current.draft).trim()
    const quoteToUse = retryFromHistory ? null : current.pendingQuote?.trim() || null
    if (!retryFromHistory && !questionText && !quoteToUse) return

    stickToBottomRef.current = true

    const requestId = `side-ask-${crypto.randomUUID()}`
    const assistantId = `sa-asst-${crypto.randomUUID()}`

    let baseMessages: SideAskMessage[]
    if (retryFromHistory) {
      baseMessages = retryFromHistory
    } else {
      const userMessage: SideAskMessage = {
        id: `sa-user-${crypto.randomUUID()}`,
        role: 'user',
        content: questionText,
        ...(quoteToUse ? { quotedText: quoteToUse } : {}),
      }
      baseMessages = [...current.messages, userMessage]
    }

    const assistantPlaceholder: SideAskMessage = {
      id: assistantId,
      role: 'assistant',
      content: '',
      streaming: true,
    }

    bindSideAskRequest(requestId, sessionKey, assistantId)
    updateSideAskSession(sessionKey, (prev) => ({
      ...prev,
      messages: [...baseMessages, assistantPlaceholder],
      pendingQuote: retryFromHistory ? prev.pendingQuote : null,
      draft: overrideQuestion !== undefined || retryFromHistory ? prev.draft : '',
      activeRequestId: requestId,
    }))

    const turns: SideAskTurnInput[] = baseMessages
      .filter((msg) => msg.role === 'user' || (msg.role === 'assistant' && !msg.error && msg.content.trim().length > 0))
      .map((msg) => ({
        role: msg.role,
        content: msg.content,
        ...(msg.quotedText ? { quotedText: msg.quotedText } : {}),
      }))

    try {
      await ensureSideAskStreamListener()
      if (!hasBoundSideAskRequest(requestId)) return
      const result = await chatApi.sideAskStream({
        requestId,
        conversationId,
        includeConversationContext: current.includeContext,
        sourceMessageId: current.sourceMessageId,
        providerId: current.providerId ?? (defaultProviderId || null),
        model: current.model ?? (defaultModel || null),
        messages: turns,
      })

      if (hasBoundSideAskRequest(requestId)) {
        applySideAskStreamEvent({
          requestId,
          kind: 'done',
          reason: result.reason,
          full: result.content,
          reasoning: result.reasoning,
          providerId: result.providerId,
          model: result.model,
        })
      }
    } catch (err) {
      const message = typeof err === 'string'
        ? err
        : err instanceof Error
          ? err.message
          : t.sideAskFailedFallback
      if (hasBoundSideAskRequest(requestId)) {
        applySideAskStreamEvent({
          requestId,
          kind: 'done',
          reason: 'error',
          error: message,
        })
      }
    }
  }, [conversationId, defaultModel, defaultProviderId, sessionKey, t.sideAskFailedFallback])

  const handleStop = useCallback(() => {
    const activeId = getOrCreateSideAskSession(sessionKey).activeRequestId
    if (!activeId) return
    void chatApi.cancelSideAsk(activeId)
  }, [sessionKey])

  const handleClear = useCallback(() => {
    const activeId = getOrCreateSideAskSession(sessionKey).activeRequestId
    if (activeId) {
      unbindSideAskRequest(activeId)
      void chatApi.cancelSideAsk(activeId)
    }
    updateSideAskSession(sessionKey, (prev) => ({
      ...createEmptySideAskSession(),
      includeContext: prev.includeContext,
      providerId: prev.providerId,
      model: prev.model,
    }))
  }, [sessionKey])

  const handleRetryLast = useCallback(() => {
    const current = getOrCreateSideAskSession(sessionKey)
    if (current.activeRequestId || current.messages.length === 0) return
    const last = current.messages[current.messages.length - 1]
    const history = last.role === 'assistant'
      ? current.messages.slice(0, -1)
      : current.messages
    if (history.length === 0) return
    void submitQuestion(undefined, history)
  }, [sessionKey, submitQuestion])

  const handleCopy = useCallback(async (msg: SideAskMessage) => {
    if (!msg.content) return
    await copyToClipboard(msg.content)
    if (copiedTimerRef.current !== null) {
      window.clearTimeout(copiedTimerRef.current)
    }
    setCopiedId(msg.id)
    copiedTimerRef.current = window.setTimeout(() => {
      copiedTimerRef.current = null
      setCopiedId((current) => (current === msg.id ? null : current))
    }, 1500)
  }, [])

  const handleQuoteToMainChat = useCallback((content: string) => {
    const trimmed = content.trim()
    if (!trimmed) return
    insertIntoComposer(trimmed)
  }, [])

  const canBringBack = useMemo(
    () => session.messages.some((m) => m.role === 'assistant' && !m.streaming && !m.error && m.content.trim().length > 0),
    [session.messages],
  )

  const handleBringBack = useCallback(() => {
    const summary = buildBringBackSummary(getOrCreateSideAskSession(sessionKey).messages, lang)
    if (!summary) return
    insertIntoComposer(summary)
    if (broughtBackTimerRef.current !== null) {
      window.clearTimeout(broughtBackTimerRef.current)
    }
    setBroughtBack(true)
    broughtBackTimerRef.current = window.setTimeout(() => {
      broughtBackTimerRef.current = null
      setBroughtBack(false)
    }, 1500)
  }, [lang, sessionKey])

  const headerTitle = useMemo(
    () => deriveSideAskTitle(session.messages, session.pendingQuote, t.dockTabSideAsk),
    [session.messages, session.pendingQuote, t.dockTabSideAsk],
  )
  const shortcutHint = isMac ? '⌘E' : 'Ctrl+E'
  const canClear = session.messages.length > 0 || Boolean(session.pendingQuote)
  const canSend = !isStreaming && (session.draft.trim().length > 0 || Boolean(session.pendingQuote?.trim()))

  return (
    <section
      className="kv-side-ask"
      aria-label={t.dockTabSideAsk}
    >
      {/* 极简 36px 单行标题栏：左标题，右「带回主对话」与清空 */}
      <header className="kv-side-ask__header">
        <div className="kv-side-ask__header-left">
          {onBack && (
            <IconButton
              label={t.sideAskBack}
              size="xs"
              variant="ghost"
              onClick={onBack}
            >
              <ArrowLeft size={13} />
            </IconButton>
          )}
          <h2 className="kv-side-ask__title" title={headerTitle}>
            {headerTitle}
          </h2>
        </div>
        <div className="kv-side-ask__header-right">
          <button
            type="button"
            disabled={!canBringBack}
            title={canBringBack ? t.sideAskBringBackHint : t.sideAskBringBackDisabledHint}
            onClick={handleBringBack}
            className={`kv-side-ask__header-action${broughtBack ? ' is-done' : ''}`}
          >
            {broughtBack ? <Check size={12} strokeWidth={2.2} aria-hidden="true" /> : <CornerDownLeft size={12} strokeWidth={1.9} aria-hidden="true" />}
            <span>{broughtBack ? t.sideAskBroughtBack : t.sideAskBringBack}</span>
          </button>
          <IconButton
            label={t.sideAskClear}
            size="xs"
            variant="ghost"
            disabled={!canClear}
            onClick={handleClear}
          >
            <Trash2 size={13} />
          </IconButton>
        </div>
      </header>

      {/* 纯净对话画布：安静留白 + 克制排版 */}
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        className="kv-side-ask__scroll custom-scrollbar"
      >
        {session.messages.length === 0 ? (
          <div className="kv-side-ask__empty">
            <MessageCircleQuestion size={18} strokeWidth={1.6} className="kv-side-ask__empty-icon" aria-hidden="true" />
            <p className="kv-side-ask__empty-title">{t.sideAskEmptyTitle}</p>
            <p className="kv-side-ask__empty-desc">
              {t.sideAskEmptySubtitle}
              {!session.pendingQuote && (
                <kbd className="kv-side-ask__kbd">{shortcutHint}</kbd>
              )}
            </p>
            {session.pendingQuote && (
              <div className="kv-side-ask__quick-row">
                {quickPrompts.map(({ id, label, prompt }) => (
                  <button
                    key={id}
                    type="button"
                    onClick={() => void submitQuestion(prompt)}
                    className="kv-side-ask__quick-chip"
                  >
                    {label}
                  </button>
                ))}
              </div>
            )}
          </div>
        ) : (
          <div className="kv-side-ask__thread">
            {session.messages.map((msg, idx) => {
              const isLastAssistant = msg.role === 'assistant' && idx === session.messages.length - 1
              if (msg.role === 'user') {
                return (
                  <div key={msg.id} className="kv-side-ask__user-row">
                    <div className="kv-side-ask__user-bubble chat-user-bubble">
                      {msg.quotedText && (
                        <div className="kv-side-ask__msg-quote" title={msg.quotedText}>
                          {msg.quotedText}
                        </div>
                      )}
                      <div className="kv-side-ask__user-text">
                        {msg.content || t.sideAskDefaultQuoteQuestion}
                      </div>
                    </div>
                  </div>
                )
              }

              return (
                <div key={msg.id} className="kv-side-ask__assistant">
                  {msg.reasoning && (
                    <ReasoningBlock
                      reasoning={msg.reasoning}
                      streaming={msg.streaming}
                      hasContent={msg.content.length > 0}
                      lang={lang}
                    />
                  )}
                  {msg.content ? (
                    <ChatMarkdown content={msg.content} variant="lens" />
                  ) : msg.streaming ? (
                    <div className="kv-side-ask__thinking">
                      <span className="kv-side-ask__pulse-dots" aria-hidden="true">
                        <span />
                        <span />
                        <span />
                      </span>
                      <span className="reasoning-shimmer-text">{t.sideAskThinking}</span>
                    </div>
                  ) : null}
                  {msg.cancelled && (
                    <p className="kv-side-ask__stopped">{t.sideAskStopped}</p>
                  )}
                  {msg.error && (
                    <div className="kv-side-ask__error">
                      <span className="min-w-0 flex-1 break-words">{msg.error}</span>
                      {isLastAssistant && !isStreaming && (
                        <Button size="sm" variant="ghost" onClick={handleRetryLast}>
                          {t.sideAskRetry}
                        </Button>
                      )}
                    </div>
                  )}
                  {!msg.streaming && (msg.content || (msg.cancelled && isLastAssistant && !isStreaming && !msg.error)) && (
                    <div className="kv-side-ask__actions">
                      {msg.content && (
                        <IconButton
                          label={copiedId === msg.id ? t.sideAskCopied : t.sideAskCopy}
                          size="xs"
                          variant="ghost"
                          onClick={() => void handleCopy(msg)}
                        >
                          {copiedId === msg.id ? <Check size={12} /> : <Copy size={12} />}
                        </IconButton>
                      )}
                      {isLastAssistant && !isStreaming && !msg.error && (
                        <IconButton
                          label={t.sideAskRetry}
                          size="xs"
                          variant="ghost"
                          onClick={handleRetryLast}
                        >
                          <RotateCcw size={12} />
                        </IconButton>
                      )}
                      {msg.content && (
                        <button
                          type="button"
                          onClick={() => handleQuoteToMainChat(msg.content)}
                          className="kv-side-ask__quote-back"
                        >
                          <CornerDownLeft size={11} strokeWidth={2} aria-hidden="true" />
                          <span>{t.sideAskQuoteToMain}</span>
                        </button>
                      )}
                    </div>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </div>

      {/* 嵌入式底部输入卡：与主聊天输入框同构（引用卡片 → 编辑区 → 模型与上下文工具栏 + 发送圆钮） */}
      <div className="kv-side-ask__composer-wrap">
        <div className="kv-side-ask__composer chat-composer-shell">
          {session.pendingQuote && (
            <div className="kv-side-ask__composer-quote-block">
              {session.messages.length > 0 && !session.draft.trim() && !isStreaming && (
                <div className="kv-side-ask__inline-chips">
                  {quickPrompts.map(({ id, label, prompt }) => (
                    <button
                      key={id}
                      type="button"
                      onClick={() => void submitQuestion(prompt)}
                      className="kv-side-ask__quick-chip kv-side-ask__quick-chip--sm"
                    >
                      {label}
                    </button>
                  ))}
                </div>
              )}
              <div className="kv-quote-chip kv-side-ask__quote-chip">
                <TextQuote size={13} className="kv-quote-chip-icon" aria-hidden="true" />
                <span className="kv-quote-chip-text" title={session.pendingQuote}>
                  {session.pendingQuote}
                </span>
                <button
                  type="button"
                  aria-label={t.sideAskRemoveQuote}
                  className="kv-quote-chip-remove"
                  onClick={() => updateSideAskSession(sessionKey, (prev) => ({ ...prev, pendingQuote: null, sourceMessageId: null }))}
                >
                  <X size={12} />
                </button>
              </div>
            </div>
          )}

          <textarea
            ref={textareaRef}
            rows={1}
            value={session.draft}
            onChange={(e) => {
              const next = e.target.value
              updateSideAskSession(sessionKey, (prev) => ({ ...prev, draft: next }))
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return
              if (e.key === 'Enter' && !e.shiftKey) {
                e.preventDefault()
                if (canSend) void submitQuestion()
              }
            }}
            placeholder={session.pendingQuote ? t.sideAskPlaceholderWithQuote : t.sideAskPlaceholder}
            aria-label={t.sideAskInputLabel}
            className="kv-side-ask__textarea custom-scrollbar"
          />

          <div className="kv-side-ask__composer-footer">
            <div className="kv-side-ask__composer-tools">
              <div className="kv-side-ask__model-slot">
                <ModelSelector
                  portal
                  currentProviderId={effectiveProviderId}
                  currentModel={effectiveModel}
                  onModelChange={(providerId, model) => {
                    updateSideAskSession(sessionKey, (prev) => ({ ...prev, providerId, model }))
                  }}
                />
              </div>
              {conversationId && (
                <button
                  type="button"
                  aria-pressed={session.includeContext}
                  title={session.includeContext ? t.sideAskContextOnHint : t.sideAskContextOffHint}
                  onClick={() => updateSideAskSession(sessionKey, (prev) => ({ ...prev, includeContext: !prev.includeContext }))}
                  className={`kv-side-ask__ctx-btn${session.includeContext ? ' is-active' : ''}`}
                >
                  <Link2 size={12} strokeWidth={1.9} aria-hidden="true" />
                  <span>{t.sideAskContextToggle}</span>
                </button>
              )}
            </div>

            {isStreaming ? (
              <button
                type="button"
                aria-label={t.sideAskStop}
                title={t.sideAskStop}
                onClick={handleStop}
                className="kv-side-ask__stop-btn"
              >
                <Square size={10} fill="currentColor" />
              </button>
            ) : (
              <button
                type="button"
                aria-label={t.sideAskSend}
                title={t.sideAskSend}
                disabled={!canSend}
                onClick={() => void submitQuestion()}
                className={`chat-composer-send kv-side-ask__send-btn${canSend ? ' is-ready' : ''}`}
              >
                <ArrowUp size={14} strokeWidth={1.9} />
              </button>
            )}
          </div>
        </div>
      </div>
    </section>
  )
})
