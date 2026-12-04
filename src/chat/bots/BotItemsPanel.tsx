import { useCallback, useEffect, useMemo, useState, type CSSProperties } from 'react'
import {
  AlertCircle,
  ArrowRight,
  Check,
  CheckCircle2,
  ChevronRight,
  Clock,
  ExternalLink,
  FileText,
  GitFork,
  Link2,
  ListTodo,
  MessageSquare,
  MessageSquarePlus,
  Pencil,
  Plus,
  RefreshCw,
  Star,
  XCircle,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type {
  BotItem,
  BotItemDetail,
  BotItemEvent,
  BotItemLink,
  BotItemStatus,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { Input, SearchInput, Select, TextArea } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { SmoothCollapse } from './SmoothCollapse'
import { botErrorMessage, findBotById, refreshBotsSnapshot, useBotsSnapshot } from './botsStore'

const OWNER_STATUS_OPTIONS: Array<{ value: BotItemStatus; labelZh: string; labelEn: string }> = [
  { value: 'planned', labelZh: '计划中', labelEn: 'Planned' },
  { value: 'working', labelZh: '进行中', labelEn: 'Working' },
  { value: 'waiting', labelZh: '等待中', labelEn: 'Waiting' },
  { value: 'done', labelZh: '已完成', labelEn: 'Done' },
  { value: 'canceled', labelZh: '已取消', labelEn: 'Canceled' },
]

function statusLabel(status: string | undefined, zh: boolean): string {
  switch (status) {
    case 'needs_you':
      return zh ? '待你拍板' : 'Needs you'
    case 'working':
      return zh ? '进行中' : 'Working'
    case 'waiting':
      return zh ? '等待中' : 'Waiting'
    case 'done':
      return zh ? '已完成' : 'Done'
    case 'canceled':
      return zh ? '已取消' : 'Canceled'
    case 'planned':
    default:
      return zh ? '计划中' : 'Planned'
  }
}

function statusBadge(status: BotItemStatus, zh: boolean) {
  switch (status) {
    case 'needs_you':
      return {
        label: statusLabel(status, zh),
        cls: 'bg-amber-500/15 text-amber-800 dark:text-amber-300',
      }
    case 'working':
      return {
        label: statusLabel(status, zh),
        cls: 'bg-sky-500/15 text-sky-800 dark:text-sky-300',
      }
    case 'waiting':
      return {
        label: statusLabel(status, zh),
        cls: 'bg-violet-500/12 text-violet-800 dark:text-violet-300',
      }
    case 'done':
      return {
        label: statusLabel(status, zh),
        cls: 'bg-emerald-500/15 text-emerald-800 dark:text-emerald-300',
      }
    case 'canceled':
      return {
        label: statusLabel(status, zh),
        cls: 'bg-neutral-500/12 text-neutral-600 dark:text-neutral-400',
      }
    case 'planned':
    default:
      return {
        label: statusLabel(status, zh),
        cls: 'bg-neutral-500/12 text-neutral-700 dark:text-neutral-300',
      }
  }
}

/** 14x14 语义化事项状态几何图标 */
function ItemStatusGlyph({ status, className = '' }: { status: BotItemStatus; className?: string }) {
  switch (status) {
    case 'working':
      return (
        <svg
          viewBox="0 0 14 14"
          width={14}
          height={14}
          aria-hidden="true"
          className={`shrink-0 text-sky-600 dark:text-sky-400 ${className}`.trim()}
        >
          <circle cx="7" cy="7" r="5.3" fill="none" stroke="currentColor" strokeWidth="1.35" />
          <path d="M7 3.2A3.8 3.8 0 0 1 7 10.8Z" fill="currentColor" />
        </svg>
      )
    case 'waiting':
      return (
        <svg
          viewBox="0 0 14 14"
          width={14}
          height={14}
          aria-hidden="true"
          className={`shrink-0 text-violet-600 dark:text-violet-400 ${className}`.trim()}
        >
          <circle cx="7" cy="7" r="5.3" fill="none" stroke="currentColor" strokeWidth="1.35" />
          <path
            d="M7 4.4v2.7l1.85 1.15"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.35"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )
    case 'needs_you':
      return (
        <svg
          viewBox="0 0 14 14"
          width={14}
          height={14}
          aria-hidden="true"
          className={`shrink-0 text-amber-600 dark:text-amber-400 ${className}`.trim()}
        >
          <circle cx="7" cy="7" r="5.3" fill="none" stroke="currentColor" strokeWidth="1.35" />
          <circle cx="7" cy="7" r="2.6" fill="currentColor" />
        </svg>
      )
    case 'done':
      return (
        <svg
          viewBox="0 0 14 14"
          width={14}
          height={14}
          aria-hidden="true"
          className={`shrink-0 text-emerald-600 dark:text-emerald-400 ${className}`.trim()}
        >
          <circle cx="7" cy="7" r="5.8" fill="currentColor" />
          <path
            d="M4.6 7.15l1.55 1.55 3.3-3.4"
            fill="none"
            stroke="#ffffff"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )
    case 'canceled':
      return (
        <svg
          viewBox="0 0 14 14"
          width={14}
          height={14}
          aria-hidden="true"
          className={`shrink-0 text-neutral-400 dark:text-neutral-500 ${className}`.trim()}
        >
          <circle cx="7" cy="7" r="5.3" fill="none" stroke="currentColor" strokeWidth="1.3" />
          <path
            d="M4.8 4.8l4.4 4.4"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
            strokeLinecap="round"
          />
        </svg>
      )
    case 'planned':
    default:
      return (
        <svg
          viewBox="0 0 14 14"
          width={14}
          height={14}
          aria-hidden="true"
          className={`shrink-0 text-neutral-400 dark:text-neutral-500 ${className}`.trim()}
        >
          <circle
            cx="7"
            cy="7"
            r="5.3"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.35"
            strokeDasharray="2.3 2.1"
          />
        </svg>
      )
  }
}

function EventTimelineNode({ ev }: { ev: BotItemEvent }) {
  const data = ev.data ?? {}
  if (ev.kind === 'made') {
    return (
      <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-blue-600 ring-2 ring-[var(--theme-surface)] dark:text-blue-400">
        <Plus size={11} strokeWidth={2.3} />
      </span>
    )
  }
  if (ev.kind === 'status') {
    const to = typeof data.to === 'string' ? data.to : ''
    if (to === 'done') {
      return (
        <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-emerald-600 ring-2 ring-[var(--theme-surface)] dark:text-emerald-400">
          <CheckCircle2 size={11} strokeWidth={2.2} />
        </span>
      )
    }
    if (to === 'canceled') {
      return (
        <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-neutral-400 ring-2 ring-[var(--theme-surface)]">
          <XCircle size={11} strokeWidth={2} />
        </span>
      )
    }
    return (
      <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-sky-600 ring-2 ring-[var(--theme-surface)] dark:text-sky-400">
        <ArrowRight size={11} strokeWidth={2.2} />
      </span>
    )
  }
  if (ev.kind === 'commented') {
    const isDecision = Array.isArray(data.resolvedLines) || Boolean(data.answers)
    return (
      <span
        className={`flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] ring-2 ring-[var(--theme-surface)] ${
          isDecision
            ? 'text-amber-600 dark:text-amber-400'
            : 'text-[var(--text-muted)]'
        }`}
      >
        <MessageSquare size={10.5} strokeWidth={2.1} />
      </span>
    )
  }
  if (ev.kind === 'linked') {
    return (
      <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-violet-600 ring-2 ring-[var(--theme-surface)] dark:text-violet-400">
        <Link2 size={10.5} strokeWidth={2.1} />
      </span>
    )
  }
  if (ev.kind === 'wait_ended') {
    return (
      <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-emerald-600 ring-2 ring-[var(--theme-surface)] dark:text-emerald-400">
        <Clock size={10.5} strokeWidth={2.1} />
      </span>
    )
  }
  return (
    <span className="flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[var(--theme-surface)] text-[var(--text-muted)] ring-2 ring-[var(--theme-surface)]">
      <Pencil size={10} strokeWidth={2} />
    </span>
  )
}

function resolveFileLinkPath(rawRef: string, homePath?: string): string {
  const trimmed = rawRef.trim()
  if (!trimmed || !homePath) return trimmed
  if (trimmed.startsWith('/') || /^[A-Za-z]:[\\/]/.test(trimmed)) {
    return trimmed
  }
  const sep = homePath.includes('\\') ? '\\' : '/'
  return `${homePath.replace(/[\\/]+$/, '')}${sep}${trimmed.replace(/^\.[\\/]+/, '')}`
}

function formatEventTimestamp(epochSecs: number): string {
  const dt = new Date(epochSecs * 1000)
  const month = String(dt.getMonth() + 1).padStart(2, '0')
  const day = String(dt.getDate()).padStart(2, '0')
  const hh = String(dt.getHours()).padStart(2, '0')
  const mm = String(dt.getMinutes()).padStart(2, '0')
  return `${month}/${day} ${hh}:${mm}`
}

function formatItemEvent(ev: BotItemEvent, zh: boolean): string {
  const data = ev.data ?? {}
  const actorKind = typeof ev.actor?.kind === 'string' ? ev.actor.kind : ''
  const actorName =
    actorKind === 'owner'
      ? zh
        ? '你'
        : 'You'
      : typeof ev.actor?.name === 'string'
        ? ev.actor.name
        : 'Bot'

  switch (ev.kind) {
    case 'made': {
      const st = typeof data.status === 'string' ? statusLabel(data.status, zh) : ''
      return zh
        ? `${actorName}创建事项${st ? `（${st}）` : ''}`
        : `${actorName} created item${st ? ` (${st})` : ''}`
    }
    case 'status': {
      const to = typeof data.to === 'string' ? statusLabel(data.to, zh) : ''
      const note = typeof data.closeNote === 'string' && data.closeNote ? ` · ${data.closeNote}` : ''
      return zh ? `状态变更为「${to}」${note}` : `Status -> ${to}${note}`
    }
    case 'edited':
      return zh ? `${actorName}更新了事项说明` : `${actorName} updated item details`
    case 'commented': {
      if (Array.isArray(data.resolvedLines) && data.resolvedLines.length > 0) {
        const joined = data.resolvedLines.map(String).join('；')
        return zh ? `你已完成拍板：${joined}` : `You answered: ${joined}`
      }
      if (data.answers && typeof data.answers === 'object') {
        const note = typeof data.note === 'string' && data.note ? `（${data.note}）` : ''
        return zh ? `你已完成拍板${note}` : `You answered${note}`
      }
      const body = typeof data.body === 'string' ? data.body : ''
      return zh ? `${actorName}备注：${body}` : `${actorName}: ${body}`
    }
    case 'linked': {
      const removed = Boolean(data.removed)
      const ref = typeof data.label === 'string' && data.label ? data.label : String(data.ref ?? '')
      return removed
        ? zh
          ? `移除了关联 ${ref}`
          : `Unlinked ${ref}`
        : zh
          ? `关联了 ${ref}`
          : `Linked ${ref}`
    }
    case 'wait_ended': {
      const summary = typeof data.summary === 'string' ? data.summary : ''
      return summary || (zh ? '等待条件已触发' : 'Wait condition triggered')
    }
    default:
      return ev.kind
  }
}

function makeStableRequestId(uid: string, version: number): string {
  const rand =
    typeof crypto !== 'undefined' && 'randomUUID' in crypto
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
  return `ny_${uid}_v${version}_${rand}`
}

function ItemLinksRow({
  links,
  homePath,
  onOpenConversation,
}: {
  links: BotItemLink[]
  homePath?: string
  onOpenConversation?: (id: string) => void
}) {
  if (links.length === 0) return null
  return (
    <div className="flex flex-wrap gap-1.5">
      {links.map((link, idx) => (
        <button
          key={`${link.kind}-${link.ref}-${idx}`}
          type="button"
          onClick={() => {
            if (link.kind === 'delegation') {
              onOpenConversation?.(link.targetConversationId || link.ref)
            } else if (link.kind === 'schedule') {
              window.location.hash = `#chat/schedules/${encodeURIComponent(link.ref)}`
            } else if (link.kind === 'file') {
              const targetPath = resolveFileLinkPath(link.ref, homePath)
              void api.openLocalFile(targetPath).catch((err) => notifyError(botErrorMessage(err)))
            } else if (link.kind === 'url') {
              if (/^https?:\/\//i.test(link.ref.trim())) {
                window.open(link.ref.trim(), '_blank', 'noopener,noreferrer')
              }
            }
          }}
          className="inline-flex max-w-full items-center gap-1.5 rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-2 py-0.5 text-[11.5px] text-[var(--text)] transition-colors duration-[var(--kv-dur-fast)] hover:border-blue-300/70 hover:bg-[var(--bg-hover)] dark:hover:border-blue-700/60"
        >
          {link.kind === 'delegation' ? (
            <GitFork size={11} className="shrink-0 text-blue-500" />
          ) : link.kind === 'schedule' ? (
            <Clock size={11} className="shrink-0 text-violet-500" />
          ) : link.kind === 'file' ? (
            <FileText size={11} className="shrink-0 text-emerald-600" />
          ) : (
            <ExternalLink size={11} className="shrink-0 text-[var(--text-muted)]" />
          )}
          <span className="truncate">{link.label || link.ref}</span>
        </button>
      ))}
    </div>
  )
}

function NeedsYouDecisionCard({
  botId,
  item,
  homePath,
  zh,
  onOpenConversation,
  onResolved,
  onCancelItem,
}: {
  botId: string
  item: BotItem
  homePath?: string
  zh: boolean
  onOpenConversation?: (id: string) => void
  onResolved: (updated: BotItem) => void
  onCancelItem: (item: BotItem) => void
}) {
  const asks = useMemo(() => item.question?.asks ?? [], [item.question?.asks])
  const [selectedByAsk, setSelectedByAsk] = useState<Record<string, string[]>>(() => {
    const init: Record<string, string[]> = {}
    for (const ask of asks) {
      init[ask.id] = []
    }
    return init
  })
  const [customByAsk, setCustomByAsk] = useState<Record<string, string>>({})
  const [customOpenByAsk, setCustomOpenByAsk] = useState<Record<string, boolean>>({})
  const [note, setNote] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [requestId] = useState(() => makeStableRequestId(item.uid, item.version))

  const toggleChoice = (askId: string, option: string, multi?: boolean) => {
    setSelectedByAsk((prev) => {
      const current = prev[askId] ?? []
      if (multi) {
        const next = current.includes(option)
          ? current.filter((x) => x !== option)
          : [...current, option]
        return { ...prev, [askId]: next }
      }
      // 单选支持再次点击取消选中
      return { ...prev, [askId]: current.includes(option) ? [] : [option] }
    })
  }

  const effectiveAnswers = useMemo(() => {
    const out: Record<string, string | string[]> = {}
    for (const ask of asks) {
      const customText = (customByAsk[ask.id] ?? '').trim()
      if (ask.options.length === 0) {
        if (customText) out[ask.id] = customText
        continue
      }
      const chosen = [...(selectedByAsk[ask.id] ?? [])]
      if (customOpenByAsk[ask.id] && customText) {
        if (ask.multi) chosen.push(customText)
        else {
          out[ask.id] = customText
          continue
        }
      }
      if (chosen.length > 0) {
        out[ask.id] = ask.multi ? chosen : chosen[0]
      }
    }
    return out
  }, [asks, customByAsk, customOpenByAsk, selectedByAsk])

  const canSubmit = useMemo(() => {
    if (note.trim().length > 0) return true
    return Object.keys(effectiveAnswers).length > 0
  }, [effectiveAnswers, note])

  const handleSubmit = async () => {
    if (submitting || !canSubmit) return
    setSubmitting(true)
    try {
      const updated = await api.botsAnswerNeedsYou(
        botId,
        item.number,
        effectiveAnswers,
        note.trim() || null,
        requestId,
      )
      onResolved(updated)
      await refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div
      className="kv-bot-card-in rounded-2xl border border-amber-300/85 bg-gradient-to-b from-amber-50/90 to-[var(--theme-surface)] p-3.5 shadow-2xs dark:border-amber-800/70 dark:from-amber-950/30 dark:to-[var(--theme-surface)]"
      onKeyDown={(e) => {
        if (submitting || asks.length !== 1) return
        const tag = (e.target as HTMLElement | null)?.tagName
        if (tag === 'INPUT' || tag === 'TEXTAREA') return
        if (e.metaKey || e.ctrlKey || e.altKey) return
        const digit = Number(e.key)
        const onlyAsk = asks[0]
        if (Number.isInteger(digit) && digit >= 1 && digit <= onlyAsk.options.length) {
          e.preventDefault()
          const picked = onlyAsk.options[digit - 1]
          if (!onlyAsk.multi) {
            setCustomOpenByAsk((prev) => ({ ...prev, [onlyAsk.id]: false }))
          }
          toggleChoice(onlyAsk.id, picked, onlyAsk.multi)
        }
      }}
    >
      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 flex-1 items-start gap-2.5">
          <span
            className="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-amber-500/15 text-amber-600 dark:text-amber-400"
            aria-hidden="true"
          >
            <AlertCircle size={14} strokeWidth={2.1} />
          </span>
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-1.5 text-[12.5px] font-semibold text-[var(--text)]">
              <span className="rounded bg-amber-500/12 px-1.5 py-0.5 font-mono text-[11px] font-semibold text-amber-800 dark:text-amber-300">
                #{item.number}
              </span>
              <span className="min-w-0 flex-1 truncate">{item.title}</span>
            </div>
            {item.question?.comment && (
              <p className="mt-1 select-text whitespace-pre-wrap text-[12px] leading-relaxed text-[var(--text)]">
                {item.question.comment}
              </p>
            )}
            {item.description && (
              <p className="mt-1 select-text whitespace-pre-wrap text-[11.5px] leading-relaxed text-[var(--text-muted)]">
                {item.description}
              </p>
            )}
          </div>
        </div>
        {onOpenConversation && item.conversationId && (
          <IconButton
            size="xs"
            variant="ghost"
            label={zh ? '定位所属对话' : 'Open chat'}
            onClick={() => onOpenConversation(item.conversationId)}
          >
            <MessageSquare size={12} />
          </IconButton>
        )}
      </div>

      {item.links.length > 0 && (
        <div className="mt-2.5">
          <ItemLinksRow
            links={item.links}
            homePath={homePath}
            onOpenConversation={onOpenConversation}
          />
        </div>
      )}

      {asks.length > 0 && (
        <div className="mt-3 space-y-2.5">
          {asks.map((ask) => {
            const chosen = selectedByAsk[ask.id] ?? []
            const customActive = Boolean(customOpenByAsk[ask.id])
            return (
              <div key={ask.id} className="space-y-1.5">
                <div className="flex items-center gap-1.5">
                  <p className="select-text text-[12px] font-medium text-[var(--text)]">
                    {ask.question}
                  </p>
                  {ask.multi && ask.options.length > 0 && (
                    <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-200">
                      {zh ? '可多选' : 'Multi'}
                    </span>
                  )}
                </div>

                {ask.options.length === 0 ? (
                  <Input
                    value={customByAsk[ask.id] ?? ''}
                    onChange={(val) => setCustomByAsk((prev) => ({ ...prev, [ask.id]: val }))}
                    placeholder={zh ? '输入你的答复…' : 'Type your answer…'}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !e.nativeEvent.isComposing && canSubmit) {
                        e.preventDefault()
                        void handleSubmit()
                      }
                    }}
                  />
                ) : (
                  <>
                    <div className="flex flex-wrap gap-1.5">
                      {ask.options.map((opt, optIdx) => {
                        const active = chosen.includes(opt) && (!customActive || Boolean(ask.multi))
                        const isRecommended = ask.recommended === opt
                        return (
                          <button
                            key={opt}
                            type="button"
                            disabled={submitting}
                            onClick={() => {
                              if (!ask.multi) {
                                setCustomOpenByAsk((prev) => ({ ...prev, [ask.id]: false }))
                              }
                              toggleChoice(ask.id, opt, ask.multi)
                            }}
                            className={`inline-flex items-center gap-1.5 rounded-xl border px-2.5 py-1 text-[12px] transition-all duration-[var(--kv-dur-fast)] active:scale-[0.985] ${
                              active
                                ? 'border-amber-500 bg-[var(--theme-surface)] font-medium text-amber-900 shadow-2xs ring-2 ring-amber-500/20 dark:border-amber-500 dark:text-amber-100'
                                : 'border-amber-200/90 bg-white/80 text-[var(--text)] hover:border-amber-300 hover:bg-[var(--theme-surface)] dark:border-neutral-700 dark:bg-neutral-900/60'
                            }`}
                          >
                            {active ? (
                              <Check
                                size={11.5}
                                strokeWidth={2.5}
                                className="shrink-0 text-amber-600 dark:text-amber-400"
                              />
                            ) : optIdx < 9 ? (
                              <span
                                aria-hidden="true"
                                className="inline-flex h-4 min-w-[16px] items-center justify-center rounded bg-amber-500/10 px-1 font-mono text-[10px] font-medium text-amber-700/80 dark:text-amber-300/80"
                              >
                                {optIdx + 1}
                              </span>
                            ) : null}
                            <span>{opt}</span>
                            {isRecommended && (
                              <span className="inline-flex items-center gap-0.5 rounded-md bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300">
                                <Star size={9.5} className="fill-current" aria-hidden="true" />
                                <span>{zh ? '推荐' : 'Rec'}</span>
                              </span>
                            )}
                          </button>
                        )
                      })}
                      <button
                        type="button"
                        disabled={submitting}
                        onClick={() => {
                          setCustomOpenByAsk((prev) => {
                            const nextOpen = !prev[ask.id]
                            if (nextOpen && !ask.multi) {
                              setSelectedByAsk((sel) => ({ ...sel, [ask.id]: [] }))
                            }
                            return { ...prev, [ask.id]: nextOpen }
                          })
                        }}
                        className={`inline-flex items-center gap-1 rounded-xl border border-dashed px-2.5 py-1 text-[12px] transition-colors duration-[var(--kv-dur-fast)] ${
                          customActive
                            ? 'border-amber-500 bg-[var(--theme-surface)] font-medium text-amber-900 dark:text-amber-100'
                            : 'border-amber-300/80 text-[var(--text-muted)] hover:border-amber-400 hover:text-[var(--text)] dark:border-neutral-700'
                        }`}
                      >
                        {zh ? '其他…' : 'Other…'}
                      </button>
                    </div>
                    <SmoothCollapse open={customActive}>
                      <div className="pt-1">
                        <Input
                          value={customByAsk[ask.id] ?? ''}
                          onChange={(val) => setCustomByAsk((prev) => ({ ...prev, [ask.id]: val }))}
                          placeholder={zh ? '填写自定义选项…' : 'Custom answer…'}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' && !e.nativeEvent.isComposing && canSubmit) {
                              e.preventDefault()
                              void handleSubmit()
                            }
                          }}
                        />
                      </div>
                    </SmoothCollapse>
                  </>
                )}
              </div>
            )
          })}
        </div>
      )}

      <div className="mt-3 space-y-2 border-t border-amber-200/60 pt-2.5 dark:border-amber-800/40">
        <Input
          value={note}
          onChange={setNote}
          placeholder={zh ? '补充说明或直接输入指令…' : 'Add a note or custom instruction…'}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing && canSubmit) {
              e.preventDefault()
              void handleSubmit()
            }
          }}
        />
        <div className="flex items-center justify-between gap-2">
          <Button
            size="sm"
            variant="ghost"
            disabled={submitting}
            onClick={() => onCancelItem(item)}
          >
            <XCircle size={12} />
            <span>{zh ? '取消事项' : 'Cancel'}</span>
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={submitting || !canSubmit}
            onClick={() => void handleSubmit()}
          >
            <CheckCircle2 size={13} />
            <span>
              {submitting
                ? zh
                  ? '正在唤醒…'
                  : 'Waking…'
                : zh
                  ? '提交拍板并唤醒'
                  : 'Answer & Wake Bot'}
            </span>
          </Button>
        </div>
      </div>
    </div>
  )
}

type StatusFilter = 'open' | 'needs_you' | 'closed'

const FILTER_TABS: StatusFilter[] = ['open', 'needs_you', 'closed']

export function BotItemsPanel({
  botId,
  active,
  lang,
  onOpenConversation,
}: {
  botId: string
  active: boolean
  lang: Lang
  onOpenConversation?: (id: string) => void
}) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])

  const [items, setItems] = useState<BotItem[]>([])
  const [loading, setLoading] = useState(false)
  const [filterMode, setFilterMode] = useState<StatusFilter>('open')
  const [searchQuery, setSearchQuery] = useState('')
  const [creating, setCreating] = useState(false)
  const [newTitle, setNewTitle] = useState('')
  const [newDoneMeans, setNewDoneMeans] = useState('')
  const [newDescription, setNewDescription] = useState('')
  const [savingNew, setSavingNew] = useState(false)

  const [expandedNumber, setExpandedNumber] = useState<number | null>(null)
  const [detailCache, setDetailCache] = useState<Record<number, BotItemDetail>>({})
  const [commentDraft, setCommentDraft] = useState('')
  const [sendingComment, setSendingComment] = useState(false)

  const showClosed = filterMode === 'closed'
  const segIndex = Math.max(0, FILTER_TABS.indexOf(filterMode))

  const loadDetail = useCallback(
    async (itemNumber: number) => {
      try {
        const detail = await api.botsGetItemDetail(botId, itemNumber)
        setDetailCache((prev) => ({ ...prev, [itemNumber]: detail }))
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [botId],
  )

  const loadItems = useCallback(async () => {
    if (!botId) return
    setLoading(true)
    try {
      const list = await api.botsListItems(botId, showClosed)
      setItems(list)
      if (active && bot?.unseenItemActivity) {
        const maxLoaded = list.reduce((mx, it) => Math.max(mx, it.lastEventId || 0), 0)
        void api
          .botsMarkItemsSeen(botId, maxLoaded > 0 ? maxLoaded : undefined)
          .catch(() => {})
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setLoading(false)
    }
  }, [active, bot?.unseenItemActivity, botId, showClosed])

  useEffect(() => {
    if (!active || !botId) return
    void loadItems()
    if (expandedNumber !== null) {
      void loadDetail(expandedNumber)
    }
  }, [
    active,
    botId,
    showClosed,
    bot?.itemsLastEventId,
    bot?.needsYouCount,
    bot?.workingCount,
    bot?.waitingCount,
    expandedNumber,
    loadDetail,
    loadItems,
  ])

  const handleToggleExpand = (itemNumber: number) => {
    const next = expandedNumber === itemNumber ? null : itemNumber
    setExpandedNumber(next)
    setCommentDraft('')
    if (next !== null) {
      void loadDetail(next)
    }
  }

  const handleCreateItem = async () => {
    const title = newTitle.trim()
    if (!title || savingNew) return
    setSavingNew(true)
    try {
      await api.botsSaveItem(botId, {
        title,
        doneMeans: newDoneMeans.trim(),
        description: newDescription.trim(),
        status: 'planned',
      })
      setNewTitle('')
      setNewDoneMeans('')
      setNewDescription('')
      setCreating(false)
      await Promise.all([loadItems(), refreshBotsSnapshot()])
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSavingNew(false)
    }
  }

  const handleStatusChange = async (item: BotItem, nextStatus: BotItemStatus) => {
    if (nextStatus === item.status) return
    try {
      await api.botsSaveItem(botId, {
        number: item.number,
        status: nextStatus,
        expectedVersion: item.version,
      })
      await Promise.all([loadItems(), refreshBotsSnapshot()])
      if (expandedNumber === item.number) {
        void loadDetail(item.number)
      }
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleSendComment = async (item: BotItem) => {
    const body = commentDraft.trim()
    if (!body || sendingComment) return
    setSendingComment(true)
    try {
      await api.botsCommentItem(botId, item.number, body)
      setCommentDraft('')
      await Promise.all([loadItems(), loadDetail(item.number), refreshBotsSnapshot()])
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSendingComment(false)
    }
  }

  const filteredItems = useMemo(() => {
    const q = searchQuery.trim().toLowerCase()
    return items.filter((it) => {
      if (filterMode === 'needs_you' && it.status !== 'needs_you') return false
      if (filterMode === 'closed' && it.status !== 'done' && it.status !== 'canceled') return false
      if (!q) return true
      return (
        it.title.toLowerCase().includes(q)
        || it.description.toLowerCase().includes(q)
        || `#${it.number}` === q
      )
    })
  }, [filterMode, items, searchQuery])

  const needsYouItems = useMemo(
    () => (filterMode === 'closed' ? [] : filteredItems.filter((i) => i.status === 'needs_you')),
    [filterMode, filteredItems],
  )
  const otherItems = useMemo(
    () => filteredItems.filter((i) => i.status !== 'needs_you'),
    [filteredItems],
  )

  const liveNeedsYouCount = bot?.needsYouCount ?? needsYouItems.length
  const liveActiveCount =
    bot !== undefined
      ? (bot.workingCount || 0) + (bot.waitingCount || 0) + (bot.needsYouCount || 0)
      : items.filter((i) => i.status !== 'done' && i.status !== 'canceled').length

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 顶栏滑块分段筛选与动作区 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--theme-surface-border)] px-3 py-2">
        <div
          className="kv-bot-segment grid-cols-3"
          style={
            {
              '--seg-count': 3,
              '--seg-index': segIndex,
            } as CSSProperties
          }
          role="group"
          aria-label={zh ? '事项筛选' : 'Filter items'}
        >
          <span className="kv-bot-segment-thumb" aria-hidden="true" />
          <button
            type="button"
            aria-pressed={filterMode === 'open'}
            onClick={() => setFilterMode('open')}
            className="kv-bot-segment-btn"
          >
            <span>{zh ? '推进中' : 'Open'}</span>
            {liveActiveCount > 0 && (
              <span
                aria-hidden="true"
                className="rounded-full bg-neutral-500/12 px-1.5 text-[10px] tabular-nums text-[var(--text-muted)]"
              >
                {liveActiveCount}
              </span>
            )}
          </button>
          <button
            type="button"
            aria-pressed={filterMode === 'needs_you'}
            onClick={() => setFilterMode('needs_you')}
            className="kv-bot-segment-btn"
          >
            <span>{zh ? '待拍板' : 'Needs you'}</span>
            {liveNeedsYouCount > 0 && (
              <span
                aria-hidden="true"
                className="kv-bot-pop rounded-full bg-amber-500/18 px-1.5 text-[10px] font-semibold tabular-nums text-amber-700 dark:text-amber-300"
              >
                {liveNeedsYouCount}
              </span>
            )}
          </button>
          <button
            type="button"
            aria-pressed={filterMode === 'closed'}
            onClick={() => setFilterMode('closed')}
            className="kv-bot-segment-btn"
          >
            <span>{zh ? '已完结' : 'Closed'}</span>
          </button>
        </div>

        <div className="flex items-center gap-1">
          <IconButton
            size="xs"
            label={zh ? '刷新事项' : 'Refresh items'}
            onClick={() => void loadItems()}
          >
            <RefreshCw size={13} className={loading ? 'kv-bot-spin' : ''} />
          </IconButton>
          <Button
            size="sm"
            variant={creating ? 'primary' : undefined}
            onClick={() => setCreating((v) => !v)}
          >
            <Plus
              size={13}
              className={`transition-transform duration-[var(--kv-dur-fast)] ${creating ? 'rotate-45' : ''}`}
            />
            <span>{zh ? '新建事项' : 'New Item'}</span>
          </Button>
        </div>
      </div>

      {loading && items.length > 0 && (
        <div className="kv-bot-progress shrink-0" aria-hidden="true" />
      )}

      {items.length > 4 && (
        <div className="shrink-0 border-b border-[var(--theme-surface-border)] px-3 py-2">
          <SearchInput
            value={searchQuery}
            onChange={setSearchQuery}
            clearLabel={zh ? '清空搜索' : 'Clear search'}
            placeholder={zh ? '搜索事项标题或 #编号…' : 'Filter items…'}
          />
        </div>
      )}

      <div className="custom-scrollbar min-h-0 flex-1 space-y-2.5 overflow-y-auto p-3">
        {/* 平滑展开的新建事项卡片 */}
        <SmoothCollapse open={creating}>
          <div className="space-y-2 rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3 shadow-2xs">
            <p className="text-[12px] font-semibold text-[var(--text)]">
              {zh ? '新建交付事项' : 'Create Deliverable Item'}
            </p>
            <Input
              value={newTitle}
              onChange={setNewTitle}
              placeholder={zh ? '事项标题（例如：整理本周竞品动态）' : 'Item title'}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.nativeEvent.isComposing && newTitle.trim()) {
                  e.preventDefault()
                  void handleCreateItem()
                }
              }}
            />
            <Input
              value={newDoneMeans}
              onChange={setNewDoneMeans}
              placeholder={zh ? '验收标准（选填，例如：输出一页结论卡）' : 'Done means (optional)'}
            />
            <TextArea
              rows={2}
              value={newDescription}
              onChange={setNewDescription}
              placeholder={zh ? '补充背景说明（选填）' : 'Context / notes (optional)'}
            />
            <div className="flex justify-end gap-1.5 pt-0.5">
              <Button size="sm" variant="ghost" onClick={() => setCreating(false)}>
                {zh ? '取消' : 'Cancel'}
              </Button>
              <Button
                size="sm"
                variant="primary"
                disabled={!newTitle.trim() || savingNew}
                onClick={() => void handleCreateItem()}
              >
                {zh ? '创建' : 'Create'}
              </Button>
            </div>
          </div>
        </SmoothCollapse>

        {/* Needs You 优先拍板区 */}
        {needsYouItems.length > 0 && (
          <section className="space-y-2.5" aria-label={zh ? '待你拍板' : 'Needs your input'}>
            {needsYouItems.map((item) => (
              <NeedsYouDecisionCard
                key={`${item.uid}-${item.version}`}
                botId={botId}
                item={item}
                homePath={bot?.homePath}
                zh={zh}
                onOpenConversation={onOpenConversation}
                onCancelItem={(target) => void handleStatusChange(target, 'canceled')}
                onResolved={(updated) => {
                  setItems((prev) =>
                    prev.map((curr) => (curr.uid === updated.uid ? updated : curr)),
                  )
                  void loadItems()
                }}
              />
            ))}
          </section>
        )}

        {/* 常规事项列表 */}
        {otherItems.length > 0 ? (
          <div className="space-y-2">
            {otherItems.map((item) => {
              const badge = statusBadge(item.status, zh)
              const expanded = expandedNumber === item.number
              const detail = detailCache[item.number]
              const isClosed = item.status === 'done' || item.status === 'canceled'
              const statusSelectOptions = OWNER_STATUS_OPTIONS.map((o) => ({
                value: o.value,
                label: zh ? o.labelZh : o.labelEn,
              }))

              return (
                <div
                  key={item.uid}
                  className={`rounded-2xl border bg-[var(--theme-surface)] transition-colors duration-[var(--kv-dur-fast)] ${
                    expanded
                      ? 'border-neutral-300/90 shadow-2xs dark:border-neutral-700'
                      : 'border-[var(--theme-surface-border)] hover:border-neutral-300/75 dark:hover:border-neutral-700/80'
                  }`}
                >
                  <div className="group/item flex items-start gap-1 pr-2.5">
                    <button
                      type="button"
                      onClick={() => handleToggleExpand(item.number)}
                      aria-expanded={expanded}
                      className="flex min-w-0 flex-1 items-start gap-2.5 px-3 py-2.5 text-left"
                    >
                      <ItemStatusGlyph status={item.status} className="mt-[3px]" />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5">
                          <span className="font-mono text-[11px] text-[var(--text-muted)]">
                            #{item.number}
                          </span>
                          <span
                            className={`min-w-0 flex-1 truncate text-[12.5px] font-medium ${
                              isClosed
                                ? 'text-[var(--text-muted)] line-through'
                                : 'text-[var(--text)]'
                            }`}
                          >
                            {item.title}
                          </span>
                        </div>
                        {item.waitSummary && item.status === 'waiting' && (
                          <p className="mt-1 flex items-center gap-1 truncate text-[11.5px] text-violet-700 dark:text-violet-300">
                            <Clock size={11} className="shrink-0" />
                            <span className="truncate">{item.waitSummary}</span>
                          </p>
                        )}
                        {item.doneMeans && !expanded && (
                          <p className="mt-0.5 truncate text-[11.5px] text-[var(--text-muted)]">
                            {zh ? '验收：' : 'Done: '}
                            {item.doneMeans}
                          </p>
                        )}
                      </div>
                    </button>

                    <div className="flex shrink-0 items-center gap-1 py-2">
                      {!isClosed && (
                        <IconButton
                          size="xs"
                          variant="ghost"
                          label={zh ? '标记为已完成' : 'Mark done'}
                          className="opacity-0 transition-opacity duration-[var(--kv-dur-fast)] group-hover/item:opacity-100 focus-visible:opacity-100"
                          onClick={() => void handleStatusChange(item, 'done')}
                        >
                          <Check size={12} className="text-emerald-600 dark:text-emerald-400" />
                        </IconButton>
                      )}
                      {onOpenConversation && item.conversationId && !expanded && (
                        <IconButton
                          size="xs"
                          variant="ghost"
                          label={zh ? '定位对话' : 'Open Chat'}
                          className="opacity-0 transition-opacity duration-[var(--kv-dur-fast)] group-hover/item:opacity-100 focus-visible:opacity-100"
                          onClick={() => onOpenConversation(item.conversationId)}
                        >
                          <MessageSquare size={12} />
                        </IconButton>
                      )}
                      <span
                        className={`shrink-0 rounded-full px-2 py-0.5 text-[10.5px] font-medium ${badge.cls}`}
                      >
                        {badge.label}
                      </span>
                      <ChevronRight
                        size={13}
                        aria-hidden="true"
                        className={`shrink-0 text-[var(--text-muted)] transition-transform duration-[var(--kv-dur-fast)] ${
                          expanded ? 'rotate-90 text-[var(--text)]' : ''
                        }`}
                      />
                    </div>
                  </div>

                  <SmoothCollapse open={expanded}>
                    <div className="space-y-2.5 border-t border-[var(--theme-surface-border)] px-3 pb-3 pt-2.5 text-[12px]">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-1.5">
                          <span className="text-[11.5px] text-[var(--text-muted)]">
                            {zh ? '状态流转' : 'Status'}
                          </span>
                          {onOpenConversation && item.conversationId && (
                            <Button
                              size="sm"
                              variant="ghost"
                              onClick={() => onOpenConversation(item.conversationId)}
                            >
                              <MessageSquare size={12} />
                              <span>{zh ? '定位对话' : 'Open Chat'}</span>
                            </Button>
                          )}
                        </div>
                        <div className="w-36">
                          <Select
                            ariaLabel={zh ? '切换事项状态' : 'Change item status'}
                            value={item.status}
                            onChange={(val) => void handleStatusChange(item, val as BotItemStatus)}
                            options={statusSelectOptions}
                          />
                        </div>
                      </div>

                      {item.doneMeans && (
                        <div className="rounded-xl bg-[var(--theme-surface-soft)] px-2.5 py-2">
                          <span className="text-[10.5px] font-medium text-[var(--text-muted)]">
                            {zh ? '完成标准' : 'Done Means'}
                          </span>
                          <p className="mt-0.5 select-text whitespace-pre-wrap text-[12px] text-[var(--text)]">
                            {item.doneMeans}
                          </p>
                        </div>
                      )}

                      {item.description && (
                        <div>
                          <span className="text-[11px] font-medium text-[var(--text-muted)]">
                            {zh ? '详情说明' : 'Description'}
                          </span>
                          <p className="mt-0.5 select-text whitespace-pre-wrap leading-relaxed text-[var(--text)]">
                            {item.description}
                          </p>
                        </div>
                      )}

                      {item.closeNote && (
                        <div className="select-text rounded-xl border border-emerald-200/70 bg-emerald-50/55 p-2.5 text-[11.5px] text-[var(--text)] dark:border-emerald-900/50 dark:bg-emerald-950/20">
                          <span className="font-medium text-emerald-800 dark:text-emerald-300">
                            {zh ? '结项结论：' : 'Close note: '}
                          </span>
                          {item.closeNote}
                        </div>
                      )}

                      {item.links.length > 0 && (
                        <div className="space-y-1">
                          <span className="text-[11px] font-medium text-[var(--text-muted)]">
                            {zh ? '关联委派与产物' : 'Links'}
                          </span>
                          <ItemLinksRow
                            links={item.links}
                            homePath={bot?.homePath}
                            onOpenConversation={onOpenConversation}
                          />
                        </div>
                      )}

                      {/* 备注追加（支持 Enter 快捷提交） */}
                      <div className="flex items-center gap-1.5 pt-0.5">
                        <div className="min-w-0 flex-1">
                          <Input
                            value={commentDraft}
                            onChange={setCommentDraft}
                            placeholder={zh ? '追加备注并唤醒跟进…' : 'Add comment…'}
                            onKeyDown={(e) => {
                              if (
                                e.key === 'Enter'
                                && !e.nativeEvent.isComposing
                                && commentDraft.trim()
                              ) {
                                e.preventDefault()
                                void handleSendComment(item)
                              }
                            }}
                          />
                        </div>
                        <Button
                          size="sm"
                          disabled={!commentDraft.trim() || sendingComment}
                          onClick={() => void handleSendComment(item)}
                        >
                          <MessageSquarePlus size={13} />
                          <span>{zh ? '记录' : 'Post'}</span>
                        </Button>
                      </div>

                      {/* 纵向串联动态时间线 */}
                      {detail && detail.events.length > 0 && (
                        <div className="space-y-1.5 border-t border-[var(--theme-surface-border)] pt-2.5">
                          <span className="text-[11px] font-medium text-[var(--text-muted)]">
                            {zh ? '动态记录' : 'Activity'}
                          </span>
                          <div className="kv-bot-timeline custom-scrollbar max-h-44 space-y-2 overflow-y-auto pr-1 text-[11.5px]">
                            {detail.events.slice(0, 15).map((ev) => (
                              <div key={ev.id} className="relative flex items-start gap-2">
                                <EventTimelineNode ev={ev} />
                                <div className="flex min-w-0 flex-1 items-baseline justify-between gap-2 pt-0.5">
                                  <span className="select-text leading-snug text-[var(--text)]">
                                    {formatItemEvent(ev, zh)}
                                  </span>
                                  <span className="shrink-0 tabular-nums text-[10.5px] text-[var(--text-muted)]">
                                    {formatEventTimestamp(ev.createdAt)}
                                  </span>
                                </div>
                              </div>
                            ))}
                          </div>
                        </div>
                      )}
                    </div>
                  </SmoothCollapse>
                </div>
              )
            })}
          </div>
        ) : needsYouItems.length === 0 && !creating ? (
          <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-4 py-10 text-center">
            <span className="mb-2.5 flex h-10 w-10 items-center justify-center rounded-2xl bg-[var(--theme-surface)] text-[var(--text-muted)] shadow-2xs ring-1 ring-[var(--theme-surface-border)]">
              <ListTodo size={20} strokeWidth={1.65} />
            </span>
            <p className="text-[13px] font-medium text-[var(--text)]">
              {filterMode === 'closed'
                ? zh
                  ? '暂无已完结的历史事项'
                  : 'No closed items yet'
                : filterMode === 'needs_you'
                  ? zh
                    ? '当前没有需要你拍板的事项'
                    : 'Nothing waiting on your decision'
                  : zh
                    ? '当前没有跟进中的事项'
                    : 'No active items right now'}
            </p>
            <p className="mt-1 max-w-[240px] text-[11.5px] leading-relaxed text-[var(--text-muted)]">
              {zh
                ? '在对话里交代跨轮次任务、委派子代理或需要你拍板时，事项会自动挂到这里。'
                : 'Multi-step deliverables, background delegations, and decisions will appear here.'}
            </p>
            {filterMode === 'open' && (
              <div className="mt-3">
                <Button size="sm" onClick={() => setCreating(true)}>
                  <Plus size={13} />
                  <span>{zh ? '手动创建一项' : 'Create Item'}</span>
                </Button>
              </div>
            )}
          </div>
        ) : null}
      </div>
    </div>
  )
}
