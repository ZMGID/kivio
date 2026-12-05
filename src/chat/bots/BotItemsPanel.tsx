import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  AlertCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  ExternalLink,
  FileText,
  GitFork,
  ListTodo,
  MessageSquarePlus,
  Plus,
  RefreshCw,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type {
  BotItem,
  BotItemDetail,
  BotItemStatus,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { Checkbox, Input, Select, TextArea } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { botErrorMessage, findBotById, refreshBotsSnapshot, useBotsSnapshot } from './botsStore'

const STATUS_OPTIONS: Array<{ value: BotItemStatus; labelZh: string; labelEn: string }> = [
  { value: 'planned', labelZh: '计划中', labelEn: 'Planned' },
  { value: 'working', labelZh: '进行中', labelEn: 'Working' },
  { value: 'waiting', labelZh: '等待中', labelEn: 'Waiting' },
  { value: 'needs_you', labelZh: '待拍板', labelEn: 'Needs you' },
  { value: 'done', labelZh: '已完成', labelEn: 'Done' },
  { value: 'canceled', labelZh: '已取消', labelEn: 'Canceled' },
]

function statusBadge(status: BotItemStatus, zh: boolean) {
  switch (status) {
    case 'needs_you':
      return {
        label: zh ? '待你拍板' : 'Needs you',
        cls: 'bg-amber-500/15 text-amber-800 dark:text-amber-300',
      }
    case 'working':
      return {
        label: zh ? '进行中' : 'Working',
        cls: 'bg-sky-500/15 text-sky-800 dark:text-sky-300',
      }
    case 'waiting':
      return {
        label: zh ? '等待中' : 'Waiting',
        cls: 'bg-violet-500/12 text-violet-800 dark:text-violet-300',
      }
    case 'done':
      return {
        label: zh ? '已完成' : 'Done',
        cls: 'bg-emerald-500/15 text-emerald-800 dark:text-emerald-300',
      }
    case 'canceled':
      return {
        label: zh ? '已取消' : 'Canceled',
        cls: 'bg-neutral-500/12 text-neutral-600 dark:text-neutral-400',
      }
    case 'planned':
    default:
      return {
        label: zh ? '计划中' : 'Planned',
        cls: 'bg-neutral-500/12 text-neutral-700 dark:text-neutral-300',
      }
  }
}

function makeStableRequestId(uid: string, version: number): string {
  const rand =
    typeof crypto !== 'undefined' && 'randomUUID' in crypto
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
  return `ny_${uid}_v${version}_${rand}`
}

function NeedsYouDecisionCard({
  botId,
  item,
  zh,
  onResolved,
}: {
  botId: string
  item: BotItem
  zh: boolean
  onResolved: (updated: BotItem) => void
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
      return { ...prev, [askId]: [option] }
    })
  }

  const canSubmit = useMemo(() => {
    if (note.trim().length > 0) return true
    if (asks.length === 0) return false
    return asks.some((ask) => (selectedByAsk[ask.id]?.length ?? 0) > 0)
  }, [asks, note, selectedByAsk])

  const handleSubmit = async () => {
    if (submitting || !canSubmit) return
    setSubmitting(true)
    try {
      const answers: Record<string, string | string[]> = {}
      for (const ask of asks) {
        const chosen = selectedByAsk[ask.id] ?? []
        if (chosen.length === 0) continue
        answers[ask.id] = ask.multi ? chosen : chosen[0]
      }
      const updated = await api.botsAnswerNeedsYou(
        botId,
        item.number,
        answers,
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
      <div className="flex items-start gap-2">
        <AlertCircle size={15} className="mt-0.5 shrink-0 text-amber-600 dark:text-amber-400" />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5 text-[12.5px] font-semibold text-neutral-900 dark:text-neutral-100">
            <span className="font-mono text-[11.5px] text-amber-700 dark:text-amber-300">
              #{item.number}
            </span>
            <span className="truncate">{item.title}</span>
          </div>
          {item.question?.comment && (
            <p className="mt-1 whitespace-pre-wrap text-[12px] leading-relaxed text-neutral-700 dark:text-neutral-300">
              {item.question.comment}
            </p>
          )}
        </div>
      </div>

      {asks.length > 0 && (
        <div className="mt-2.5 space-y-2.5">
          {asks.map((ask) => {
            const chosen = selectedByAsk[ask.id] ?? []
            return (
              <div key={ask.id} className="space-y-1.5">
                <p className="text-[12px] font-medium text-neutral-800 dark:text-neutral-200">
                  {ask.question}
                </p>
                <div className="flex flex-wrap gap-1.5">
                  {ask.options.map((opt) => {
                    const active = chosen.includes(opt)
                    const isRecommended = ask.recommended === opt
                    return (
                      <button
                        key={opt}
                        type="button"
                        disabled={submitting}
                        onClick={() => toggleChoice(ask.id, opt, ask.multi)}
                        className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1 text-[12px] transition-colors ${
                          active
                            ? 'border-amber-500 bg-white font-medium text-amber-900 shadow-2xs dark:border-amber-500 dark:bg-amber-900/40 dark:text-amber-100'
                            : 'border-amber-200/90 bg-white/70 text-neutral-700 hover:bg-white dark:border-neutral-700 dark:bg-neutral-900/60 dark:text-neutral-300'
                        }`}
                      >
                        <span>{opt}</span>
                        {isRecommended && (
                          <span className="rounded bg-amber-500/15 px-1 py-0.2 text-[10px] font-medium text-amber-700 dark:text-amber-300">
                            {zh ? '推荐' : 'Rec'}
                          </span>
                        )}
                      </button>
                    )
                  })}
                </div>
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
        <div className="flex justify-end">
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
  const [showClosed, setShowClosed] = useState(false)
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

  const loadItems = useCallback(async () => {
    if (!botId) return
    const seq = ++itemsRequestSeq.current
    setLoading(true)
    try {
      const list = await api.botsListItems(botId, showClosed)
      if (seq !== itemsRequestSeq.current) return
      setItems(list)
    } catch (err) {
      if (seq !== itemsRequestSeq.current) return
      notifyError(botErrorMessage(err))
    } finally {
      if (seq === itemsRequestSeq.current) setLoading(false)
    }
  }, [botId, showClosed])

  useEffect(() => {
    if (!active || !botId) return
    void loadItems()
  }, [
    active,
    botId,
    showClosed,
    bot?.updatedAt,
    bot?.needsYouCount,
    bot?.workingCount,
    bot?.waitingCount,
    loadItems,
  ])

  useEffect(() => {
    if (!active || !botId || !bot?.unseenItemActivity) return
    void api.botsMarkItemsSeen(botId).then(() => refreshBotsSnapshot()).catch(() => {})
  }, [active, bot?.unseenItemActivity, botId])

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

  const needsYouItems = useMemo(
    () => items.filter((i) => i.status === 'needs_you'),
    [items],
  )
  const otherItems = useMemo(
    () => items.filter((i) => i.status !== 'needs_you'),
    [items],
  )

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 顶栏动作区 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-neutral-200/80 px-3 py-2 dark:border-neutral-800">
        <div className="flex min-w-0 items-center gap-2 text-[12px]">
          <Checkbox
            checked={showClosed}
            onChange={(v) => setShowClosed(v)}
          >
            {zh ? '显示已完结' : 'Show closed'}
          </Checkbox>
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

      <div className="custom-scrollbar min-h-0 flex-1 space-y-3 overflow-y-auto p-3">
        {/* 新建事项表单 */}
        {creating && (
          <div className="space-y-2 rounded-xl border border-neutral-200 bg-white p-3 shadow-2xs dark:border-neutral-800 dark:bg-neutral-900">
            <p className="text-[12px] font-semibold text-neutral-800 dark:text-neutral-100">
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
                zh={zh}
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
              return (
                <div
                  key={item.uid}
                  className="rounded-xl border border-neutral-200/85 bg-white/90 transition-colors dark:border-neutral-800 dark:bg-neutral-900/70"
                >
                  <button
                    type="button"
                    onClick={() => handleToggleExpand(item.number)}
                    aria-expanded={expanded}
                    className="flex w-full items-start gap-2 px-3 py-2.5 text-left"
                  >
                    {expanded ? (
                      <ChevronDown size={14} className="mt-0.5 shrink-0 text-neutral-400" />
                    ) : (
                      <ChevronRight size={14} className="mt-0.5 shrink-0 text-neutral-400" />
                    )}
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span className="font-mono text-[11px] text-neutral-400">
                          #{item.number}
                        </span>
                        <span
                          className={`min-w-0 flex-1 truncate text-[12.5px] font-medium ${
                            item.status === 'done' || item.status === 'canceled'
                              ? 'text-neutral-500 line-through'
                              : 'text-neutral-900 dark:text-neutral-100'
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
                        <p className="mt-0.5 truncate text-[11.5px] text-neutral-500">
                          {zh ? '验收：' : 'Done: '}
                          {item.doneMeans}
                        </p>
                      )}
                    </div>
                  </button>

                  {expanded && (
                    <div className="space-y-2.5 border-t border-neutral-100 px-3 pb-3 pt-2.5 text-[12px] dark:border-neutral-800">
                      <div className="flex items-center justify-between gap-2">
                        <span className="text-[11.5px] text-neutral-500">
                          {zh ? '状态流转' : 'Status'}
                        </span>
                        <div className="w-36">
                          <Select
                            ariaLabel={zh ? '切换事项状态' : 'Change item status'}
                            value={item.status}
                            onChange={(val) => void handleStatusChange(item, val as BotItemStatus)}
                            options={STATUS_OPTIONS.map((o) => ({
                              value: o.value,
                              label: zh ? o.labelZh : o.labelEn,
                            }))}
                          />
                        </div>
                      </div>

                      {item.doneMeans && (
                        <div>
                          <span className="text-[11px] font-medium text-neutral-400">
                            {zh ? '完成标准' : 'Done Means'}
                          </span>
                          <p className="mt-0.5 whitespace-pre-wrap text-neutral-700 dark:text-neutral-300">
                            {item.doneMeans}
                          </p>
                        </div>
                      )}

                      {item.description && (
                        <div>
                          <span className="text-[11px] font-medium text-neutral-400">
                            {zh ? '详情说明' : 'Description'}
                          </span>
                          <p className="mt-0.5 whitespace-pre-wrap text-neutral-700 dark:text-neutral-300">
                            {item.description}
                          </p>
                        </div>
                      )}

                      {item.closeNote && (
                        <div className="rounded-lg bg-neutral-50 p-2 text-[11.5px] text-neutral-600 dark:bg-neutral-800/60 dark:text-neutral-300">
                          <span className="font-medium">{zh ? '结项结论：' : 'Close note: '}</span>
                          {item.closeNote}
                        </div>
                      )}

                      {item.links.length > 0 && (
                        <div className="space-y-1">
                          <span className="text-[11px] font-medium text-neutral-400">
                            {zh ? '关联委派与产物' : 'Links'}
                          </span>
                          <div className="flex flex-wrap gap-1.5">
                            {item.links.map((link, idx) => {
                              const chipKey = `${link.kind}-${link.ref}-${idx}`
                              const chipBody = (
                                <>
                                  {link.kind === 'delegation' ? (
                                    <GitFork size={11} className="shrink-0 text-blue-500" />
                                  ) : link.kind === 'file' ? (
                                    <FileText size={11} className="shrink-0 text-emerald-600" />
                                  ) : link.kind === 'schedule' ? (
                                    <Clock size={11} className="shrink-0 text-amber-600" />
                                  ) : (
                                    <ExternalLink size={11} className="shrink-0 text-neutral-500" />
                                  )}
                                  <span className="truncate">{link.label || link.ref}</span>
                                </>
                              )
                              // 定时任务关联（ref 是定时任务 id）没有可跳转目标，渲染为不可点的 chip，避免死按钮
                              if (link.kind === 'schedule') {
                                return (
                                  <span
                                    key={chipKey}
                                    className="inline-flex max-w-full items-center gap-1 rounded-md border border-neutral-200 bg-neutral-50 px-2 py-0.5 text-[11.5px] text-neutral-500 dark:border-neutral-700 dark:bg-neutral-800 dark:text-neutral-400"
                                  >
                                    {chipBody}
                                  </span>
                                )
                              }
                              return (
                                <button
                                  key={chipKey}
                                  type="button"
                                  onClick={() => {
                                    if (link.kind === 'delegation') {
                                      onOpenConversation?.(link.ref)
                                    } else if (link.kind === 'file') {
                                      void api.openLocalFile(link.ref).catch((err) => notifyError(botErrorMessage(err)))
                                    } else if (link.kind === 'url') {
                                      window.open(link.ref, '_blank', 'noopener,noreferrer')
                                    }
                                  }}
                                  className="inline-flex max-w-full items-center gap-1 rounded-md border border-neutral-200 bg-neutral-50 px-2 py-0.5 text-[11.5px] text-neutral-700 hover:bg-neutral-100 dark:border-neutral-700 dark:bg-neutral-800 dark:text-neutral-200"
                                >
                                  {chipBody}
                                </button>
                              )
                            })}
                          </div>
                        </div>
                      )}

                      {/* 备注追加 */}
                      <div className="flex items-center gap-1.5 pt-1">
                        <div className="min-w-0 flex-1">
                          <Input
                            value={commentDraft}
                            onChange={setCommentDraft}
                            placeholder={zh ? '追加备注记录…' : 'Add comment…'}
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

                      {/* 最近动态流 */}
                      {detail && detail.events.length > 0 && (
                        <div className="space-y-1 border-t border-neutral-100 pt-2 dark:border-neutral-800">
                          <span className="text-[11px] font-medium text-neutral-400">
                            {zh ? '动态记录' : 'Activity'}
                          </span>
                          <div className="max-h-36 space-y-1 overflow-y-auto custom-scrollbar text-[11px] text-neutral-500">
                            {detail.events.slice(-8).reverse().map((ev) => (
                              <div key={ev.id} className="flex items-baseline justify-between gap-2">
                                <span className="truncate">
                                  {ev.kind === 'created'
                                    ? zh
                                      ? '创建事项'
                                      : 'Created'
                                    : ev.kind === 'owner_answered'
                                      ? zh
                                        ? '你已完成拍板'
                                        : 'Owner answered'
                                      : ev.kind === 'status_changed'
                                        ? `${zh ? '状态变更为' : 'Status ->'} ${String(ev.data?.to ?? '')}`
                                        : ev.kind === 'comment'
                                          ? `${zh ? '备注：' : 'Comment: '}${String(ev.data?.body ?? '')}`
                                          : ev.kind}
                                </span>
                                <span className="shrink-0 tabular-nums text-[10.5px] text-neutral-400">
                                  {new Date(ev.createdAt * 1000).toLocaleTimeString([], {
                                    hour: '2-digit',
                                    minute: '2-digit',
                                  })}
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
          <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-neutral-200/90 bg-neutral-50/50 px-4 py-10 text-center dark:border-neutral-800 dark:bg-neutral-900/30">
            <ListTodo size={26} strokeWidth={1.5} className="mb-2 text-neutral-400" />
            <p className="text-[13px] font-medium text-neutral-700 dark:text-neutral-200">
              {zh ? '当前没有跟进中的事项' : 'No active items right now'}
            </p>
            <p className="mt-1 max-w-[240px] text-[11.5px] leading-relaxed text-neutral-500">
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
