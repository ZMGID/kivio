import { useCallback, useEffect, useState } from 'react'
import { ExternalLink, History, Loader2, Radio, RefreshCw, Server, X } from 'lucide-react'
import {
  normalizePeerRelayMessage,
  normalizePeerRelaySnapshot,
  peerLinksApi,
  peerThreadRelayApi,
  type PeerRelayThreadMessage,
  type PeerThreadStreamEventPayload,
} from '../api/peerHandoffContracts'
import { ErrorNotice } from '../components/AppNotice'
import { notifyError } from '../components/appNoticeStore'
import { Button, IconButton } from '../components/Button'
import type { Lang } from '../components/i18n'
import {
  getSharedEnvironmentRegistry,
  useEnvironmentRuntimeSnapshot,
} from '../environment-runtime/public/index'
import { closePeerThreadViewer, usePeerThreadViewerTarget } from './peerThreadViewerStore'

/** 75s client silent-stream watchdog (server emits 15s keepalives + 60s upstream watchdog). */
const CLIENT_STREAM_WATCHDOG_MS = 75_000

interface LiveStreamEntry {
  readonly seq: number
  readonly eventType: string
  readonly summary: string
  readonly itemId: string | null
}

function summarizeStreamPayload(
  payload: PeerThreadStreamEventPayload,
  fallbackSeq: number,
): LiveStreamEntry | null {
  const item = payload.item
  if (item.kind === 'heartbeat' || item.kind === 'snapshot') return null
  if (item.kind === 'closed') {
    return {
      seq: fallbackSeq,
      eventType: 'closed',
      summary: item.reason || 'Stream closed',
      itemId: null,
    }
  }
  if (item.kind === 'delta') {
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: item.channel ? `delta.${item.channel}` : 'delta',
      summary: item.delta,
      itemId: item.messageId ?? null,
    }
  }
  if (item.kind === 'tool_update') {
    const toolObj =
      typeof item.tool === 'object' && item.tool !== null
        ? (item.tool as Record<string, unknown>)
        : null
    const toolId =
      typeof toolObj?.id === 'string'
        ? toolObj.id
        : typeof toolObj?.toolCallId === 'string'
          ? toolObj.toolCallId
          : item.messageId ?? null
    const toolName =
      typeof toolObj?.name === 'string'
        ? toolObj.name
        : typeof toolObj?.toolName === 'string'
          ? toolObj.toolName
          : 'tool'
    const toolStatus =
      typeof toolObj?.status === 'string' ? ` (${toolObj.status})` : ''
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: 'tool_update',
      summary: `${toolName}${toolStatus}`,
      itemId: toolId,
    }
  }
  if (item.kind === 'status_changed') {
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: 'status_changed',
      summary: item.response
        ? `${item.status}: ${item.response}`
        : item.error
          ? `${item.status}: ${item.error}`
          : item.status,
      itemId: null,
    }
  }
  if (item.kind === 'protocol_event') {
    return {
      seq: item.seq ?? fallbackSeq,
      eventType: 'protocol_event',
      summary:
        typeof item.event === 'string' ? item.event : JSON.stringify(item.event ?? {}),
      itemId: null,
    }
  }
  const seq = item.sequence ?? fallbackSeq
  const eventType = item.eventType ?? 'event'
  const summary =
    item.delta?.chunk ??
    item.message?.content ??
    item.error ??
    (item.status ? `${eventType}: ${item.status}` : eventType)
  const itemId = item.message?.toolCallId ?? item.message?.id ?? item.delta?.messageId ?? null
  return { seq, eventType, summary, itemId }
}

export function PeerThreadViewerDrawer({
  lang,
  onConnectedToInteract,
}: {
  lang: Lang
  onConnectedToInteract?: (environmentId: string, threadId: string) => void
}) {
  const zh = lang === 'zh'
  const target = usePeerThreadViewerTarget()
  const runtimeSnapshot = useEnvironmentRuntimeSnapshot()

  const [messages, setMessages] = useState<PeerRelayThreadMessage[]>([])
  const [hasMoreHistory, setHasMoreHistory] = useState(false)
  const [nextCursor, setNextCursor] = useState<string | null>(null)
  const [loadingHistory, setLoadingHistory] = useState(false)
  const [remoteTitle, setRemoteTitle] = useState<string | null>(null)

  const [liveEntries, setLiveEntries] = useState<LiveStreamEntry[]>([])
  const [streamPhase, setStreamPhase] = useState<'connecting' | 'live' | 'stale' | 'error'>(
    'connecting',
  )
  const [errorMessage, setErrorMessage] = useState<string | null>(null)
  const [expandedItems, setExpandedItems] = useState<Record<string, string>>({})
  const [connectingDirect, setConnectingDirect] = useState(false)
  const [reconnectNonce, setReconnectNonce] = useState(0)

  const loadHistoryPage = useCallback(
    async (cursor?: string | null) => {
      if (!target) return
      setLoadingHistory(true)
      try {
        const page = await peerThreadRelayApi.history({
          environmentId: target.environmentId,
          threadId: target.threadId,
          cursor,
          limit: 20,
        })
        setMessages((prev) => (cursor ? [...page.messages, ...prev] : [...page.messages]))
        setHasMoreHistory(page.hasMore)
        setNextCursor(page.nextCursor)
      } catch (error) {
        setErrorMessage(error instanceof Error ? error.message : String(error))
      } finally {
        setLoadingHistory(false)
      }
    },
    [target],
  )

  useEffect(() => {
    if (!target) {
      setMessages([])
      setLiveEntries([])
      setExpandedItems({})
      setErrorMessage(null)
      setRemoteTitle(null)
      return
    }

    let cancelled = false
    let activeSubscriptionId: string | null = null
    let unlistenStream: (() => void) | null = null
    let watchdogTimer: ReturnType<typeof setTimeout> | null = null
    let localSeq = 0

    const armWatchdog = () => {
      if (watchdogTimer !== null) clearTimeout(watchdogTimer)
      watchdogTimer = setTimeout(() => {
        if (cancelled) return
        setStreamPhase('stale')
        setReconnectNonce((value) => value + 1)
      }, CLIENT_STREAM_WATCHDOG_MS)
    }

    setStreamPhase('connecting')
    setErrorMessage(null)
    if (reconnectNonce === 0) {
      void loadHistoryPage()
    }

    void (async () => {
      try {
        unlistenStream = await peerThreadRelayApi.onStreamEvent((event) => {
          if (cancelled) return
          if (activeSubscriptionId && event.subscriptionId !== activeSubscriptionId) {
            return
          }
          if (
            event.environmentId !== target.environmentId ||
            event.threadId !== target.threadId
          ) {
            return
          }
          localSeq += 1
          setStreamPhase('live')
          armWatchdog()
          if (event.item.kind === 'snapshot') {
            const snap = normalizePeerRelaySnapshot(event.item.snapshot)
            setRemoteTitle(snap.title || null)
            if (snap.messages.length > 0) {
              setMessages(snap.messages)
            }
            if (snap.hasMoreHistory !== undefined || snap.nextHistoryCursor !== null) {
              setHasMoreHistory(Boolean(snap.hasMoreHistory))
              setNextCursor(snap.nextHistoryCursor ?? null)
            }
            return
          }
          if (event.item.kind === 'event' && event.item.message) {
            const msg = normalizePeerRelayMessage(event.item.message)
            setMessages((prev) =>
              prev.some((m) => m.id === msg.id)
                ? prev.map((m) => (m.id === msg.id ? msg : m))
                : [...prev, msg],
            )
          }
          if (event.item.kind === 'event' && event.item.error) {
            setStreamPhase('error')
            setErrorMessage(event.item.error)
            return
          }
          if (event.item.kind === 'status_changed' && event.item.error) {
            setStreamPhase('error')
            setErrorMessage(event.item.error)
          }
          const entry = summarizeStreamPayload(event, localSeq)
          if (entry) {
            setLiveEntries((prev) => [...prev.slice(-199), entry])
          }
        })

        const sub = await peerThreadRelayApi.subscribe({
          environmentId: target.environmentId,
          threadId: target.threadId,
        })
        if (cancelled) {
          void peerThreadRelayApi.unsubscribe(sub.subscriptionId).catch(() => {})
          return
        }
        activeSubscriptionId = sub.subscriptionId
        if (sub.snapshot?.title) setRemoteTitle(sub.snapshot.title)
        if (sub.snapshot?.messages?.length) {
          setMessages(sub.snapshot.messages)
          setHasMoreHistory(Boolean(sub.snapshot.hasMoreHistory))
          setNextCursor(sub.snapshot.nextHistoryCursor ?? null)
        }
        setStreamPhase('live')
        armWatchdog()
      } catch (error) {
        if (cancelled) return
        setStreamPhase('error')
        setErrorMessage(error instanceof Error ? error.message : String(error))
      }
    })()

    return () => {
      cancelled = true
      if (watchdogTimer !== null) clearTimeout(watchdogTimer)
      unlistenStream?.()
      if (activeSubscriptionId) {
        void peerThreadRelayApi.unsubscribe(activeSubscriptionId).catch(() => {})
      }
    }
  }, [loadHistoryPage, reconnectNonce, target])

  const handleInspectItem = async (itemId: string) => {
    if (!target || expandedItems[itemId]) return
    try {
      const detail = await peerThreadRelayApi.item({
        environmentId: target.environmentId,
        threadId: target.threadId,
        itemId,
      })
      setExpandedItems((prev) => ({
        ...prev,
        [itemId]: JSON.stringify(detail.item, null, 2),
      }))
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    }
  }

  const handleConnectToInteract = async () => {
    if (!target || connectingDirect) return
    setConnectingDirect(true)
    setErrorMessage(null)
    try {
      const registry = getSharedEnvironmentRegistry()
      const existingEntry = runtimeSnapshot.entries.find(
        (entry) => entry.target.environmentId === target.environmentId,
      )
      const existingPhase = runtimeSnapshot.states[target.environmentId]?.phase
      if (!existingEntry || existingPhase === 'blocked') {
        const minted = await peerLinksApi.mintClientPairing({
          environmentId: target.environmentId,
        })
        if (minted.type === 'unsupported') {
          throw new Error(
            minted.message ||
              (zh ? '对端连接暂不支持签发客户端直连凭据' : `Direct pairing unsupported (${minted.reason})`),
          )
        }
        const primaryUrl = minted.urls[0]
        if (!primaryUrl) {
          throw new Error(
            zh ? '对端节点未返回可用连接地址' : 'Peer environment did not report a reachable URL',
          )
        }
        await registry.pairDirectEnvironment({
          httpBaseUrl: primaryUrl,
          pairingCode: minted.credential,
          expectedEnvironmentId: target.environmentId,
        })
      } else if (existingPhase !== 'connected') {
        registry.retryEnvironment(target.environmentId)
      }
      registry.setActiveEnvironment(target.environmentId)
      onConnectedToInteract?.(target.environmentId, target.threadId)
      closePeerThreadViewer()
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error)
      setErrorMessage(msg)
      notifyError(msg)
    } finally {
      setConnectingDirect(false)
    }
  }

  if (!target) return null

  const knownEntry = runtimeSnapshot.entries.find(
    (entry) => entry.target.environmentId === target.environmentId,
  )
  const envLabel = knownEntry?.target.label || target.environmentId

  return (
    <div
      className="fixed inset-0 z-50 flex justify-end bg-[var(--backdrop,rgba(0,0,0,0.35))]"
      role="dialog"
      aria-modal="true"
      aria-label={zh ? '远端委派会话实时预览' : 'Peer-delegated thread live viewer'}
      data-testid="peer-thread-viewer-drawer"
      onClick={(event) => {
        if (event.target === event.currentTarget) closePeerThreadViewer()
      }}
    >
      <aside className="flex h-full w-full max-w-lg flex-col border-l border-[var(--border)] bg-[var(--bg)] shadow-xl">
        <header className="flex items-center justify-between gap-2 border-b border-[var(--border)] px-4 py-3">
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 text-xs text-[var(--text-muted)]">
              <Server size={12} aria-hidden="true" />
              <span className="truncate">{envLabel}</span>
              <span>·</span>
              <span className="inline-flex items-center gap-1">
                <Radio size={11} aria-hidden="true" />
                {streamPhase === 'live'
                  ? zh
                    ? '只读实时流'
                    : 'Read-only live'
                  : streamPhase === 'connecting'
                    ? zh
                      ? '连接流中…'
                      : 'Connecting…'
                    : zh
                      ? '重连中'
                      : 'Reconnecting'}
              </span>
            </div>
            <h3 className="mt-0.5 truncate text-sm font-semibold text-[var(--text)]">
              {target.title || remoteTitle || target.threadId}
            </h3>
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            <Button
              size="sm"
              variant="primary"
              disabled={connectingDirect}
              data-testid="peer-thread-connect-interact-btn"
              onClick={() => void handleConnectToInteract()}
            >
              {connectingDirect ? (
                <Loader2 size={13} className="animate-spin" aria-hidden="true" />
              ) : (
                <ExternalLink size={13} aria-hidden="true" />
              )}
              <span>{zh ? '连接并交互' : 'Connect to interact'}</span>
            </Button>
            <IconButton
              size="sm"
              variant="ghost"
              label={zh ? '关闭预览' : 'Close viewer'}
              onClick={closePeerThreadViewer}
            >
              <X size={15} aria-hidden="true" />
            </IconButton>
          </div>
        </header>

        <div className="custom-scrollbar flex-1 space-y-3 overflow-y-auto p-4">
          {errorMessage && <ErrorNotice message={errorMessage} />}

          {hasMoreHistory && (
            <div className="flex justify-center">
              <Button
                size="sm"
                variant="default"
                disabled={loadingHistory}
                onClick={() => void loadHistoryPage(nextCursor)}
              >
                <History size={13} aria-hidden="true" />
                <span>{zh ? '加载更早历史' : 'Load older messages'}</span>
              </Button>
            </div>
          )}

          {messages.map((msg) => (
            <article
              key={msg.id}
              className="rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3 text-xs"
            >
              <div className="mb-1 flex items-center justify-between text-[11px] text-[var(--text-muted)]">
                <span className="font-medium uppercase">{msg.role}</span>
                {msg.toolName && <span>{msg.toolName}</span>}
              </div>
              <p className="whitespace-pre-wrap break-words text-[var(--text)]">
                {msg.content || (zh ? '（无文本摘要）' : '(No text preview)')}
              </p>
            </article>
          ))}

          {liveEntries.length > 0 && (
            <section className="space-y-1.5">
              <div className="flex items-center justify-between text-[11px] font-medium text-[var(--text-muted)]">
                <span>{zh ? '实时增量事件' : 'Live stream updates'}</span>
                <IconButton
                  size="xs"
                  variant="ghost"
                  label={zh ? '重新订阅' : 'Resubscribe'}
                  onClick={() => setReconnectNonce((v) => v + 1)}
                >
                  <RefreshCw size={12} aria-hidden="true" />
                </IconButton>
              </div>
              {liveEntries.map((entry) => (
                <div
                  key={`${entry.seq}-${entry.eventType}`}
                  className="rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-muted)] px-3 py-2 text-xs"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[10px] text-[var(--text-muted)]">
                      #{entry.seq} · {entry.eventType}
                    </span>
                    {entry.itemId && !expandedItems[entry.itemId] && (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => void handleInspectItem(entry.itemId!)}
                      >
                        {zh ? '查看详情' : 'Inspect'}
                      </Button>
                    )}
                  </div>
                  <p className="mt-1 whitespace-pre-wrap break-words text-[var(--text)]">
                    {entry.summary}
                  </p>
                  {entry.itemId && expandedItems[entry.itemId] && (
                    <pre className="custom-scrollbar mt-2 max-h-40 overflow-auto rounded border border-[var(--border)] bg-[var(--bg)] p-2 font-mono text-[11px] text-[var(--text-muted)]">
                      {expandedItems[entry.itemId]}
                    </pre>
                  )}
                </div>
              ))}
            </section>
          )}

          {!loadingHistory && messages.length === 0 && liveEntries.length === 0 && !errorMessage && (
            <p className="py-8 text-center text-xs text-[var(--text-muted)]">
              {zh
                ? '正在等待远端节点推送会话输出…'
                : 'Waiting for output from peer environment…'}
            </p>
          )}
        </div>
      </aside>
    </div>
  )
}
