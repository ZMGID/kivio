import { useCallback, useEffect, useMemo, useState } from 'react'
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  ExternalLink,
  FileText,
  GitFork,
  ListTodo,
  MessageSquare,
  MessageSquarePlus,
  Plus,
  RefreshCw,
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
              onOpenConversation?.(link.ref)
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
          className="inline-flex max-w-full items-center gap-1 rounded-md border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-2 py-0.5 text-[11.5px] text-[var(--text)] hover:bg-[var(--bg-hover)]"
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
      if (ask.recommended && ask.options.includes(ask.recommended)) {
        init[ask.id] = [ask.recommended]
      } else {
        init[ask.id] = []
      }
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
      // Single-select: clicking an already selected option deselects it cleanly!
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
    <div className="rounded-xl border border-amber-300/80 bg-amber-50/75 p-3 shadow-2xs dark:border-amber-800/70 dark:bg-amber-950/25">
      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 flex-1 items-start gap-2">
          <AlertCircle size={15} className="mt-0.5 shrink-0 text-amber-600 dark:text-amber-400" />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-1.5 text-[12.5px] font-semibold text-[var(--text)]">
              <span className="font-mono text-[11.5px] text-amber-700 dark:text-amber-300">
                #{item.number}
              </span>
              <span className="truncate">{item.title}</span>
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
        <div className="mt-2">
          <ItemLinksRow
            links={item.links}
            homePath={homePath}
            onOpenConversation={onOpenConversation}
          />
        </div>
      )}

      {asks.length > 0 && (
        <div className="mt-2.5 space-y-2.5">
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
                  />
                ) : (
                  <>
                    <div className="flex flex-wrap gap-1.5">
                      {ask.options.map((opt) => {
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
                            className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[12px] transition-colors ${
                              active
                                ? 'border-amber-500 bg-[var(--theme-surface)] font-medium text-amber-900 shadow-2xs dark:border-amber-500 dark:text-amber-100'
                                : 'border-amber-200/90 bg-white/70 text-[var(--text)] hover:bg-[var(--theme-surface)] dark:border-neutral-700 dark:bg-neutral-900/60'
                            }`}
                          >
                            {active && <Check size={11} strokeWidth={2.3} className="shrink-0 text-amber-600" />}
                            <span>{opt}</span>
                            {isRecommended && (
                              <span className="rounded bg-amber-500/15 px-1 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300">
                                {zh ? '推荐' : 'Rec'}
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
                        className={`inline-flex items-center gap-1 rounded-lg border border-dashed px-2.5 py-1 text-[12px] transition-colors ${
                          customActive
                            ? 'border-amber-500 bg-[var(--theme-surface)] font-medium text-amber-900 dark:text-amber-100'
                            : 'border-amber-300/80 text-[var(--text-muted)] hover:text-[var(--text)] dark:border-neutral-700'
                        }`}
                      >
                        {zh ? '其他…' : 'Other…'}
                      </button>
                    </div>
                    {customActive && (
                      <Input
                        value={customByAsk[ask.id] ?? ''}
                        onChange={(val) => setCustomByAsk((prev) => ({ ...prev, [ask.id]: val }))}
                        placeholder={zh ? '填写自定义选项…' : 'Custom answer…'}
                      />
                    )}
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

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 顶栏筛选与动作区 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--theme-surface-border)] px-3 py-2">
        <div className="flex items-center gap-0.5 rounded-lg bg-[var(--theme-surface-soft)] p-0.5 text-[11.5px]">
          {(
            [
              ['open', zh ? '推进中' : 'Open'],
              ['needs_you', zh ? '待拍板' : 'Needs you'],
              ['closed', zh ? '已完结' : 'Closed'],
            ] as const
          ).map(([mode, label]) => (
            <button
              key={mode}
              type="button"
              onClick={() => setFilterMode(mode)}
              className={`rounded-md px-2 py-0.5 transition-colors ${
                filterMode === mode
                  ? 'bg-[var(--theme-surface)] font-medium text-[var(--text)] shadow-2xs'
                  : 'text-[var(--text-muted)] hover:text-[var(--text)]'
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        <div className="flex items-center gap-1">
          <IconButton
            size="xs"
            label={zh ? '刷新事项' : 'Refresh items'}
            onClick={() => void loadItems()}
          >
            <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
          </IconButton>
          <Button size="sm" onClick={() => setCreating((v) => !v)}>
            <Plus size={13} />
            <span>{zh ? '新建事项' : 'New Item'}</span>
          </Button>
        </div>
      </div>

      {items.length > 5 && (
        <div className="shrink-0 border-b border-[var(--theme-surface-border)] px-3 py-2">
          <SearchInput
            value={searchQuery}
            onChange={setSearchQuery}
            clearLabel={zh ? '清空搜索' : 'Clear search'}
            placeholder={zh ? '搜索事项标题或 #编号…' : 'Filter items…'}
          />
        </div>
      )}

      <div className="custom-scrollbar min-h-0 flex-1 space-y-3 overflow-y-auto p-3">
        {/* 新建事项表单 */}
        {creating && (
          <div className="space-y-2 rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3 shadow-2xs">
            <p className="text-[12px] font-semibold text-[var(--text)]">
              {zh ? '新建交付事项' : 'Create Deliverable Item'}
            </p>
            <Input
              value={newTitle}
              onChange={setNewTitle}
              placeholder={zh ? '事项标题（例如：整理本周竞品动态）' : 'Item title'}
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
            <div className="flex justify-end gap-1.5">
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
        )}

        {/* Needs You 优先拍板区 */}
        {needsYouItems.length > 0 && (
          <section className="space-y-2" aria-label={zh ? '待你拍板' : 'Needs your input'}>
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
              const statusSelectOptions = OWNER_STATUS_OPTIONS.map((o) => ({
                value: o.value,
                label: zh ? o.labelZh : o.labelEn,
              }))

              return (
                <div
                  key={item.uid}
                  className="rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] transition-colors"
                >
                  <button
                    type="button"
                    onClick={() => handleToggleExpand(item.number)}
                    aria-expanded={expanded}
                    className="flex w-full items-start gap-2 px-3 py-2.5 text-left"
                  >
                    {expanded ? (
                      <ChevronDown size={14} className="mt-0.5 shrink-0 text-[var(--text-muted)]" />
                    ) : (
                      <ChevronRight size={14} className="mt-0.5 shrink-0 text-[var(--text-muted)]" />
                    )}
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="font-mono text-[11px] text-[var(--text-muted)]">
                          #{item.number}
                        </span>
                        <span
                          className={`min-w-0 flex-1 truncate text-[12.5px] font-medium ${
                            item.status === 'done' || item.status === 'canceled'
                              ? 'text-[var(--text-muted)] line-through'
                              : 'text-[var(--text)]'
                          }`}
                        >
                          {item.title}
                        </span>
                        <span
                          className={`shrink-0 rounded-full px-2 py-0.5 text-[10.5px] font-medium ${badge.cls}`}
                        >
                          {badge.label}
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

                  {expanded && (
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
                        <div>
                          <span className="text-[11px] font-medium text-[var(--text-muted)]">
                            {zh ? '完成标准' : 'Done Means'}
                          </span>
                          <p className="mt-0.5 select-text whitespace-pre-wrap text-[var(--text)]">
                            {item.doneMeans}
                          </p>
                        </div>
                      )}

                      {item.description && (
                        <div>
                          <span className="text-[11px] font-medium text-[var(--text-muted)]">
                            {zh ? '详情说明' : 'Description'}
                          </span>
                          <p className="mt-0.5 select-text whitespace-pre-wrap text-[var(--text)]">
                            {item.description}
                          </p>
                        </div>
                      )}

                      {item.closeNote && (
                        <div className="select-text rounded-lg bg-[var(--theme-surface-soft)] p-2 text-[11.5px] text-[var(--text)]">
                          <span className="font-medium">{zh ? '结项结论：' : 'Close note: '}</span>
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

                      {/* 备注追加 */}
                      <div className="flex items-center gap-1.5 pt-1">
                        <div className="min-w-0 flex-1">
                          <Input
                            value={commentDraft}
                            onChange={setCommentDraft}
                            placeholder={zh ? '追加备注并唤醒跟进…' : 'Add comment…'}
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

                      {/* 最新动态流（后端 ORDER BY id DESC 最新在前） */}
                      {detail && detail.events.length > 0 && (
                        <div className="space-y-1 border-t border-[var(--theme-surface-border)] pt-2">
                          <span className="text-[11px] font-medium text-[var(--text-muted)]">
                            {zh ? '动态记录' : 'Activity'}
                          </span>
                          <div className="custom-scrollbar max-h-40 space-y-1 overflow-y-auto text-[11px] text-[var(--text-muted)]">
                            {detail.events.slice(0, 12).map((ev) => (
                              <div key={ev.id} className="flex items-baseline justify-between gap-2">
                                <span className="select-text truncate">
                                  {formatItemEvent(ev, zh)}
                                </span>
                                <span className="shrink-0 tabular-nums text-[10.5px]">
                                  {formatEventTimestamp(ev.createdAt)}
                                </span>
                              </div>
                            ))}
                          </div>
                        </div>
                      )}
                    </div>
                  )}
                </div>
              )
            })}
          </div>
        ) : needsYouItems.length === 0 && !creating ? (
          <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-4 py-10 text-center">
            <ListTodo size={26} strokeWidth={1.5} className="mb-2 text-[var(--text-muted)]" />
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
          </div>
        ) : null}
      </div>
    </div>
  )
}
