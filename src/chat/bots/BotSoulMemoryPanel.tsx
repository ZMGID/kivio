import { useEffect, useMemo, useRef, useState, type CSSProperties, type Dispatch, type SetStateAction } from 'react'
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
import { TextArea } from '../../settings/public/controls'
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

function ActorIcon({ actorKind }: { actorKind: string }) {
  switch (actorKind) {
    case 'tidy_up':
      return <Sparkles size={13} className="shrink-0 text-violet-600 dark:text-violet-400" />
    case 'chat_kept':
      return <ShieldCheck size={13} className="shrink-0 text-amber-600 dark:text-amber-400" />
    case 'bot_forget':
    case 'forget':
      return <Trash2 size={12.5} className="shrink-0 text-rose-600 dark:text-rose-400" />
    case 'undo':
      return <RotateCcw size={12.5} className="shrink-0 text-emerald-600 dark:text-emerald-400" />
    case 'owner':
      return <Pencil size={12} className="shrink-0 text-[var(--text-muted)]" />
    default:
      return <Plus size={13} className="shrink-0 text-sky-600 dark:text-sky-400" />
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

/** 无框纯净文档预览（双击任意处切换回编辑） */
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
        className="flex flex-1 flex-col items-center justify-center p-6 text-center text-[12px] text-[var(--text-muted)]"
      >
        {zh ? '当前文档为空，点击开始编辑' : 'Empty document — click to edit'}
      </button>
    )
  }

  return (
    <div
      onDoubleClick={onEdit}
      title={zh ? '双击切换回编辑模式' : 'Double-click to edit'}
      className="custom-scrollbar min-h-[220px] flex-1 select-text space-y-1.5 overflow-y-auto px-3.5 py-3 text-[12.5px] leading-relaxed text-[var(--text)]"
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
            <div key={idx} className="flex items-start gap-2">
              <span
                className="mt-[7px] h-1 w-1 shrink-0 rounded-full bg-[var(--text-muted)]"
                aria-hidden="true"
              />
              <span className="min-w-0 flex-1 break-words">
                {dateMatch ? (
                  <>
                    <span className="mr-1.5 font-mono text-[11px] text-[var(--text-muted)]">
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

type Editor = { doc: BotHomeDocument; draft: string; conflict: boolean; saving: boolean }
type Editors = Record<string, Editor | undefined>
type PanelProps = { botId: string; active: boolean; lang: Lang }

export function BotSoulMemoryPanel(props: PanelProps) {
  const [editors, setEditors] = useState<Editors>({})
  return <BotMemoryView key={props.botId} {...props} editors={editors} setEditors={setEditors} />
}

function BotMemoryView({
  botId, active, lang, editors, setEditors,
}: PanelProps & { editors: Editors; setEditors: Dispatch<SetStateAction<Editors>> }) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])

  const [subTab, setSubTab] = useState<SubTab>('soul')
  const [viewMode, setViewMode] = useState<DocViewMode>('edit')
  const key = botId + '/' + subTab
  const editor = editors[key]
  const doc = editor?.doc
  const draft = editor?.draft ?? ''
  const saving = editor?.saving ?? false
  const conflict = editor?.conflict ?? false
  const setDraft = (text: string) => setEditors(prev => {
    const current = prev[key]
    return current ? { ...prev, [key]: { ...current, draft: text } } : prev
  })
  const [quickMemory, setQuickMemory] = useState('')
  const [loading, setLoading] = useState(false)
  const [savedKey, setSavedKey] = useState<string | null>(null)
  const [refresh, setRefresh] = useState(0)
  const reloadIntent = useRef<{ key: string; draft: string } | null>(null)
  const [tidying, setTidying] = useState(false)
  const [lastTidyOutcome, setLastTidyOutcome] = useState<TidyUpOutcome | null>(null)

  const [history, setHistory] = useState<BotMemoryHistoryEntry[]>([])
  const [undoingId, setUndoingId] = useState<string | null>(null)

  const dirty = Boolean(doc && draft !== doc.content)
  const currentLineCount = draft ? draft.split('\n').length : 0
  const segIndex = Math.max(0, SUB_TABS.indexOf(subTab))

  useEffect(() => {
    setViewMode('edit')
  }, [botId, subTab])

  const externalSignature = subTab === 'soul' ? bot?.soulSignature : bot?.memorySignature
  const requestReload = () => setRefresh(version => version + 1)
  const reloadFromDisk = () => {
    reloadIntent.current = { key, draft }
    requestReload()
  }

  useEffect(() => {
    if (!active || !botId || saving) return
    let current = true
    const discard = reloadIntent.current
    reloadIntent.current = null
    setLoading(true)
    const read = async () => {
      if (subTab === 'history') {
        const entries = await api.botsListMemoryHistory(botId)
        if (current) setHistory(entries)
        return
      }
      const loaded = await api.botsReadHomeDoc(botId, subTab === 'soul' ? 'SOUL.md' : 'MEMORY.md')
      if (!current) return
      setEditors(prev => {
        const old = prev[key]
        if (old?.saving) return prev
        const preserve = old && old.draft !== old.doc.content
          && !(discard?.key === key && discard.draft === old.draft)
        return { ...prev, [key]: preserve
          ? { ...old, conflict: old.doc.signature !== loaded.signature }
          : { doc: loaded, draft: loaded.content, conflict: false, saving: false } }
      })
    }
    void read().catch(err => {
      if (current) notifyError(botErrorMessage(err))
    }).finally(() => {
      if (current) setLoading(false)
    })
    return () => { current = false }
  }, [active, botId, key, subTab, externalSignature, refresh, saving, setEditors])

  const persistContent = async (content: string) => {
    if (!editor || saving || subTab === 'history') return
    const fileName = subTab === 'soul' ? 'SOUL.md' : 'MEMORY.md'
    setEditors(prev => ({ ...prev, [key]: { ...editor, draft: content, saving: true } }))
    try {
      const updated = await api.botsWriteHomeDoc(botId, fileName, content, editor.doc.signature)
      setEditors(prev => {
        const latest = prev[key]
        if (!latest) return prev
        return { ...prev, [key]: {
          doc: updated, draft: latest.draft === content ? updated.content : latest.draft,
          conflict: false, saving: false,
        } }
      })
      setSavedKey(key)
      window.setTimeout(() => setSavedKey(null), 2000)
      await refreshBotsSnapshot()
    } catch (err) {
      const message = botErrorMessage(err)
      const diskConflict = message.includes('disk_conflict')
      setEditors(prev => {
        const latest = prev[key]
        return latest ? { ...prev, [key]: { ...latest, saving: false, conflict: latest.conflict || diskConflict } } : prev
      })
      if (!diskConflict) notifyError(message)
    }
  }

  const handleSave = () => persistContent(draft)

  const handleQuickAddMemory = async () => {
    const text = quickMemory.trim()
    if (!text || subTab !== 'memory' || !doc || saving) return
    const nextContent = insertMemoryBullet(draft, text)
    setQuickMemory('')
    if (!dirty && doc) {
      await persistContent(nextContent)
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
      requestReload()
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
      await api.botsUndoMemoryChange(botId, historyId)
      requestReload()
      await refreshBotsSnapshot()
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
      {/* 顶部三段切换 */}
      <div className="flex shrink-0 items-center justify-between gap-2 px-3.5 pb-1 pt-2.5">
        <div
          className="kv-bot-segment"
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
          onClick={reloadFromDisk}
        >
          <RefreshCw size={13} className={loading ? 'kv-bot-spin' : ''} />
        </IconButton>
      </div>

      {(loading || tidying) && <div className="kv-bot-progress shrink-0" aria-hidden="true" />}

      {subTab === 'history' ? (
        <div className="custom-scrollbar min-h-0 flex-1 space-y-4 overflow-y-auto px-3.5 pb-6 pt-2">
          {groupedHistory.length === 0 ? (
            <div className="kv-bot-panel-card flex flex-col items-center justify-center px-5 py-10 text-center">
              <History size={22} strokeWidth={1.6} className="mb-2 text-[var(--text-muted)]" />
              <p className="text-[12.5px] font-medium text-[var(--text)]">
                {zh ? '暂无记忆变更记录' : 'No memory history yet'}
              </p>
              <p className="mt-1 text-[11.5px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '对话写入、手动编辑、显式遗忘与夜间整理均在此留痕，支持 90 天内一键撤销。'
                  : 'All memory edits and Tidy-Up runs are tracked here with 1-click Undo.'}
              </p>
            </div>
          ) : (
            groupedHistory.map((group) => (
              <div key={group.dayLabel}>
                <div className="kv-bot-section-head">
                  <span className="kv-bot-section-title">{group.dayLabel}</span>
                </div>

                <div className="kv-bot-panel-card kv-bot-panel-divide">
                  {group.entries.map((entry) => (
                    <div key={entry.id} className="space-y-2 px-3 py-2.5 text-[12px]">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex min-w-0 items-center gap-1.5">
                          <ActorIcon actorKind={entry.actorKind} />
                          <span className="truncate font-medium text-[var(--text)]">
                            {actorLabel(entry.actorKind, zh)}
                          </span>
                          <span className="shrink-0 tabular-nums text-[11px] text-[var(--text-muted)]">
                            {formatTimeShort(entry.createdAt)}
                          </span>
                        </div>

                        {entry.undoneBy ? (
                          <span className="shrink-0 text-[11px] text-[var(--text-muted)]">
                            {zh ? '已撤销' : 'Undone'}
                          </span>
                        ) : entry.undoable ? (
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={undoingId !== null}
                            onClick={() => void handleUndo(entry.id)}
                          >
                            <RotateCcw size={12} />
                            <span>{zh ? '一键撤销' : 'Undo'}</span>
                          </Button>
                        ) : null}
                      </div>

                      <div className="select-text space-y-1 pl-0.5 font-mono text-[11px]">
                        {entry.removed.slice(0, 6).map((diff, i) => (
                          <div
                            key={`rm-${i}`}
                            className="flex items-baseline gap-1.5 truncate border-l-2 border-red-400/80 pl-2 text-red-700 dark:text-red-300"
                          >
                            <span className="select-none opacity-65" aria-hidden="true">
                              −
                            </span>
                            <span className="truncate">{diff.line.replace(/^[-*]\s+/, '')}</span>
                          </div>
                        ))}
                        {entry.removed.length > 6 && (
                          <div className="pl-2.5 text-[10.5px] text-[var(--text-muted)]">
                            …{zh ? `另移除 ${entry.removed.length - 6} 行` : `${entry.removed.length - 6} more`}
                          </div>
                        )}
                        {entry.added.slice(0, 6).map((diff, i) => (
                          <div
                            key={`add-${i}`}
                            className="flex items-baseline gap-1.5 truncate border-l-2 border-emerald-500/80 pl-2 text-emerald-700 dark:text-emerald-300"
                          >
                            <span className="select-none opacity-65" aria-hidden="true">
                              +
                            </span>
                            <span className="truncate">{diff.line.replace(/^[-*]\s+/, '')}</span>
                          </div>
                        ))}
                        {entry.added.length > 6 && (
                          <div className="pl-2.5 text-[10.5px] text-[var(--text-muted)]">
                            …{zh ? `另新增 ${entry.added.length - 6} 行` : `${entry.added.length - 6} more`}
                          </div>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            ))
          )}
        </div>
      ) : (
        <div className="kv-bot-doc-sheet">
          {/* 顶部扁平状态条 */}
          {subTab === 'soul' ? (
            <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[color-mix(in_srgb,var(--text)_6%,transparent)] px-3.5 py-2">
              <span className="truncate text-[11.5px] text-[var(--text-muted)]">
                {zh ? '身份、语气与红线，每轮常驻生效' : 'Standing identity, tone, and boundaries'}
              </span>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => setViewMode((m) => (m === 'edit' ? 'preview' : 'edit'))}
              >
                {viewMode === 'edit' ? <Eye size={12} /> : <Pencil size={11.5} />}
                <span>{viewMode === 'edit' ? (zh ? '预览' : 'Preview') : zh ? '编辑' : 'Edit'}</span>
              </Button>
            </div>
          ) : (
            <div className="shrink-0 border-b border-[color-mix(in_srgb,var(--text)_6%,transparent)]">
              <div className="flex items-center justify-between gap-2 px-3.5 pb-1.5 pt-2">
                <div className="flex min-w-0 items-center gap-1.5 text-[11.5px] text-[var(--text-muted)]">
                  <span className="shrink-0 font-medium tabular-nums text-[var(--text)]">
                    {currentLineCount} / 200 {zh ? '行' : 'lines'}
                  </span>
                  <span className="truncate">{zh ? '· 常驻预算' : '· Top 200'}</span>
                </div>
                <div className="flex items-center gap-1">
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() => setViewMode((m) => (m === 'edit' ? 'preview' : 'edit'))}
                  >
                    {viewMode === 'edit' ? <Eye size={12} /> : <Pencil size={11.5} />}
                    <span>{viewMode === 'edit' ? (zh ? '预览' : 'Preview') : zh ? '编辑' : 'Edit'}</span>
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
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
              <div className="mx-3.5 mb-2 h-1 overflow-hidden rounded-full bg-neutral-500/12" aria-hidden="true">
                <div
                  className={`h-full rounded-full transition-[width,background-color] duration-[var(--kv-dur-normal)] ${capacityBarCls}`}
                  style={{ width: `${capacityRatio}%` }}
                />
              </div>

              {/* 无框单行快速追加栏 */}
              <div className="flex items-center gap-2 border-t border-[color-mix(in_srgb,var(--text)_6%,transparent)] px-3.5 py-1.5">
                <input
                  type="text"
                  disabled={!doc}
                  value={quickMemory}
                  onChange={(e) => setQuickMemory(e.target.value)}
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
                  className="kv-bot-bare-quick-input flex-1"
                />
                {quickMemory.trim() && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={saving}
                    onClick={() => void handleQuickAddMemory()}
                  >
                    <span>{zh ? '追加' : 'Add'}</span>
                  </Button>
                )}
              </div>
            </div>
          )}

          {lastTidyOutcome && subTab === 'memory' && (
            <div className="border-b border-blue-200/70 bg-blue-50/55 px-3.5 py-1.5 text-[11.5px] text-blue-800 dark:border-blue-800/50 dark:bg-blue-950/25 dark:text-blue-200">
              {lastTidyOutcome.appliedOps > 0
                ? zh
                  ? `整理完成：合并 ${lastTidyOutcome.mergedRemoved} 行 · 归档过期 ${lastTidyOutcome.retiredRemoved} 行 · 下沉专题 ${lastTidyOutcome.demotedMoved} 行`
                  : `Applied ${lastTidyOutcome.appliedOps} ops`
                : zh
                  ? '记忆很干净，无需精简。'
                  : 'Memory is already clean.'}
            </div>
          )}

          {conflict && (
            <div className="flex items-center justify-between gap-2 border-b border-amber-200/80 bg-amber-50/65 px-3.5 py-1.5 text-[11.5px] text-amber-900 dark:border-amber-800/60 dark:bg-amber-950/30 dark:text-amber-200">
              <span className="flex items-center gap-1.5">
                <AlertTriangle size={13.5} className="shrink-0" />
                <span>
                  {zh ? '文件已由最新回合更新' : 'File updated on disk'}
                </span>
              </span>
              <Button size="sm" variant="ghost" onClick={reloadFromDisk}>
                {zh ? '加载最新' : 'Reload'}
              </Button>
            </div>
          )}

          {/* 无边框纯纸面文档编辑区 */}
          <div className="flex min-h-0 flex-1 flex-col">
            {viewMode === 'preview' ? (
              <HomeDocPreview
                content={draft}
                zh={zh}
                onEdit={() => setViewMode('edit')}
              />
            ) : (
              <TextArea
                variant="plain"
                rows={15}
                mono
                className="min-h-[220px] flex-1 !px-3.5 !py-3 !text-[12.5px] !leading-relaxed"
                value={draft}
                disabled={!doc}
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

          <div className="flex shrink-0 items-center justify-between gap-2 border-t border-[color-mix(in_srgb,var(--text)_6%,transparent)] bg-[color-mix(in_srgb,var(--text)_1.5%,var(--theme-surface))] px-3.5 py-2">
            <div className="flex items-center gap-2 text-[11px] tabular-nums text-[var(--text-muted)]">
              <span>
                {currentLineCount} {zh ? '行' : 'L'} · {draft.length} {zh ? '字' : 'chars'}
              </span>
              {savedKey === key && !dirty && (
                <span
                  className="kv-bot-pop inline-flex items-center gap-1 font-medium text-emerald-600 dark:text-emerald-400"
                  role="status"
                >
                  <Check size={11} />
                  <span>{zh ? '已保存' : 'Saved'}</span>
                </span>
              )}
              {dirty && (
                <span className="text-amber-700 dark:text-amber-300">
                  {zh ? '未保存' : 'Unsaved'}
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
                    requestReload()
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
