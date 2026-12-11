import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import { createPortal } from 'react-dom'
import {
  AlertCircle,
  ArrowRight,
  Check,
  CheckCircle2,
  ChevronRight,
  Clock,
  Copy,
  ExternalLink,
  FileText,
  FolderOpen,
  GitFork,
  Link2,
  ListTodo,
  MessageSquare,
  MessageSquarePlus,
  MoreHorizontal,
  Pause,
  Pencil,
  Play,
  Plus,
  Settings,
  Sparkles,
  Star,
  Workflow,
  X,
  XCircle,
} from 'lucide-react'
import type { AutomationMeta } from '../../api/automationContracts'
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
import { copyToClipboard } from '../../utils/clipboard'
import { chatApi } from '../api'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { useScheduledTasks } from '../scheduledTasks/useScheduledTasks'
import { BotAvatar } from './BotAvatar'
import { SmoothCollapse } from './SmoothCollapse'
import { botErrorMessage, findBotById, markBotActivitySeen, refreshBotsSnapshot, useBotsSnapshot } from './botsStore'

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

function statusTextTone(status: BotItemStatus): string {
  switch (status) {
    case 'needs_you':
      return 'text-amber-700 dark:text-amber-300 font-medium'
    case 'working':
      return 'text-sky-700 dark:text-sky-300'
    case 'waiting':
      return 'text-violet-700 dark:text-violet-300'
    case 'done':
      return 'text-emerald-700 dark:text-emerald-400'
    case 'canceled':
    case 'planned':
    default:
      return 'text-[var(--text-muted)]'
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
  const dotBase =
    'flex h-[18px] w-[18px] shrink-0 items-center justify-center rounded-full bg-[color-mix(in_srgb,var(--theme-surface-soft)_88%,transparent)] backdrop-blur-[2px]'
  if (ev.kind === 'made') {
    return (
      <span className={`${dotBase} text-blue-600 dark:text-blue-400`}>
        <Plus size={11} strokeWidth={2.3} />
      </span>
    )
  }
  if (ev.kind === 'status') {
    const to = typeof data.to === 'string' ? data.to : ''
    if (to === 'done') {
      return (
        <span className={`${dotBase} text-emerald-600 dark:text-emerald-400`}>
          <CheckCircle2 size={11} strokeWidth={2.2} />
        </span>
      )
    }
    if (to === 'canceled') {
      return (
        <span className={`${dotBase} text-neutral-400`}>
          <XCircle size={11} strokeWidth={2} />
        </span>
      )
    }
    return (
      <span className={`${dotBase} text-sky-600 dark:text-sky-400`}>
        <ArrowRight size={11} strokeWidth={2.2} />
      </span>
    )
  }
  if (ev.kind === 'commented') {
    const isDecision = Array.isArray(data.resolvedLines) || Boolean(data.answers)
    return (
      <span
        className={`${dotBase} ${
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
      <span className={`${dotBase} text-violet-600 dark:text-violet-400`}>
        <Link2 size={10.5} strokeWidth={2.1} />
      </span>
    )
  }
  if (ev.kind === 'wait_ended') {
    return (
      <span className={`${dotBase} text-emerald-600 dark:text-emerald-400`}>
        <Clock size={10.5} strokeWidth={2.1} />
      </span>
    )
  }
  return (
    <span className={`${dotBase} text-[var(--text-muted)]`}>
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
            } else if (link.kind === 'automation') {
              window.location.hash = `#chat/automations/${encodeURIComponent(link.ref)}`
            } else if (link.kind === 'file') {
              const targetPath = resolveFileLinkPath(link.ref, homePath)
              void api.openLocalFile(targetPath).catch((err) => notifyError(botErrorMessage(err)))
            } else if (link.kind === 'url') {
              if (/^https?:\/\//i.test(link.ref.trim())) {
                window.open(link.ref.trim(), '_blank', 'noopener,noreferrer')
              }
            }
          }}
          className="inline-flex max-w-full items-center gap-1.5 rounded-md bg-[color-mix(in_srgb,var(--text)_5.5%,transparent)] px-2 py-0.5 text-[11.5px] text-[var(--text)] transition-colors duration-[var(--kv-dur-fast)] hover:bg-[color-mix(in_srgb,var(--text)_9%,transparent)]"
        >
          {link.kind === 'delegation' ? (
            <GitFork size={11} className="shrink-0 text-blue-500" />
          ) : link.kind === 'schedule' ? (
            <Clock size={11} className="shrink-0 text-violet-500" />
          ) : link.kind === 'automation' ? (
            <Workflow size={11} className="shrink-0 text-amber-600" />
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
  onConflict,
  onCancelItem,
}: {
  botId: string
  item: BotItem
  homePath?: string
  zh: boolean
  onOpenConversation?: (id: string) => void
  onResolved: (updated: BotItem) => void
  onConflict: () => void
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
        item.version,
        effectiveAnswers,
        note.trim() || null,
        requestId,
      )
      onResolved(updated)
      await refreshBotsSnapshot()
    } catch (err) {
      const message = botErrorMessage(err)
      notifyError(message)
      if (message.startsWith('conflict:')) onConflict()
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div
      className="kv-bot-card-in rounded-xl border border-amber-300/70 bg-amber-50/55 px-3 py-2.5 dark:border-amber-800/60 dark:bg-amber-950/20"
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
        <div className="flex min-w-0 flex-1 items-start gap-2">
          <AlertCircle size={14} className="mt-0.5 shrink-0 text-amber-600 dark:text-amber-400" aria-hidden="true" />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 text-[12.5px] font-semibold text-[var(--text)]">
              <span className="font-mono text-[11px] text-amber-700 dark:text-amber-300">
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
              <p className="mt-0.5 select-text whitespace-pre-wrap text-[11.5px] leading-relaxed text-[var(--text-muted)]">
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
        <div className="mt-2">
          <ItemLinksRow
            links={item.links}
            homePath={homePath}
            onOpenConversation={onOpenConversation}
          />
        </div>
      )}

      {asks.length > 0 && (
        <div className="mt-2.5 space-y-2">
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
                    <span className="text-[10.5px] text-amber-700 dark:text-amber-300">
                      {zh ? '· 可多选' : '· Multi'}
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
                            className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[12px] transition-colors duration-[var(--kv-dur-fast)] ${
                              active
                                ? 'border-amber-500 bg-[var(--theme-surface)] font-medium text-amber-900 dark:border-amber-500 dark:text-amber-100'
                                : 'border-transparent bg-[var(--theme-surface)]/85 text-[var(--text)] hover:bg-[var(--theme-surface)]'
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
                                className="font-mono text-[10.5px] text-[var(--text-muted)]"
                              >
                                {optIdx + 1}
                              </span>
                            ) : null}
                            <span>{opt}</span>
                            {isRecommended && (
                              <span className="inline-flex items-center gap-0.5 text-[10.5px] font-medium text-amber-700 dark:text-amber-300">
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
                        className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[12px] transition-colors duration-[var(--kv-dur-fast)] ${
                          customActive
                            ? 'border-amber-500 bg-[var(--theme-surface)] font-medium text-amber-900 dark:text-amber-100'
                            : 'border-transparent text-[var(--text-muted)] hover:bg-[var(--theme-surface)]/70 hover:text-[var(--text)]'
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

      <div className="mt-2.5 space-y-2">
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

export function BotItemsPanel({
  botId,
  active,
  lang,
  onOpenConversation,
  onOpenSettings,
}: {
  botId: string
  active: boolean
  lang: Lang
  onOpenConversation?: (id: string) => void
  onOpenSettings?: () => void
}) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])
  const scheduledState = useScheduledTasks()

  const [items, setItems] = useState<BotItem[]>([])
  const [loading, setLoading] = useState(false)
  const [showClosed, setShowClosed] = useState(false)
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
  // 请求序号：只有最新一次 list 请求的结果才允许写入状态，避免旧响应覆盖新 Bot 的数据
  const itemsRequestSeq = useRef(0)

  // 切换 Bot 时统一复位所有按 Bot 作用域的状态，避免上一个 Bot 的事项/详情/草稿串到新 Bot。
  // 这里刻意不依赖 active：切换 dock 标签不应丢弃正在编辑的内容。
  useEffect(() => {
    itemsRequestSeq.current += 1
    setItems([])
    setLoading(false)
    setExpandedNumber(null)
    setDetailCache({})
    setCommentDraft('')
    setCreating(false)
    setNewTitle('')
    setNewDoneMeans('')
    setNewDescription('')
  }, [botId])

  const [menuOpen, setMenuOpen] = useState(false)
  const [menuPos, setMenuPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 })
  const moreBtnRef = useRef<HTMLButtonElement>(null)
  const menuRef = useRef<HTMLDivElement>(null)

  const [automationsOpen, setAutomationsOpen] = useState(false)
  const [botTopicIds, setBotTopicIds] = useState<string[]>([])
  const [allAutomations, setAllAutomations] = useState<AutomationMeta[]>([])

  const loadBotAuxData = useCallback(async () => {
    if (!botId) return
    try {
      const [conversations, autoList] = await Promise.all([
        chatApi.getBotConversations(botId),
        api.automationList ? api.automationList().catch(() => []) : Promise.resolve([]),
      ])
      setBotTopicIds(conversations.map(c => c.id))
      setAllAutomations(Array.isArray(autoList) ? autoList : [])
    } catch {
      // Ignore silent background refresh errors
    }
  }, [botId])

  useEffect(() => {
    if (!active || !botId) return
    void loadBotAuxData()
  }, [active, botId, loadBotAuxData])

  useTauriEvent(
    api.onChatConversationsChanged,
    () => {
      if (active && botId) void loadBotAuxData()
    },
    [active, botId, loadBotAuxData],
  )
  useTauriEvent(
    api.onAutomationChanged,
    () => {
      if (active && botId) void loadBotAuxData()
    },
    [active, botId, loadBotAuxData],
  )
  useTauriEvent(
    api.onAutomationRun,
    (ev) => {
      if (active && botId && (ev.kind === 'run_started' || ev.kind === 'run_finished')) {
        void loadBotAuxData()
      }
    },
    [active, botId, loadBotAuxData],
  )

  useLayoutEffect(() => {
    if (!menuOpen || !moreBtnRef.current) return
    const rect = moreBtnRef.current.getBoundingClientRect()
    const left = Math.max(8, Math.min(rect.right - 184, window.innerWidth - 196))
    const top = Math.min(rect.bottom + 6, window.innerHeight - 240)
    setMenuPos({ left, top })
  }, [menuOpen])

  useEffect(() => {
    if (!menuOpen) return
    const onDown = (e: PointerEvent) => {
      const target = e.target as Node
      if (!moreBtnRef.current?.contains(target) && !menuRef.current?.contains(target)) {
        setMenuOpen(false)
      }
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMenuOpen(false)
    }
    document.addEventListener('pointerdown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('pointerdown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [menuOpen])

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
    // 只有最新一次 list 请求的结果才允许写入状态，避免旧响应覆盖新 Bot 的数据
    const seq = ++itemsRequestSeq.current
    setLoading(true)
    try {
      const list = await api.botsListItems(botId, showClosed)
      if (seq !== itemsRequestSeq.current) return
      setItems(list)
      if (active && bot?.unseenItemActivity) {
        const maxLoaded = list.reduce((mx, it) => Math.max(mx, it.lastEventId || 0), 0)
        markBotActivitySeen(botId, Math.max(bot.itemsLastEventId || 0, maxLoaded))
      }
    } catch (err) {
      if (seq !== itemsRequestSeq.current) return
      notifyError(botErrorMessage(err))
    } finally {
      if (seq === itemsRequestSeq.current) setLoading(false)
    }
  }, [active, bot?.itemsLastEventId, bot?.unseenItemActivity, botId, showClosed])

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
      if (showClosed && it.status !== 'done' && it.status !== 'canceled') return false
      if (!showClosed && (it.status === 'done' || it.status === 'canceled')) return false
      if (!q) return true
      return (
        it.title.toLowerCase().includes(q)
        || it.description.toLowerCase().includes(q)
        || `#${it.number}` === q
      )
    })
  }, [items, searchQuery, showClosed])

  const needsYouItems = useMemo(
    () => (showClosed ? [] : filteredItems.filter((i) => i.status === 'needs_you')),
    [filteredItems, showClosed],
  )
  const otherItems = useMemo(
    () => filteredItems.filter((i) => i.status !== 'needs_you'),
    [filteredItems],
  )

  const botScheduledTasks = useMemo(() => {
    if (!scheduledState.tasks) return []
    const ownedConvIds = new Set<string>(botTopicIds)
    if (bot?.homeConversationId) ownedConvIds.add(bot.homeConversationId)
    if (ownedConvIds.size === 0) return []
    return scheduledState.tasks.filter((t) => ownedConvIds.has(t.conversationId))
  }, [bot?.homeConversationId, botTopicIds, scheduledState.tasks])

  const botAutomations = useMemo(() => {
    if (!botId || allAutomations.length === 0) return []
    const linkedIds = new Set<string>()
    for (const it of items) {
      for (const link of it.links) {
        if (link.kind === 'automation') linkedIds.add(link.ref)
      }
    }
    return allAutomations.filter(
      (meta) => meta.botIds?.includes(botId) || linkedIds.has(meta.id),
    )
  }, [allAutomations, botId, items])

  const totalScheduledAndAuto = botScheduledTasks.length + botAutomations.length

  const subtitleText = useMemo(() => {
    if (!bot) return ''
    if (bot.paused) return zh ? '已暂停自动唤醒' : 'Paused'
    if (bot.needsYouCount > 0) {
      return zh ? `${bot.needsYouCount} 项等待你拍板` : `${bot.needsYouCount} waiting on you`
    }
    if (bot.workingCount > 0) {
      return zh ? `${bot.workingCount} 项正在推进` : `${bot.workingCount} working`
    }
    return bot.soulSummary || (zh ? '独立家目录与长期记忆已就绪' : 'Ready')
  }, [bot, zh])

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 主页顶部数字员工身份名片（头像 + 名称简介 + ⚙️ 设置 + ⋯ 更多） */}
      {bot && (
        <div className="shrink-0 px-3.5 pb-1.5 pt-3">
          <div
            className="kv-bot-profile-card flex items-center gap-3 px-3.5 py-3"
            style={{ '--bot-accent': bot.color } as CSSProperties}
          >
            <div className="relative shrink-0">
              <BotAvatar
                avatar={bot.avatar}
                color={bot.color}
                size={40}
                paused={bot.paused}
                cutout={!bot.paused}
              />
              {!bot.paused && (
                <span
                  aria-hidden="true"
                  className={`pointer-events-none absolute -bottom-0.5 -right-0.5 h-2.5 w-2.5 rounded-full ${
                    bot.needsYouCount > 0
                      ? 'bg-amber-500'
                      : bot.workingCount > 0
                        ? 'bg-sky-500'
                        : 'bg-neutral-300 dark:bg-neutral-600'
                  }`}
                />
              )}
            </div>

            <div className="min-w-0 flex-1">
              <div className="truncate text-[14.5px] font-semibold leading-5 text-[var(--text)]">
                {bot.name}
              </div>
              <div className="mt-0.5 truncate text-[11.5px] leading-4 text-[var(--text-muted)]">
                {subtitleText}
              </div>
            </div>

            <div className="flex shrink-0 items-center gap-0.5">
              {onOpenSettings && (
                <IconButton
                  size="sm"
                  variant="ghost"
                  label={zh ? 'Bot 设置' : 'Bot Settings'}
                  onClick={onOpenSettings}
                >
                  <Settings size={15} strokeWidth={1.75} />
                </IconButton>
              )}
              <button
                ref={moreBtnRef}
                type="button"
                aria-label={zh ? '更多操作' : 'More'}
                title={zh ? '更多操作' : 'More'}
                onClick={() => setMenuOpen((v) => !v)}
                className="kv-icon-btn sm ghost"
              >
                <MoreHorizontal size={15} strokeWidth={1.75} />
              </button>
            </div>
          </div>
        </div>
      )}

      {menuOpen &&
        bot &&
        createPortal(
          <div
            ref={menuRef}
            role="menu"
            style={{ position: 'fixed', left: `${menuPos.left}px`, top: `${menuPos.top}px` }}
            className="kv-menu kv-bot-popover-in z-[240] min-w-[180px]"
          >
            <button
              type="button"
              role="menuitem"
              className="kv-menu-item"
              onClick={() => {
                setMenuOpen(false)
                setShowClosed(false)
                setCreating(true)
              }}
            >
              <Plus strokeWidth={1.75} />
              {zh ? '新建事项' : 'New Item'}
            </button>
            <button
              type="button"
              role="menuitem"
              className="kv-menu-item"
              onClick={() => {
                setMenuOpen(false)
                setShowClosed((v) => !v)
              }}
            >
              <CheckCircle2 strokeWidth={1.75} />
              {showClosed
                ? zh
                  ? '返回推进中事项'
                  : 'Show Active Items'
                : zh
                  ? '查看已完结事项'
                  : 'Show Closed Items'}
            </button>
            <button
              type="button"
              role="menuitem"
              className="kv-menu-item"
              onClick={() => {
                setMenuOpen(false)
                void api
                  .botsUpdate(bot.id, { paused: !bot.paused })
                  .then(() => refreshBotsSnapshot())
                  .catch((err) => notifyError(botErrorMessage(err)))
              }}
            >
              {bot.paused ? <Play strokeWidth={1.75} /> : <Pause strokeWidth={1.75} />}
              {bot.paused ? (zh ? '恢复运行' : 'Resume Bot') : zh ? '暂停此 Bot' : 'Pause Bot'}
            </button>
            <div className="my-1 border-t border-[var(--theme-surface-border)]" />
            <button
              type="button"
              role="menuitem"
              className="kv-menu-item"
              onClick={() => {
                setMenuOpen(false)
                void copyToClipboard(bot.homePath)
              }}
            >
              <Copy strokeWidth={1.75} />
              {zh ? '复制家目录路径' : 'Copy Home Path'}
            </button>
            <button
              type="button"
              role="menuitem"
              className="kv-menu-item"
              onClick={() => {
                setMenuOpen(false)
                void api
                  .openLocalFile(bot.homePath)
                  .catch((err) => notifyError(botErrorMessage(err)))
              }}
            >
              <FolderOpen strokeWidth={1.75} />
              {zh ? '打开家目录' : 'Open Home Folder'}
            </button>
          </div>,
          document.body,
        )}

      {loading && items.length > 0 && (
        <div className="kv-bot-progress shrink-0" aria-hidden="true" />
      )}

      <div className="custom-scrollbar flex min-h-0 flex-1 flex-col overflow-y-auto px-3.5 pb-4 pt-1.5">
        {/* 已完结筛选提示芯片 */}
        {showClosed && (
          <div className="mb-2 flex items-center justify-between px-1 text-[11.5px] text-[var(--text-muted)]">
            <span>{zh ? '已完结与已取消事项' : 'Closed items'}</span>
            <button
              type="button"
              onClick={() => setShowClosed(false)}
              className="kv-bot-ghost-hover inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 hover:text-[var(--text)]"
            >
              <X size={11} />
              <span>{zh ? '返回推进中' : 'Back'}</span>
            </button>
          </div>
        )}

        {items.length > 5 && (
          <div className="mb-2 px-0.5">
            <SearchInput
              value={searchQuery}
              onChange={setSearchQuery}
              clearLabel={zh ? '清空搜索' : 'Clear search'}
              placeholder={zh ? '搜索事项标题或 #编号…' : 'Filter items…'}
            />
          </div>
        )}

        {/* 新建事项表单卡 */}
        <SmoothCollapse open={creating}>
          <div className="kv-bot-panel-card mb-2.5 space-y-2 p-3">
            <p className="text-[12px] font-medium text-[var(--text-muted)]">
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
          <section className="mb-2.5 space-y-2" aria-label={zh ? '待你拍板' : 'Needs your input'}>
            {needsYouItems.map((item) => (
              <NeedsYouDecisionCard
                key={`${item.uid}-${item.version}`}
                botId={botId}
                item={item}
                homePath={bot?.homePath}
                zh={zh}
                onOpenConversation={onOpenConversation}
                onCancelItem={(target) => void handleStatusChange(target, 'canceled')}
                onConflict={loadItems}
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

        {/* 常规事项列表或极简留白空态 */}
        {otherItems.length > 0 ? (
          <div className="kv-bot-panel-card kv-bot-panel-divide">
            {otherItems.map((item) => {
              const expanded = expandedNumber === item.number
              const detail = detailCache[item.number]
              const isClosed = item.status === 'done' || item.status === 'canceled'
              const statusSelectOptions = OWNER_STATUS_OPTIONS.map((o) => ({
                value: o.value,
                label: zh ? o.labelZh : o.labelEn,
              }))

              return (
                <div key={item.uid}>
                  <div
                    className={`kv-bot-panel-row--interactive group/item flex items-start gap-1 pr-2 ${
                      expanded ? 'is-selected' : ''
                    }`}
                  >
                    <button
                      type="button"
                      onClick={() => handleToggleExpand(item.number)}
                      aria-expanded={expanded}
                      className="flex min-w-0 flex-1 items-start gap-2 px-3 py-2.5 text-left"
                    >
                      <ItemStatusGlyph status={item.status} className="mt-[3px]" />
                      <div className="min-w-0 flex-1">
                        <div className="flex items-baseline gap-1.5">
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
                          <p className="mt-0.5 flex items-center gap-1 truncate text-[11.5px] text-violet-700 dark:text-violet-300">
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

                    <div className="flex shrink-0 items-center gap-1 py-1.5">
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
                      <span className={`shrink-0 text-[11px] ${statusTextTone(item.status)}`}>
                        {statusLabel(item.status, zh)}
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
                    <div className="ml-[18px] space-y-2.5 border-l border-[color-mix(in_srgb,var(--text)_8%,transparent)] pb-3 pl-3 pr-3 pt-1.5 text-[12px]">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-1.5">
                          <span className="text-[11.5px] text-[var(--text-muted)]">
                            {zh ? '状态' : 'Status'}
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
                        <div className="w-32">
                          <Select
                            ariaLabel={zh ? '切换事项状态' : 'Change item status'}
                            value={item.status}
                            onChange={(val) => void handleStatusChange(item, val as BotItemStatus)}
                            options={statusSelectOptions}
                          />
                        </div>
                      </div>

                      {item.doneMeans && (
                        <div>
                          <span className="text-[11px] text-[var(--text-muted)]">
                            {zh ? '完成标准' : 'Done Means'}
                          </span>
                          <p className="mt-0.5 select-text whitespace-pre-wrap text-[12px] text-[var(--text)]">
                            {item.doneMeans}
                          </p>
                        </div>
                      )}

                      {item.description && (
                        <div>
                          <span className="text-[11px] text-[var(--text-muted)]">
                            {zh ? '详情说明' : 'Description'}
                          </span>
                          <p className="mt-0.5 select-text whitespace-pre-wrap leading-relaxed text-[var(--text)]">
                            {item.description}
                          </p>
                        </div>
                      )}

                      {item.closeNote && (
                        <div className="select-text border-l-2 border-emerald-500/70 pl-2.5 text-[11.5px] text-[var(--text)]">
                          <span className="font-medium text-emerald-700 dark:text-emerald-300">
                            {zh ? '结项结论：' : 'Close note: '}
                          </span>
                          {item.closeNote}
                        </div>
                      )}

                      {item.links.length > 0 && (
                        <div className="space-y-1">
                          <span className="text-[11px] text-[var(--text-muted)]">
                            {zh ? '关联委派与产物' : 'Links'}
                          </span>
                          <ItemLinksRow
                            links={item.links}
                            homePath={bot?.homePath}
                            onOpenConversation={onOpenConversation}
                          />
                        </div>
                      )}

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

                      {detail && detail.events.length > 0 && (
                        <div className="space-y-1.5 border-t border-[var(--theme-surface-border)]/70 pt-2">
                          <span className="text-[11px] text-[var(--text-muted)]">
                            {zh ? '动态记录' : 'Activity'}
                          </span>
                          <div className="kv-bot-timeline custom-scrollbar max-h-44 space-y-1.5 overflow-y-auto pr-1 text-[11.5px]">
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
          <div className="my-auto flex flex-col items-center justify-center px-5 py-10 text-center">
            <ListTodo size={22} strokeWidth={1.65} className="mb-2.5 text-[var(--text-muted)]" />
            <p className="text-[14px] font-semibold text-[var(--text)]">
              {showClosed
                ? zh
                  ? '暂无已完结事项'
                  : 'No closed items yet'
                : zh
                  ? '还没有事项'
                  : 'No items yet'}
            </p>
            <p className="mt-1.5 max-w-[244px] text-[12.5px] leading-relaxed text-[var(--text-muted)]">
              {showClosed
                ? zh
                  ? '完结或取消的事项会归档在这里。'
                  : 'Completed and canceled items are archived here.'
                : zh
                  ? `当 ${bot?.name || '数字员工'} 为你接手任务时，会在这里显示它正在做什么，以及需要你做什么`
                  : `When ${bot?.name || 'this bot'} picks up work, active tasks and decisions appear here.`}
            </p>
          </div>
        ) : null}

        {/* 底部折叠「定时与自动化」分区 */}
        {bot && (
          <div className="mt-auto pt-4">
            <button
              type="button"
              aria-expanded={automationsOpen}
              onClick={() => setAutomationsOpen((v) => !v)}
              className="kv-bot-ghost-hover flex w-full items-center gap-1.5 rounded-md px-1.5 py-1 text-left text-[12.5px] font-medium text-[var(--text-muted)] hover:text-[var(--text)]"
            >
              <ChevronRight
                size={13.5}
                strokeWidth={2}
                className={`shrink-0 transition-transform duration-[var(--kv-dur-fast)] ${
                  automationsOpen ? 'rotate-90' : ''
                }`}
              />
              <span>{zh ? '定时与自动化' : 'Schedules & Automations'}</span>
              {totalScheduledAndAuto > 0 && (
                <span className="text-[11px] font-normal tabular-nums opacity-75">
                  {totalScheduledAndAuto}
                </span>
              )}
            </button>

            <SmoothCollapse open={automationsOpen}>
              <div className="kv-bot-panel-card kv-bot-panel-divide mt-1.5 text-[12px]">
                {botScheduledTasks.map((task) => {
                  const RowIcon = task.schedule.kind === 'webhook'
                    ? Link2
                    : task.schedule.kind === 'fileWatch'
                      ? FolderOpen
                      : Clock
                  const kindTag = task.schedule.kind === 'fileWatch'
                    ? (zh ? '文件变更' : 'File')
                    : task.schedule.kind === 'webhook'
                      ? 'Webhook'
                      : task.precheck
                        ? (zh ? '预检' : 'Gate')
                        : null
                  return (
                    <button
                      key={`sched-${task.id}`}
                      type="button"
                      onClick={() => {
                        window.location.hash = `#chat/schedules/${encodeURIComponent(task.id)}`
                      }}
                      className="kv-bot-panel-row kv-bot-panel-row--interactive"
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <RowIcon size={13} className="shrink-0 text-[var(--text-muted)]" />
                        <span className="truncate text-[var(--text)]">{task.name}</span>
                      </span>
                      <span className="shrink-0 text-[11px] text-[var(--text-muted)]">
                        {kindTag ? `${kindTag} · ` : ''}
                        {task.enabled ? (zh ? '已启用' : 'On') : zh ? '已关闭' : 'Off'}
                      </span>
                    </button>
                  )
                })}

                {botAutomations.map((auto) => (
                  <button
                    key={`auto-${auto.id}`}
                    type="button"
                    onClick={() => {
                      window.location.hash = `#chat/automations/${encodeURIComponent(auto.id)}`
                    }}
                    className="kv-bot-panel-row kv-bot-panel-row--interactive"
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <Workflow size={13} className="shrink-0 text-[var(--text-muted)]" />
                      <span className="truncate text-[var(--text)]">{auto.name}</span>
                    </span>
                    <span className="shrink-0 text-[11px] text-[var(--text-muted)]">
                      {auto.lastRunStatus === 'running'
                        ? (zh ? '运行中' : 'Running')
                        : auto.enabled
                          ? (zh ? '已启用' : 'On')
                          : (zh ? '草稿/未启用' : 'Off')}
                    </span>
                  </button>
                ))}

                <button
                  type="button"
                  onClick={() => onOpenSettings?.()}
                  className="kv-bot-panel-row kv-bot-panel-row--interactive"
                >
                  <span className="flex min-w-0 items-center gap-2">
                    <Sparkles size={13} className="shrink-0 text-[var(--text-muted)]" />
                    <span className="truncate text-[var(--text)]">
                      {zh ? '夜间记忆整理' : 'Tidy memory'}
                    </span>
                  </span>
                  <span className="shrink-0 text-[11px] text-[var(--text-muted)]">
                    {bot.tidyUp.enabled
                      ? bot.tidyUp.every === 'week'
                        ? zh
                          ? '每周'
                          : 'Weekly'
                        : zh
                          ? '每晚'
                          : 'Nightly'
                      : zh
                        ? '已关闭'
                        : 'Off'}
                  </span>
                </button>
              </div>
            </SmoothCollapse>
          </div>
        )}
      </div>
    </div>
  )
}
