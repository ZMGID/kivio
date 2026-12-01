import { Button, IconButton } from '../components/Button'
import { Archive, Eraser, RefreshCw, Square, Zap } from 'lucide-react'
import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import {
  autoCompactPercent,
  contextBreakdown,
  contextToneColor,
  contextUsageTone,
  measuredContextWindowTokens,
  reportedContextTokens,
} from './contextPanel'
import { i18n, type I18n, type Lang } from '../components/i18n'
import type { ChatMessage, ConversationContextState, ProviderTokenUsage } from './types'
import { sessionTokenUsage } from './sessionTokenUsage'
import { usePopoverMenu } from './usePopoverMenu'
import { formatTokens } from '../utils/tokens'
import { getSettingsCached, peekSettings, subscribeSettings } from '../api/settingsCache'
import type { ModelProvider } from '../api/tauri'
import { resolveModelInfo } from '../data/modelMatching'
import { useModelDatabase } from '../data/useModelDatabase'

const PANEL_WIDTH = 296
const PANEL_GAP = 8
const VIEW_MARGIN = 8
// 弹层尽量贴底栏，限制高度，少盖住上方对话消息。
const PANEL_MAX_H = 380
// 圆环：viewBox 20×20 里留 1.15px 描边半宽 + 余量。
const RING_RADIUS = 7.25
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS
const HIGH_CACHE_HIT_RATE = 0.7

const PERCENT_FORMATTERS: Record<Lang, Intl.NumberFormat> = {
  zh: new Intl.NumberFormat('zh-CN', { style: 'percent', maximumFractionDigits: 1 }),
  en: new Intl.NumberFormat('en', { style: 'percent', maximumFractionDigits: 1 }),
}

const SEGMENT_LABELS: Record<string, keyof I18n> = {
  system_prompt: 'contextSegmentSystemPrompt',
  tools: 'contextSegmentTools',
  conversation: 'contextSegmentConversation',
}

interface ContextIndicatorProps {
  contextState?: ConversationContextState | null
  model?: string | null
  providerId?: string | null
  messageCount?: number
  lastMessageId?: string
  loading?: boolean
  compressing?: boolean
  generating?: boolean
  error?: string
  usesExternalRuntime?: boolean
  externalAgentId?: string | null
  sessionUsage?: readonly ProviderTokenUsage[]
  usageMessages?: readonly ChatMessage[]
  apiFormats?: Record<string, string>
  onRefresh?: () => void
  onCompress?: () => void
  onStopCompression?: () => void
  onClear?: () => void
  placement?: 'up' | 'down'
  lang?: Lang
}

interface PopoverPos {
  bottom?: number
  top?: number
  right: number
  maxH: number
  width: number
  origin: 'bottom right' | 'top right'
}

function valueFrom<T>(snake: T | undefined, camel: T | undefined, fallback: T): T {
  return snake ?? camel ?? fallback
}

function messageCountLabel(messageCount: number, compressedMessageCount: number, t: I18n): string {
  if (compressedMessageCount > 0) {
    return t.contextMessagesCompressed
      .replace('{count}', String(messageCount))
      .replace('{compressed}', String(compressedMessageCount))
  }
  return t.contextMessages.replace('{count}', String(messageCount))
}

export function ContextIndicator({
  contextState,
  model,
  providerId,
  messageCount = 0,
  lastMessageId,
  loading = false,
  compressing = false,
  generating = false,
  error = '',
  usesExternalRuntime = false,
  externalAgentId,
  sessionUsage,
  usageMessages,
  apiFormats,
  onRefresh,
  onCompress,
  onStopCompression,
  onClear,
  placement: _placement = 'down',
  lang = 'zh',
}: ContextIndicatorProps) {
  void _placement
  const t = i18n[lang]
  const percentFormat = PERCENT_FORMATTERS[lang]
  useModelDatabase()
  const [providers, setProviders] = useState<ModelProvider[]>(() => peekSettings()?.providers ?? [])
  useEffect(() => {
    if (!model || !providerId || usesExternalRuntime) return
    let active = true
    const apply = (settings: { providers?: ModelProvider[] }) => {
      if (active) setProviders(settings.providers ?? [])
    }
    const unsubscribe = subscribeSettings(apply)
    void getSettingsCached().then(apply).catch(err => console.error('Failed to load context model settings:', err))
    return () => { active = false; unsubscribe() }
  }, [model, providerId, usesExternalRuntime])
  const [open, setOpen] = useState(false)
  const panelId = useId()
  // 用 bottom/right 锚定，避免量高不准时整块飘到对话消息中间；上方空间实在不足时自动下翻。
  const [pos, setPos] = useState<PopoverPos | null>(null)
  const triggerRef = useRef<HTMLDivElement>(null)
  const popoverRef = useRef<HTMLDivElement>(null)
  usePopoverMenu(open && pos !== null, () => setOpen(false), popoverRef)

  const reportedTokens = reportedContextTokens(contextState)
  const provider = usesExternalRuntime ? undefined : providers.find(item => item.id === providerId)
  const modelWindow = model ? resolveModelInfo(model, provider?.modelOverrides, provider).contextWindow : undefined
  const measuredWindow = measuredContextWindowTokens(contextState)
  const contextWindowTokens = measuredWindow
    ?? (modelWindow != null && Number.isFinite(modelWindow) && modelWindow > 0 ? modelWindow : null)
  const usageRatio = reportedTokens != null && contextWindowTokens != null && contextWindowTokens > 0
    ? reportedTokens / contextWindowTokens : null
  const status = contextState?.status ?? 'unknown'
  const contextSource = valueFrom(contextState?.context_source, contextState?.contextSource, null)
  const isExternalContext =
    usesExternalRuntime || contextSource === 'external_cli'
  const agentId = externalAgentId ?? contextState?.external_agent_id ?? contextState?.externalAgentId
  const cliManagesContext = isExternalContext && agentId === 'antigravity'
  const compressedMessageCount = valueFrom(
    contextState?.compressed_message_count,
    contextState?.compressedMessageCount,
    0,
  )
  const compressionCount = valueFrom(
    contextState?.compression_count,
    contextState?.compressionCount,
    0,
  )
  const tone = contextUsageTone(status, usageRatio)
  const toneColor = contextToneColor(tone)
  const metricToneClass = tone === 'critical'
    ? 'text-danger'
    : tone === 'warning'
      ? 'text-warning'
      : 'text-[var(--text)]'
  const windowPart = contextWindowTokens ? formatTokens(contextWindowTokens) : '—'
  const displayMetric = reportedTokens == null && contextWindowTokens == null
    ? '—'
    : `${reportedTokens == null ? '—' : formatTokens(reportedTokens)}/${windowPart}`
      + (usageRatio == null ? '' : ` (${percentFormat.format(usageRatio)})`)
  const sourceLabel = reportedTokens == null
    ? ''
    : (cliManagesContext ? t.contextSourceCliLastRequest : isExternalContext ? t.contextSourceCliReported : t.contextUsageLastPrompt)
  const shortSourceLabel = reportedTokens == null
    ? ''
    : (cliManagesContext ? t.contextSourceCliLastRequest : isExternalContext ? t.contextSourceCliReported : t.contextSourceProviderReported)
  const ringRatio = usageRatio == null ? 0 : Math.max(0, Math.min(1, usageRatio))
  const segments = contextBreakdown(contextState?.segments, tone).map((segment) => ({
    ...segment, label: t[SEGMENT_LABELS[segment.id]],
  }))
  const reportedCacheRate = contextState?.cache_hit_rate ?? contextState?.cacheHitRate
  const hasReportedCacheRate = reportedCacheRate != null && Number.isFinite(reportedCacheRate)
    && reportedCacheRate >= 0 && reportedCacheRate <= 1
  const sessionCacheRate = useMemo(() => {
    if (!open || hasReportedCacheRate) return null
    let fresh = 0
    let cached = 0
    for (const usage of sessionUsage ?? sessionTokenUsage(usageMessages ?? [])) {
      const id = usage.provider_id ?? providerId
      const includesCache = isExternalContext
        ? agentId === 'codex' || agentId === 'grok'
        : (id ? apiFormats?.[id] : undefined) !== 'anthropic_messages'
      const input = includesCache ? usage.input_less_cached : usage.input_plus_cache_write
      if (input == null || usage.cached == null) continue
      fresh += input
      cached += usage.cached
    }
    return fresh + cached > 0 ? cached / (fresh + cached) : null
  }, [agentId, apiFormats, hasReportedCacheRate, isExternalContext, open, providerId, sessionUsage, usageMessages])
  const cacheRate = hasReportedCacheRate ? reportedCacheRate : sessionCacheRate
  const lastClearUntilId = (
    contextState?.clear_boundaries ?? contextState?.clearBoundaries ?? []
  ).at(-1)?.source_until_message_id
    ?? (contextState?.clear_boundaries ?? contextState?.clearBoundaries ?? []).at(-1)?.sourceUntilMessageId
    ?? null
  const liveContextEmpty = lastMessageId != null && lastMessageId === lastClearUntilId
  const canCompress = !cliManagesContext && Boolean(onCompress) && !compressing && !loading && messageCount > 2 && !liveContextEmpty
  const canClear = Boolean(onClear)
    && !compressing
    && !loading
    && !generating
    && messageCount > 0
    && lastMessageId != null
    && !liveContextEmpty
  const compressLabel = cliManagesContext && !compressing ? t.contextCliManaged : isExternalContext
    ? (compressing ? t.contextCliCompacting : t.contextCliCompact)
    : (compressing ? t.contextCompressing : t.contextCompress)
  // Automatic compaction runs inside a generation, and stopping it stops that generation.
  const stopLabel = generating ? t.contextStopGeneration : t.contextStopCompression
  const autoPercent = autoCompactPercent(contextState)
  const autoHint = isExternalContext || autoPercent == null
    ? null
    : t.contextPanelAutoCompress.replace('{auto}', String(autoPercent))
  const compressMeta = compressionCount > 0
    ? t.contextCompressionCount.replace('{count}', String(compressionCount))
    : null
  const messagesSummary = messageCount > 0
    ? messageCountLabel(messageCount, compressedMessageCount, t)
    : null
  const footerMeta = compressMeta ?? autoHint ?? messagesSummary

  // 锚定在圆环正上方、右缘对齐：不压进输入框，宽度不够时向左收进视口；
  // 上方空间不足 140px 且下方更宽裕时自动下翻。
  const place = useCallback(() => {
    const trigger = triggerRef.current
    if (!trigger) return
    const rect = trigger.getBoundingClientRect()
    const width = Math.min(PANEL_WIDTH, window.innerWidth - VIEW_MARGIN * 2)
    const spaceAbove = rect.top - VIEW_MARGIN - PANEL_GAP
    const spaceBelow = window.innerHeight - rect.bottom - VIEW_MARGIN - PANEL_GAP
    const right = Math.min(window.innerWidth - width - VIEW_MARGIN, Math.max(VIEW_MARGIN, window.innerWidth - rect.right))
    if (spaceAbove < 140 && spaceBelow > spaceAbove) {
      setPos({
        top: rect.bottom + PANEL_GAP,
        right,
        maxH: Math.max(96, Math.min(PANEL_MAX_H, spaceBelow)),
        width,
        origin: 'top right',
      })
      return
    }
    setPos({
      bottom: window.innerHeight - rect.top + PANEL_GAP,
      right,
      maxH: Math.max(96, Math.min(PANEL_MAX_H, spaceAbove)),
      width,
      origin: 'bottom right',
    })
  }, [])

  useLayoutEffect(() => {
    if (!open) {
      setPos(null)
      return
    }
    place()
    window.addEventListener('resize', place)
    window.addEventListener('scroll', place, true)
    return () => {
      window.removeEventListener('resize', place)
      window.removeEventListener('scroll', place, true)
    }
  }, [open, place])

  useEffect(() => {
    if (!open) return
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node
      if (triggerRef.current?.contains(target) || popoverRef.current?.contains(target)) return
      setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    return () => document.removeEventListener('mousedown', onDown)
  }, [open])

  const showSegments = !isExternalContext && segments.length > 0
  const showAutoThreshold = !isExternalContext && autoPercent != null && autoPercent > 0 && autoPercent < 100
  const highCacheHit = cacheRate != null && cacheRate >= HIGH_CACHE_HIT_RATE

  const panel = createPortal(
    <div
      id={panelId}
      ref={popoverRef}
      className="chat-motion-popover kv-menu kv-context-popover fixed z-[200] flex flex-col overflow-hidden"
      hidden={!open}
      aria-hidden={open ? undefined : true}
      {...(open ? {} : { inert: '' })}
      style={{
        display: open ? 'flex' : 'none',
        bottom: pos?.bottom,
        top: pos?.top,
        right: pos?.right ?? 0,
        width: pos?.width ?? PANEL_WIDTH,
        maxHeight: pos?.maxH,
        visibility: pos ? 'visible' : 'hidden',
        ['--chat-popover-origin' as string]: pos?.origin ?? 'bottom right',
      }}
      data-tauri-drag-region="false"
    >
      <div className="flex shrink-0 items-center justify-between gap-2">
        <span className="min-w-0 truncate text-[12px] font-semibold text-[var(--text)]">
          {t.contextPanelTitle}
        </span>
        <IconButton
          variant="ghost"
          size="xs"
          label={t.contextRefreshAria}
          title={t.contextRefresh}
          onClick={onRefresh}
          disabled={loading}
          className="-my-1 -mr-1"
        >
          <RefreshCw size={12} strokeWidth={1.9} className={loading ? 'animate-spin' : ''} />
        </IconButton>
      </div>

      <div
        className="custom-scrollbar mt-2 min-h-0 flex-1 space-y-2.5 overflow-y-auto focus-visible:outline-none"
        role="region"
        aria-label={t.contextPanelTitle}
        tabIndex={0}
        onKeyDown={(event) => {
          if (event.target === event.currentTarget && ['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {
            event.stopPropagation()
          }
        }}
      >
        <div title={sourceLabel || undefined}>
          <div className="mb-1.5 flex items-baseline justify-between gap-2">
            <span className={`shrink-0 text-[13px] font-semibold tabular-nums tracking-[-0.01em] ${metricToneClass}`}>
              {displayMetric}
            </span>
            {shortSourceLabel && (
              <span className="min-w-0 truncate text-[11px] text-[var(--text-faint)]">
                {shortSourceLabel}
              </span>
            )}
          </div>
          <div
            className="kv-context-meter-track"
            role="progressbar"
            aria-label={t.contextPanelTitle}
            aria-valuenow={usageRatio == null ? undefined : Math.min(100, usageRatio * 100)}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuetext={displayMetric}
          >
            {usageRatio != null && (
              <div
                className="kv-context-meter-fill"
                style={{
                  width: `${ringRatio * 100}%`,
                  minWidth: ringRatio > 0 ? 4 : 0,
                  backgroundColor: showSegments ? undefined : toneColor,
                }}
              >
                {showSegments && segments.map((segment) => (
                  <span
                    key={segment.id}
                    className="h-full"
                    style={{ width: `${segment.percent * 100}%`, backgroundColor: segment.color }}
                  />
                ))}
              </div>
            )}
            {showAutoThreshold && (
              <span
                className="kv-context-meter-threshold"
                style={{ left: `${autoPercent}%` }}
                title={autoHint ?? undefined}
                aria-hidden="true"
              />
            )}
          </div>
          {reportedTokens == null && (
            <p className="mt-1.5 text-[11px] text-[var(--text-faint)]">{t.contextEmptyHint}</p>
          )}
        </div>

        {showSegments && (
          <div className="kv-context-card" title={t.contextBreakdownHint}>
            <div className="pb-1.5 text-right text-[10px] font-medium leading-none text-[var(--text-faint)]">
              {t.contextCharacterShare}
            </div>
            <dl className="space-y-1.5">
              {segments.map((segment) => (
                <div key={segment.id} className="flex items-center gap-2 text-[12px]">
                  <span
                    className="size-2 shrink-0 rounded-full"
                    style={{ backgroundColor: segment.color }}
                    aria-hidden="true"
                  />
                  <dt className="min-w-0 flex-1 truncate text-[var(--text)]" title={segment.label}>
                    {segment.label}
                  </dt>
                  <dd className="flex shrink-0 items-baseline gap-2 tabular-nums">
                    <span className="text-[var(--text-muted)]">
                      {segment.estimatedTokens == null ? '—' : `≈ ${formatTokens(segment.estimatedTokens)}`}
                    </span>
                    <span
                      className="min-w-[38px] text-right text-[var(--text-faint)]"
                      title={t.contextCharacterShare}
                    >
                      {percentFormat.format(segment.percent)}
                    </span>
                  </dd>
                </div>
              ))}
            </dl>
          </div>
        )}

        {cacheRate != null && (
          <div
            className="kv-context-card flex items-center justify-between gap-2"
            title={hasReportedCacheRate ? t.contextCacheHint : t.contextSessionCacheHint}
          >
            <span className="flex min-w-0 items-center gap-1.5 text-[11.5px] text-[var(--text-muted)]">
              <Zap
                size={12}
                strokeWidth={2}
                className={highCacheHit ? 'shrink-0 text-success' : 'shrink-0 text-[var(--text-faint)]'}
                aria-hidden="true"
              />
              <span className="truncate">{t.contextCacheHitRate}</span>
            </span>
            <span
              className={`shrink-0 text-[12px] font-semibold tabular-nums ${
                highCacheHit ? 'text-success' : 'text-[var(--text)]'
              }`}
            >
              {percentFormat.format(cacheRate)}
            </span>
          </div>
        )}

        {error && (
          <p className="rounded-md bg-[var(--danger-soft)] px-2.5 py-1.5 text-[11px] leading-snug text-danger">
            {error}
          </p>
        )}
      </div>

      <div className="kv-context-footer flex shrink-0 items-center justify-between gap-2">
        {footerMeta && (
          <span className="min-w-0 flex-1 truncate text-[11px] text-[var(--text-faint)]" title={footerMeta}>
            {footerMeta}
          </span>
        )}
        <div className="ml-auto flex shrink-0 items-center gap-1">
          {cliManagesContext && !compressing ? (
            <button
              type="button"
              className="kv-context-managed-pill"
              aria-label={compressLabel}
              title={t.contextCliManagedHint}
              disabled
            >
              <Archive size={12} strokeWidth={1.9} aria-hidden="true" />
              <span>{compressLabel}</span>
            </button>
          ) : (
            <Button
              variant={compressing && onStopCompression ? 'danger' : 'ghost'}
              size="sm"
              aria-label={compressing && onStopCompression ? stopLabel : t.contextCompressAria}
              title={autoHint ? `${compressLabel} · ${autoHint}` : compressLabel}
              onClick={compressing && onStopCompression ? onStopCompression : onCompress}
              disabled={compressing ? !onStopCompression : !canCompress}
            >
              {compressing ? <Square size={12} /> : <Archive size={12} strokeWidth={1.9} />}
              <span>{compressing && onStopCompression ? stopLabel : compressLabel}</span>
            </Button>
          )}
          {onClear && (
            <Button
              variant="ghost"
              size="sm"
              aria-label={t.contextClearAria}
              title={t.contextClearAria}
              onClick={() => {
                onClear()
                setOpen(false)
              }}
              disabled={!canClear}
            >
              <Eraser size={12} strokeWidth={1.9} />
              <span>{t.contextClear}</span>
            </Button>
          )}
        </div>
      </div>
    </div>,
    document.body,
  )

  return (
    <div className="relative" ref={triggerRef} data-tauri-drag-region="false">
      <button
        type="button"
        className="kv-context-trigger"
        aria-label={t.contextTriggerAria}
        title={loading
          ? t.contextTriggerLoading
          : [
            displayMetric,
            sourceLabel,
            messagesSummary ?? '',
          ].filter(Boolean).join(' · ')}
        aria-expanded={open}
        aria-controls={panelId}
        onClick={() => setOpen((value) => !value)}
      >
        {/* SVG 描边环，不用 conic-gradient + 白心盖中间：圆心天然透空，底色直接透上来。 */}
        <svg
          viewBox="0 0 20 20"
          className={`size-[19px] -rotate-90 ${compressing ? 'animate-spin' : loading ? 'chat-motion-soft-pulse' : ''}`}
          aria-hidden="true"
        >
          <circle
            cx="10"
            cy="10"
            r={RING_RADIUS}
            fill="none"
            stroke="currentColor"
            strokeOpacity={ringRatio > 0 || compressing ? 0.2 : 0.14}
            strokeWidth={2.2}
          />
          {compressing ? (
            <circle
              cx="10"
              cy="10"
              r={RING_RADIUS}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={2.3}
              strokeLinecap="round"
              strokeDasharray={RING_CIRCUMFERENCE}
              strokeDashoffset={RING_CIRCUMFERENCE * 0.7}
            />
          ) : ringRatio > 0 && (
            <circle
              cx="10"
              cy="10"
              r={RING_RADIUS}
              fill="none"
              stroke={toneColor}
              strokeWidth={2.3}
              strokeLinecap="round"
              strokeDasharray={RING_CIRCUMFERENCE}
              strokeDashoffset={RING_CIRCUMFERENCE * (1 - ringRatio)}
              className="transition-[stroke-dashoffset,stroke] duration-500 ease-kv-out"
            />
          )}
        </svg>
      </button>
      {panel}
    </div>
  )
}
