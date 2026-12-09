import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  CornerDownLeft,
  Link2,
  MessageCircleQuestion,
  Quote,
  RotateCcw,
  Sparkles,
  Square,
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
    <div className="mb-2 rounded-lg border border-[var(--theme-surface-border)] bg-[color-mix(in_srgb,var(--text)_2.5%,transparent)]">
      <button
        type="button"
        onClick={() => setManualExpanded(!expanded)}
        aria-expanded={expanded}
        className="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-[11.5px] font-medium text-[var(--text-muted)] hover:text-[var(--text)]"
      >
        {expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        <span>{streaming && !hasContent ? t.sideAskThinking : t.sideAskReasoningTitle}</span>
      </button>
      {expanded && (
        <div className="border-t border-[var(--theme-surface-border)] px-2.5 py-2">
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
}

export const SideAskPanel = memo(function SideAskPanel({
  active,
  lang,
  conversationId,
  defaultProviderId,
  defaultModel,
  request,
}: SideAskPanelProps) {
  const t = i18n[lang]
  const sessionKey = sideAskSessionKeyFor(conversationId)
  const session = useSideAskSession(sessionKey)
  const scrollRef = useRef<HTMLDivElement>(null)
  const textareaRef = useRef<HTMLTextAreaElement>(null)
  const stickToBottomRef = useRef(true)
  const lastHandledNonceRef = useRef(0)
  const [copiedId, setCopiedId] = useState<string | null>(null)

  const effectiveProviderId = session.providerId ?? defaultProviderId
  const effectiveModel = session.model ?? defaultModel
  const isStreaming = session.activeRequestId !== null

  useEffect(() => {
    ensureSideAskStreamListener()
  }, [])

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
    requestAnimationFrame(() => {
      textareaRef.current?.focus({ preventScroll: true })
    })
  }, [request, sessionKey])

  // 面板激活且聚焦为空时把焦点放到输入框，方便即开即问。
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
    el.style.height = `${Math.min(el.scrollHeight, 132)}px`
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

    ensureSideAskStreamListener()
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
      const result = await chatApi.sideAskStream({
        requestId,
        conversationId,
        includeConversationContext: current.includeContext,
        sourceMessageId: current.sourceMessageId,
        providerId: current.providerId ?? (defaultProviderId || null),
        model: current.model ?? (defaultModel || null),
        messages: turns,
      })

      // 如果底层未发射 done 事件（如预览模式 mock），以命令返回值收敛终态。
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
    setCopiedId(msg.id)
    window.setTimeout(() => {
      setCopiedId((current) => (current === msg.id ? null : current))
    }, 1500)
  }, [])

  const handleQuoteToMainChat = useCallback((content: string) => {
    const trimmed = content.trim()
    if (!trimmed) return
    insertIntoComposer(trimmed)
  }, [])

  const shortcutHint = isMac ? '⌘E' : 'Ctrl+E'
  const canClear = session.messages.length > 0 || Boolean(session.pendingQuote)
  const canSend = !isStreaming && (session.draft.trim().length > 0 || Boolean(session.pendingQuote?.trim()))

  return (
    <section
      className="flex min-h-0 flex-1 flex-col bg-transparent"
      aria-label={t.dockTabSideAsk}
    >
      {/* 顶部控制栏：模型选择 + 主对话上下文开关 + 清空 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--theme-surface-border)] px-3 py-1.5">
        <div className="min-w-0 flex-1 overflow-hidden">
          <ModelSelector
            portal
            currentProviderId={effectiveProviderId}
            currentModel={effectiveModel}
            onModelChange={(providerId, model) => {
              updateSideAskSession(sessionKey, (prev) => ({ ...prev, providerId, model }))
            }}
          />
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {conversationId && (
            <button
              type="button"
              aria-pressed={session.includeContext}
              title={session.includeContext ? t.sideAskContextOnHint : t.sideAskContextOffHint}
              onClick={() => updateSideAskSession(sessionKey, (prev) => ({ ...prev, includeContext: !prev.includeContext }))}
              className={`inline-flex h-7 items-center gap-1 rounded-full border px-2 text-[11.5px] font-medium transition-colors duration-[var(--kv-dur-fast)] ${
                session.includeContext
                  ? 'border-[color-mix(in_srgb,var(--accent)_35%,transparent)] bg-[color-mix(in_srgb,var(--accent)_10%,transparent)] text-[var(--accent)]'
                  : 'border-[var(--theme-surface-border)] bg-transparent text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
              }`}
            >
              <Link2 size={12} strokeWidth={2} aria-hidden="true" />
              <span>{t.sideAskContextToggle}</span>
            </button>
          )}
          <IconButton
            label={t.sideAskClear}
            size="sm"
            variant="ghost"
            disabled={!canClear}
            onClick={handleClear}
          >
            <Trash2 size={13} />
          </IconButton>
        </div>
      </div>

      {/* 消息列表 / 空态引导 */}
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        className="custom-scrollbar flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-3.5 py-3.5"
      >
        {session.messages.length === 0 ? (
          <div className="flex flex-1 flex-col items-center justify-center px-2 py-6 text-center">
            <div className="mb-3 flex h-10 w-10 items-center justify-center rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] text-[var(--accent)]">
              <MessageCircleQuestion size={19} strokeWidth={1.75} aria-hidden="true" />
            </div>
            <h3 className="text-[14px] font-semibold text-[var(--text)]">{t.sideAskEmptyTitle}</h3>
            <p className="mt-1.5 max-w-[260px] text-[12.5px] leading-relaxed text-[var(--text-muted)]">
              {t.sideAskEmptySubtitle}
            </p>
            {session.pendingQuote ? (
              <div className="mt-4 flex flex-wrap items-center justify-center gap-1.5">
                {quickPrompts.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => void submitQuestion(item.prompt)}
                    className="inline-flex items-center gap-1 rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-2.5 py-1 text-[12px] text-[var(--text)] transition-colors duration-[var(--kv-dur-fast)] hover:border-[color-mix(in_srgb,var(--accent)_40%,var(--theme-surface-border))] hover:bg-[var(--bg-hover)]"
                  >
                    <Sparkles size={11} className="text-[var(--accent)]" aria-hidden="true" />
                    <span>{item.label}</span>
                  </button>
                ))}
              </div>
            ) : (
              <div className="mt-4 inline-flex items-center gap-1.5 rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-3 py-1 text-[11.5px] text-[var(--text-muted)]">
                <span>{t.sideAskShortcutHint}</span>
                <kbd className="rounded border border-[var(--theme-surface-border)] bg-[var(--bg-hover)] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--text)]">
                  {shortcutHint}
                </kbd>
              </div>
            )}
          </div>
        ) : (
          session.messages.map((msg, idx) => {
            const isLastAssistant = msg.role === 'assistant' && idx === session.messages.length - 1
            if (msg.role === 'user') {
              return (
                <div key={msg.id} className="flex flex-col items-end">
                  <div className="max-w-[92%] rounded-2xl rounded-br-md border border-[var(--theme-surface-border)] bg-[var(--bg-hover)] px-3 py-2 text-[13px] leading-relaxed text-[var(--text)]">
                    {msg.quotedText && (
                      <div className="mb-1.5 border-l-2 border-[var(--accent)] pl-2 text-[11.5px] leading-snug text-[var(--text-muted)] line-clamp-3">
                        {msg.quotedText}
                      </div>
                    )}
                    <div className="whitespace-pre-wrap break-words">
                      {msg.content || t.sideAskDefaultQuoteQuestion}
                    </div>
                  </div>
                </div>
              )
            }

            return (
              <div key={msg.id} className="group flex flex-col items-start">
                <div className="w-full min-w-0">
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
                    <div className="flex items-center gap-1.5 py-1 text-[12.5px] text-[var(--text-muted)]">
                      <span className="inline-block h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--accent)]" />
                      <span>{t.sideAskThinking}</span>
                    </div>
                  ) : null}
                  {msg.cancelled && (
                    <p className="mt-1 text-[11.5px] text-[var(--text-muted)]">{t.sideAskStopped}</p>
                  )}
                  {msg.error && (
                    <div className="mt-1.5 flex items-start justify-between gap-2 rounded-xl border border-[color-mix(in_srgb,var(--danger)_30%,transparent)] bg-[color-mix(in_srgb,var(--danger)_7%,transparent)] px-3 py-2 text-[12px] text-[var(--danger)]">
                      <span className="min-w-0 flex-1 break-words">{msg.error}</span>
                      {isLastAssistant && !isStreaming && (
                        <Button size="sm" variant="ghost" onClick={handleRetryLast}>
                          {t.sideAskRetry}
                        </Button>
                      )}
                    </div>
                  )}
                  {!msg.streaming && (msg.content || (msg.error && isLastAssistant)) && (
                    <div className="mt-1.5 flex items-center gap-1 text-[var(--text-muted)]">
                      {msg.content && (
                        <>
                          <IconButton
                            label={copiedId === msg.id ? t.sideAskCopied : t.sideAskCopy}
                            size="sm"
                            variant="ghost"
                            onClick={() => void handleCopy(msg)}
                          >
                            {copiedId === msg.id ? <Check size={12} /> : <Copy size={12} />}
                          </IconButton>
                          <button
                            type="button"
                            onClick={() => handleQuoteToMainChat(msg.content)}
                            className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11.5px] text-[var(--text-muted)] transition-colors duration-[var(--kv-dur-fast)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
                          >
                            <CornerDownLeft size={11} aria-hidden="true" />
                            <span>{t.sideAskQuoteToMain}</span>
                          </button>
                        </>
                      )}
                      {isLastAssistant && !isStreaming && !msg.error && (
                        <IconButton
                          label={t.sideAskRetry}
                          size="sm"
                          variant="ghost"
                          onClick={handleRetryLast}
                        >
                          <RotateCcw size={12} />
                        </IconButton>
                      )}
                    </div>
                  )}
                </div>
              </div>
            )
          })
        )}
      </div>

      {/* 底部输入区：待发引用卡片 + 快捷提问 + 自适应输入框 */}
      <div className="shrink-0 border-t border-[var(--theme-surface-border)] px-3 pb-3 pt-2.5">
        {session.pendingQuote && (
          <div className="mb-2 flex flex-col gap-1.5">
            {session.messages.length > 0 && !session.draft.trim() && !isStreaming && (
              <div className="flex flex-wrap gap-1">
                {quickPrompts.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => void submitQuestion(item.prompt)}
                    className="inline-flex items-center gap-1 rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-2 py-0.5 text-[11px] text-[var(--text-muted)] transition-colors duration-[var(--kv-dur-fast)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
                  >
                    <span>{item.label}</span>
                  </button>
                ))}
              </div>
            )}
            <div className="kv-quote-chip">
              <Quote size={12} className="kv-quote-chip-icon" aria-hidden="true" />
              <div className="kv-quote-chip-text" title={session.pendingQuote}>
                {session.pendingQuote}
              </div>
              <button
                type="button"
                aria-label={t.sideAskRemoveQuote}
                className="kv-quote-chip-remove"
                onClick={() => updateSideAskSession(sessionKey, (prev) => ({ ...prev, pendingQuote: null }))}
              >
                <X size={12} />
              </button>
            </div>
          </div>
        )}

        <div className="flex flex-col rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-2.5 py-2 focus-within:border-[color-mix(in_srgb,var(--accent)_55%,var(--theme-surface-border))]">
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
            className="custom-scrollbar max-h-[132px] min-h-[24px] w-full resize-none border-0 bg-transparent text-[13px] leading-relaxed text-[var(--text)] outline-none placeholder:text-[var(--text-faint,var(--text-muted))]"
          />
          <div className="mt-1.5 flex items-center justify-between gap-2">
            <span className="truncate text-[11px] text-[var(--text-faint,var(--text-muted))]">
              {t.sideAskInputHint}
            </span>
            {isStreaming ? (
              <IconButton
                label={t.sideAskStop}
                size="sm"
                shape="circle"
                variant="default"
                onClick={handleStop}
              >
                <Square size={11} fill="currentColor" />
              </IconButton>
            ) : (
              <IconButton
                label={t.sideAskSend}
                size="sm"
                shape="circle"
                variant="default"
                disabled={!canSend}
                onClick={() => void submitQuestion()}
              >
                <ArrowUp size={13} strokeWidth={2.2} />
              </IconButton>
            )}
          </div>
        </div>
      </div>
    </section>
  )
})
