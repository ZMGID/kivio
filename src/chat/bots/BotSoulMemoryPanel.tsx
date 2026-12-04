import { useCallback, useEffect, useMemo, useState, type CSSProperties } from 'react'
import {
  AlertTriangle,
  Check,
  Eye,
  History,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  ShieldCheck,
  Sparkles,
  Trash2,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type {
  BotHomeDocument,
  BotMemoryHistoryEntry,
  TidyUpOutcome,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { Input, TextArea } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { botErrorMessage, findBotById, refreshBotsSnapshot, useBotsSnapshot } from './botsStore'

type SubTab = 'soul' | 'memory' | 'history'
type DocViewMode = 'edit' | 'preview'

const SUB_TABS: SubTab[] = ['soul', 'memory', 'history']

function actorLabel(actorKind: string, zh: boolean): string {
  switch (actorKind) {
    case 'tidy_up':
      return zh ? '夜间整理 (Tidy-Up)' : 'Tidy-Up'
    case 'bot_forget':
    case 'forget':
      return zh ? '显式遗忘 (bot_memory_forget)' : 'Explicit forget'
    case 'owner':
      return zh ? '手动编辑' : 'Owner edit'
    case 'undo':
      return zh ? '撤销恢复' : 'Undo restore'
    case 'chat_kept':
      return zh ? '防误删守卫自动保留' : 'Guard restored'
    case 'chat_added':
    case 'bot_turn':
    default:
      return zh ? '对话回合自动记录' : 'Bot turn'
  }
}

function ActorBadgeIcon({ actorKind }: { actorKind: string }) {
  switch (actorKind) {
    case 'tidy_up':
      return (
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-violet-500/12 text-violet-600 dark:text-violet-400">
          <Sparkles size={11.5} />
        </span>
      )
    case 'chat_kept':
      return (
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-amber-500/15 text-amber-700 dark:text-amber-300">
          <ShieldCheck size={11.5} />
        </span>
      )
    case 'bot_forget':
    case 'forget':
      return (
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-rose-500/12 text-rose-600 dark:text-rose-400">
          <Trash2 size={11} />
        </span>
      )
    case 'undo':
      return (
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-emerald-500/12 text-emerald-600 dark:text-emerald-400">
          <RotateCcw size={11} />
        </span>
      )
    case 'owner':
      return (
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-neutral-500/12 text-[var(--text-muted)]">
          <Pencil size={10.5} />
        </span>
      )
    default:
      return (
        <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-sky-500/12 text-sky-600 dark:text-sky-400">
          <Plus size={11.5} />
        </span>
      )
  }
}

function formatDayGroupLabel(epochSecs: number, zh: boolean): string {
  const dt = new Date(epochSecs * 1000)
  const now = new Date()
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()
  const startOfTarget = new Date(dt.getFullYear(), dt.getMonth(), dt.getDate()).getTime()
  const diffDays = Math.round((startOfToday - startOfTarget) / 86_400_000)

  if (diffDays === 0) return zh ? '今天' : 'Today'
  if (diffDays === 1) return zh ? '昨天' : 'Yesterday'
  const m = String(dt.getMonth() + 1).padStart(2, '0')
  const d = String(dt.getDate()).padStart(2, '0')
  if (dt.getFullYear() === now.getFullYear()) {
    return zh ? `${m}月${d}日` : `${m}/${d}`
  }
  return `${dt.getFullYear()}-${m}-${d}`
}

function formatTimeShort(epochSecs: number): string {
  const dt = new Date(epochSecs * 1000)
  const hh = String(dt.getHours()).padStart(2, '0')
  const mm = String(dt.getMinutes()).padStart(2, '0')
  return `${hh}:${mm}`
}

function todayIsoDate(): string {
  const now = new Date()
  const yyyy = now.getFullYear()
  const mm = String(now.getMonth() + 1).padStart(2, '0')
  const dd = String(now.getDate()).padStart(2, '0')
  return `${yyyy}-${mm}-${dd}`
}

function insertMemoryBullet(existing: string, bulletText: string): string {
  const line = `- ${todayIsoDate()} ${bulletText}`
  const trimmed = existing.trimEnd()
  if (!trimmed) {
    return `# Memory\n\n${line}\n`
  }
  return `${trimmed}\n${line}\n`
}

/** 轻量结构化 Markdown 预览（双击任意处回到编辑态） */
function HomeDocPreview({
  content,
  zh,
  onEdit,
}: {
  content: string
  zh: boolean
  onEdit: () => void
}) {
  const lines = content.split('\n')
  if (!content.trim()) {
    return (
      <button
        type="button"
        onClick={onEdit}
        className="flex flex-1 flex-col items-center justify-center rounded-2xl border border-dashed border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] p-6 text-center text-[12px] text-[var(--text-muted)]"
      >
        {zh ? '当前文档为空，点击开始编辑' : 'Empty document — click to edit'}
      </button>
    )
  }

  return (
    <div
      onDoubleClick={onEdit}
      title={zh ? '双击切换回编辑模式' : 'Double-click to edit'}
      className="custom-scrollbar min-h-[240px] flex-1 select-text space-y-1.5 overflow-y-auto rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-3.5 py-3 text-[12.5px] leading-relaxed text-[var(--text)]"
    >
      {lines.map((raw, idx) => {
        const line = raw.trimEnd()
        if (!line.trim()) {
          return <div key={idx} className="h-1.5" />
        }
        if (line.startsWith('# ')) {
          return (
            <h3 key={idx} className="pt-0.5 text-[15px] font-semibold tracking-tight text-[var(--text)]">
              {line.slice(2)}
            </h3>
          )
        }
        if (line.startsWith('## ')) {
          return (
            <h4
              key={idx}
              className="pt-2 text-[12px] font-semibold uppercase tracking-wide text-[var(--text-muted)]"
            >
              {line.slice(3)}
            </h4>
          )
        }
        if (line.startsWith('### ')) {
          return (
            <h5 key={idx} className="pt-1 text-[12.5px] font-semibold text-[var(--text)]">
              {line.slice(4)}
            </h5>
          )
        }
        if (/^[-*]\s+/.test(line)) {
          const itemBody = line.replace(/^[-*]\s+/, '')
          const dateMatch = itemBody.match(/^(\d{4}-\d{2}-\d{2})\s+(.*)$/)
          return (
            <div key={idx} className="flex items-start gap-2 pl-0.5">
              <span
                className="mt-[7px] h-1.5 w-1.5 shrink-0 rounded-full bg-blue-500/65"
                aria-hidden="true"
              />
              <span className="min-w-0 flex-1 break-words">
                {dateMatch ? (
                  <>
                    <span className="mr-1.5 rounded bg-[var(--theme-surface-soft)] px-1.5 py-0.5 font-mono text-[10.5px] text-[var(--text-muted)]">
                      {dateMatch[1]}
                    </span>
                    <span>{dateMatch[2]}</span>
                  </>
                ) : (
                  itemBody
                )}
              </span>
            </div>
          )
        }
        return (
          <p key={idx} className="whitespace-pre-wrap break-words text-[var(--text)]">
            {line}
          </p>
        )
      })}
    </div>
  )
}

export function BotSoulMemoryPanel({
  botId,
  active,
  lang,
}: {
  botId: string
  active: boolean
  lang: Lang
}) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])

  const [subTab, setSubTab] = useState<SubTab>('soul')
  const [viewMode, setViewMode] = useState<DocViewMode>('edit')
  const [doc, setDoc] = useState<BotHomeDocument | null>(null)
  const [draft, setDraft] = useState('')
  const [quickMemory, setQuickMemory] = useState('')
  const [loading, setLoading] = useState(false)
  const [saving, setSaving] = useState(false)
  const [savedFlash, setSavedFlash] = useState(false)
  const [conflict, setConflict] = useState(false)
  const [tidying, setTidying] = useState(false)
  const [lastTidyOutcome, setLastTidyOutcome] = useState<TidyUpOutcome | null>(null)

  const [history, setHistory] = useState<BotMemoryHistoryEntry[]>([])
  const [undoingId, setUndoingId] = useState<string | null>(null)

  const dirty = doc !== null && draft !== doc.content
  const currentLineCount = draft ? draft.split('\n').length : 0
  const segIndex = Math.max(0, SUB_TABS.indexOf(subTab))

  useEffect(() => {
    // 切换 Bot 或子标签时默认回到编辑态，保证直接可写
    setViewMode('edit')
  }, [botId, subTab])

  const loadCurrentDoc = useCallback(
    async (kind: 'soul' | 'memory') => {
      if (!botId) return
      setLoading(true)
      setConflict(false)
      try {
        const fileName = kind === 'soul' ? 'SOUL.md' : 'MEMORY.md'
        const loaded = await api.botsReadHomeDoc(botId, fileName)
        setDoc(loaded)
        setDraft(loaded.content)
      } catch (err) {
        notifyError(botErrorMessage(err))
      } finally {
        setLoading(false)
      }
    },
    [botId],
  )

  const loadHistory = useCallback(async () => {
    if (!botId) return
    setLoading(true)
    try {
      const list = await api.botsListMemoryHistory(botId)
      setHistory(list)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setLoading(false)
    }
  }, [botId])

  useEffect(() => {
    if (!active || !botId) return
    if (subTab === 'history') {
      void loadHistory()
    } else {
      void loadCurrentDoc(subTab)
    }
  }, [active, botId, subTab, loadCurrentDoc, loadHistory])

  // Real-time live sync when a Bot conversation turn updates SOUL.md or MEMORY.md on disk
  const externalSignature =
    subTab === 'soul'
      ? bot?.soulSignature
      : subTab === 'memory' || subTab === 'history'
        ? bot?.memorySignature
        : undefined

  useEffect(() => {
    if (!active || !botId || !externalSignature) return
    if (subTab === 'history') {
      void loadHistory()
      return
    }
    if (!doc || doc.signature === externalSignature) return
    if (!dirty) {
      void loadCurrentDoc(subTab)
    } else {
      setConflict(true)
    }
  }, [active, botId, dirty, doc, externalSignature, loadCurrentDoc, loadHistory, subTab])

  const persistContent = async (fileName: 'SOUL.md' | 'MEMORY.md', content: string) => {
    if (!doc || saving) return
    setSaving(true)
    try {
      const updated = await api.botsWriteHomeDoc(botId, fileName, content, doc.signature)
      setDoc(updated)
      setDraft(updated.content)
      setConflict(false)
      await refreshBotsSnapshot()
      setSavedFlash(true)
      window.setTimeout(() => setSavedFlash(false), 2000)
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      if (msg.includes('disk_conflict')) {
        setConflict(true)
      } else {
        notifyError(msg)
      }
    } finally {
      setSaving(false)
    }
  }

  const handleSave = async () => {
    if (!doc || subTab === 'history' || saving) return
    const fileName = subTab === 'soul' ? 'SOUL.md' : 'MEMORY.md'
    await persistContent(fileName, draft)
  }

  const handleQuickAddMemory = async () => {
    const text = quickMemory.trim()
    if (!text || subTab !== 'memory' || saving) return
    const nextContent = insertMemoryBullet(draft, text)
    setQuickMemory('')
    if (!dirty && doc) {
      await persistContent('MEMORY.md', nextContent)
    } else {
      setDraft(nextContent)
    }
  }

  const handleRunTidyUp = async () => {
    if (tidying) return
    setTidying(true)
    try {
      const outcome = await api.botsRunTidyUpNow(botId)
      setLastTidyOutcome(outcome)
      if (subTab === 'memory') {
        await loadCurrentDoc('memory')
      } else if (subTab === 'history') {
        await loadHistory()
      }
      await refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setTidying(false)
    }
  }

  const handleUndo = async (historyId: string) => {
    if (undoingId) return
    setUndoingId(historyId)
    try {
      const restored = await api.botsUndoMemoryChange(botId, historyId)
      setDoc(restored)
      setDraft(restored.content)
      await Promise.all([loadHistory(), refreshBotsSnapshot()])
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setUndoingId(null)
    }
  }

  const groupedHistory = useMemo(() => {
    const groups: Array<{ dayLabel: string; entries: BotMemoryHistoryEntry[] }> = []
    for (const entry of history) {
      const label = formatDayGroupLabel(entry.createdAt, zh)
      const last = groups[groups.length - 1]
      if (last && last.dayLabel === label) {
        last.entries.push(entry)
      } else {
        groups.push({ dayLabel: label, entries: [entry] })
      }
    }
    return groups
  }, [history, zh])

  const capacityRatio = Math.min(100, Math.round((currentLineCount / 200) * 100))
  const capacityBarCls =
    currentLineCount >= 190
      ? 'bg-rose-500'
      : currentLineCount >= 150
        ? 'bg-amber-500'
        : 'bg-blue-500'

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 顶部三段滑块切换（保持精确可访问文本） */}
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
          aria-label={zh ? '灵魂与记忆分栏' : 'Soul & Memory tabs'}
        >
          <span className="kv-bot-segment-thumb" aria-hidden="true" />
          {(
            [
              ['soul', zh ? '灵魂 SOUL' : 'SOUL.md'],
              ['memory', zh ? '记忆 MEMORY' : 'MEMORY.md'],
              ['history', zh ? '变更历史' : 'History'],
            ] as const
          ).map(([key, label]) => (
            <button
              key={key}
              type="button"
              aria-pressed={subTab === key}
              onClick={() => setSubTab(key)}
              className="kv-bot-segment-btn"
            >
              {label}
            </button>
          ))}
        </div>

        <IconButton
          size="xs"
          label={zh ? '重新读取' : 'Reload'}
          onClick={() => {
            if (subTab === 'history') void loadHistory()
            else void loadCurrentDoc(subTab)
          }}
        >
          <RefreshCw size={13} className={loading ? 'kv-bot-spin' : ''} />
        </IconButton>
      </div>

      {(loading || tidying) && <div className="kv-bot-progress shrink-0" aria-hidden="true" />}

      {subTab === 'history' ? (
        <div className="custom-scrollbar min-h-0 flex-1 space-y-3.5 overflow-y-auto p-3">
          {groupedHistory.length === 0 ? (
            <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-4 py-10 text-center">
              <span className="mb-2.5 flex h-10 w-10 items-center justify-center rounded-2xl bg-[var(--theme-surface)] text-[var(--text-muted)] shadow-2xs ring-1 ring-[var(--theme-surface-border)]">
                <History size={20} strokeWidth={1.65} />
              </span>
              <p className="text-[12.5px] font-medium text-[var(--text)]">
                {zh ? '暂无记忆变更记录' : 'No memory history yet'}
              </p>
              <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '每次对话写入、手动编辑、显式遗忘与夜间 Tidy-Up 都会在此留痕，支持 90 天内一键撤销。'
                  : 'All memory edits and Tidy-Up runs are tracked here with 1-click Undo.'}
              </p>
            </div>
          ) : (
            groupedHistory.map((group) => (
              <div key={group.dayLabel} className="space-y-2">
                <div className="flex items-center gap-2 px-0.5">
                  <span className="text-[11px] font-semibold text-[var(--text-muted)]">
                    {group.dayLabel}
                  </span>
                  <span className="h-px flex-1 bg-[var(--theme-surface-border)]" aria-hidden="true" />
                </div>

                {group.entries.map((entry) => (
                  <div
                    key={entry.id}
                    className="space-y-2 rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3 text-[12px] shadow-2xs"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-2">
                        <ActorBadgeIcon actorKind={entry.actorKind} />
                        <span className="truncate font-medium text-[var(--text)]">
                          {actorLabel(entry.actorKind, zh)}
                        </span>
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5 text-[11px]">
                        {entry.removed.length > 0 && (
                          <span className="rounded bg-red-500/10 px-1.5 py-0.5 font-mono text-[10px] font-medium text-red-700 dark:text-red-300">
                            -{entry.removed.length}
                          </span>
                        )}
                        {entry.added.length > 0 && (
                          <span className="rounded bg-emerald-500/12 px-1.5 py-0.5 font-mono text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                            +{entry.added.length}
                          </span>
                        )}
                        <span className="tabular-nums text-[var(--text-muted)]">
                          {formatTimeShort(entry.createdAt)}
                        </span>
                      </div>
                    </div>

                    {entry.removed.length > 0 && (
                      <div className="select-text space-y-0.5 rounded-xl border-l-2 border-red-400 bg-red-50/75 px-2.5 py-1.5 font-mono text-[11px] text-red-700 dark:bg-red-950/30 dark:text-red-300">
                        {entry.removed.slice(0, 6).map((diff, i) => (
                          <div key={i} className="flex items-baseline gap-1.5 truncate">
                            <span className="select-none opacity-65" aria-hidden="true">
                              −
                            </span>
                            <span className="truncate">{diff.line.replace(/^[-*]\s+/, '')}</span>
                          </div>
                        ))}
                        {entry.removed.length > 6 && (
                          <div className="text-[10.5px] opacity-75">
                            …{zh ? `另移除 ${entry.removed.length - 6} 行` : `${entry.removed.length - 6} more`}
                          </div>
                        )}
                      </div>
                    )}

                    {entry.added.length > 0 && (
                      <div className="select-text space-y-0.5 rounded-xl border-l-2 border-emerald-500 bg-emerald-50/75 px-2.5 py-1.5 font-mono text-[11px] text-emerald-800 dark:bg-emerald-950/30 dark:text-emerald-300">
                        {entry.added.slice(0, 6).map((diff, i) => (
                          <div key={i} className="flex items-baseline gap-1.5 truncate">
                            <span className="select-none opacity-65" aria-hidden="true">
                              +
                            </span>
                            <span className="truncate">{diff.line.replace(/^[-*]\s+/, '')}</span>
                          </div>
                        ))}
                        {entry.added.length > 6 && (
                          <div className="text-[10.5px] opacity-75">
                            …{zh ? `另新增 ${entry.added.length - 6} 行` : `${entry.added.length - 6} more`}
                          </div>
                        )}
                      </div>
                    )}

                    <div className="flex items-center justify-end">
                      {entry.undoneBy ? (
                        <span className="inline-flex items-center gap-1 rounded-full bg-[var(--theme-surface-soft)] px-2 py-0.5 text-[11px] text-[var(--text-muted)]">
                          <Check size={10.5} />
                          <span>{zh ? '已撤销' : 'Undone'}</span>
                        </span>
                      ) : entry.undoable ? (
                        <Button
                          size="sm"
                          disabled={undoingId !== null}
                          onClick={() => void handleUndo(entry.id)}
                        >
                          <RotateCcw size={12} />
                          <span>{zh ? '一键撤销' : 'Undo'}</span>
                        </Button>
                      ) : null}
                    </div>
                  </div>
                ))}
              </div>
            ))
          )}
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5 p-3">
          {/* 顶部容量与视图模式控制栏 */}
          {subTab === 'soul' ? (
            <div className="flex items-center justify-between gap-2">
              <span className="text-[11.5px] text-[var(--text-muted)]">
                {zh
                  ? '定义身份、沟通语气与红线，每轮对话常驻生效。'
                  : 'Standing identity, tone, and hard boundaries.'}
              </span>
              <button
                type="button"
                onClick={() => setViewMode((m) => (m === 'edit' ? 'preview' : 'edit'))}
                className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-2 py-1 text-[11px] font-medium text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
              >
                {viewMode === 'edit' ? (
                  <>
                    <Eye size={11.5} />
                    <span>{zh ? '预览视图' : 'Preview'}</span>
                  </>
                ) : (
                  <>
                    <Pencil size={11} />
                    <span>{zh ? '返回编辑' : 'Edit'}</span>
                  </>
                )}
              </button>
            </div>
          ) : (
            <div className="space-y-2 rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-1.5 text-[11.5px] font-medium text-[var(--text)]">
                  <span className="shrink-0 tabular-nums">
                    {currentLineCount} / 200 {zh ? '行' : 'lines'}
                  </span>
                  <span className="truncate text-[11px] font-normal text-[var(--text-muted)]">
                    {zh ? '· 常驻预算' : '· Top 200'}
                  </span>
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setViewMode((m) => (m === 'edit' ? 'preview' : 'edit'))}
                    className="inline-flex items-center gap-1 rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-2 py-1 text-[11px] font-medium text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
                  >
                    {viewMode === 'edit' ? (
                      <>
                        <Eye size={11.5} />
                        <span>{zh ? '预览' : 'Preview'}</span>
                      </>
                    ) : (
                      <>
                        <Pencil size={11} />
                        <span>{zh ? '编辑' : 'Edit'}</span>
                      </>
                    )}
                  </button>
                  <Button
                    size="sm"
                    disabled={tidying || dirty}
                    title={dirty ? (zh ? '请先保存当前修改' : 'Save changes first') : undefined}
                    onClick={() => void handleRunTidyUp()}
                  >
                    <Sparkles size={12} />
                    <span>
                      {tidying ? (zh ? '整理中…' : 'Tidying…') : zh ? '立即整理' : 'Tidy-Up'}
                    </span>
                  </Button>
                </div>
              </div>
              <div
                className="h-1.5 w-full overflow-hidden rounded-full bg-neutral-500/12"
                aria-hidden="true"
              >
                <div
                  className={`h-full rounded-full transition-[width,background-color] duration-[var(--kv-dur-normal)] ${capacityBarCls}`}
                  style={{ width: `${capacityRatio}%` }}
                />
              </div>
            </div>
          )}

          {/* MEMORY 快速单行追加栏 */}
          {subTab === 'memory' && (
            <div className="flex items-center gap-1.5">
              <div className="min-w-0 flex-1">
                <Input
                  value={quickMemory}
                  onChange={setQuickMemory}
                  placeholder={
                    zh
                      ? '+ 快速记住一条新偏好或事实，按 Enter 追加…'
                      : '+ Quick-add a memory note (Enter)…'
                  }
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !e.nativeEvent.isComposing && quickMemory.trim()) {
                      e.preventDefault()
                      void handleQuickAddMemory()
                    }
                  }}
                />
              </div>
              {quickMemory.trim() && (
                <Button
                  size="sm"
                  disabled={saving}
                  onClick={() => void handleQuickAddMemory()}
                >
                  <Plus size={13} />
                  <span>{zh ? '追加' : 'Add'}</span>
                </Button>
              )}
            </div>
          )}

          {lastTidyOutcome && subTab === 'memory' && (
            <div className="kv-bot-card-in rounded-xl border border-blue-200/80 bg-blue-50/75 px-3 py-2 text-[11.5px] text-blue-800 dark:border-blue-800/60 dark:bg-blue-950/30 dark:text-blue-200">
              {lastTidyOutcome.appliedOps > 0
                ? zh
                  ? `整理完成：合并 ${lastTidyOutcome.mergedRemoved} 行 · 归档过期 ${lastTidyOutcome.retiredRemoved} 行 · 下沉专题 ${lastTidyOutcome.demotedMoved} 行（可在变更历史一键撤销）`
                  : `Applied ${lastTidyOutcome.appliedOps} ops`
                : zh
                  ? '记忆很干净，无需精简。'
                  : 'Memory is already clean.'}
            </div>
          )}

          {conflict && (
            <div className="kv-bot-card-in flex items-center justify-between gap-2 rounded-xl border border-amber-300 bg-amber-50 px-3 py-2 text-[11.5px] text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200">
              <span className="flex items-center gap-1.5">
                <AlertTriangle size={14} className="shrink-0" />
                <span>
                  {zh
                    ? '磁盘文件已由最新对话回合更新，可点击加载最新内容。'
                    : 'File updated on disk. Reload latest version.'}
                </span>
              </span>
              <Button size="sm" onClick={() => void loadCurrentDoc(subTab)}>
                {zh ? '加载最新' : 'Reload'}
              </Button>
            </div>
          )}

          <div className="flex min-h-0 flex-1 flex-col">
            {viewMode === 'preview' ? (
              <HomeDocPreview
                content={draft}
                zh={zh}
                onEdit={() => setViewMode('edit')}
              />
            ) : (
              <TextArea
                rows={15}
                className="min-h-[240px] flex-1 font-mono"
                value={draft}
                onChange={setDraft}
                onKeyDown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
                    e.preventDefault()
                    if (dirty && !saving) void handleSave()
                  }
                }}
                placeholder={
                  subTab === 'soul'
                    ? '# 名称\n\n描述它的职责、工作风格与边界…'
                    : '- 记录长期偏好与关键事实…'
                }
              />
            )}
          </div>

          <div className="flex shrink-0 items-center justify-between gap-2 pt-0.5">
            <div className="flex items-center gap-2 text-[11px] tabular-nums text-[var(--text-muted)]">
              <span>
                {currentLineCount} {zh ? '行' : 'L'} · {draft.length} {zh ? '字' : 'chars'}
              </span>
              {savedFlash && !dirty && (
                <span
                  className="kv-bot-pop inline-flex items-center gap-1 rounded-full bg-emerald-500/12 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300"
                  role="status"
                >
                  <Check size={11} />
                  <span>{zh ? '已保存' : 'Saved'}</span>
                </span>
              )}
              {dirty && (
                <span className="text-amber-700 dark:text-amber-300">
                  {zh ? '未保存修改' : 'Unsaved'}
                </span>
              )}
            </div>

            <div className="flex items-center gap-1.5">
              {dirty && (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    if (doc) setDraft(doc.content)
                    setConflict(false)
                  }}
                >
                  {zh ? '放弃修改' : 'Discard'}
                </Button>
              )}
              <Button
                size="sm"
                variant="primary"
                disabled={!dirty || saving}
                onClick={() => void handleSave()}
              >
                <Save size={13} />
                <span>{saving ? (zh ? '保存中…' : 'Saving…') : zh ? '保存' : 'Save'}</span>
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  )
}
