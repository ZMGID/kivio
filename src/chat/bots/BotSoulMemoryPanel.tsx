import { useCallback, useEffect, useMemo, useState } from 'react'
import { AlertTriangle, History, RefreshCw, RotateCcw, Save, Sparkles } from 'lucide-react'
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
  const [doc, setDoc] = useState<BotHomeDocument | null>(null)
  const [draft, setDraft] = useState('')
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

  // Real-time live sync when a Bot conversation turn updates SOUL.md or MEMORY.md on disk!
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

  const handleSave = async () => {
    if (!doc || subTab === 'history' || saving) return
    setSaving(true)
    try {
      const fileName = subTab === 'soul' ? 'SOUL.md' : 'MEMORY.md'
      const updated = await api.botsWriteHomeDoc(botId, fileName, draft, doc.signature)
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

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {/* 顶部三段切换 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--theme-surface-border)] px-3 py-2">
        <div className="flex items-center gap-1 rounded-lg bg-[var(--theme-surface-soft)] p-0.5 text-[12px]">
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
              onClick={() => setSubTab(key)}
              className={`rounded-md px-2.5 py-1 transition-colors ${
                subTab === key
                  ? 'bg-[var(--theme-surface)] font-medium text-[var(--text)] shadow-2xs'
                  : 'text-[var(--text-muted)] hover:text-[var(--text)]'
              }`}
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
          <RefreshCw size={13} className={loading ? 'animate-spin' : ''} />
        </IconButton>
      </div>

      {subTab === 'history' ? (
        <div className="custom-scrollbar min-h-0 flex-1 space-y-2.5 overflow-y-auto p-3">
          {history.length === 0 ? (
            <div className="flex flex-col items-center justify-center rounded-2xl border border-dashed border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-4 py-10 text-center">
              <History size={24} strokeWidth={1.5} className="mb-2 text-[var(--text-muted)]" />
              <p className="text-[12.5px] font-medium text-[var(--text)]">
                {zh ? '暂无记忆变更记录' : 'No memory history yet'}
              </p>
              <p className="mt-1 text-[11.5px] text-[var(--text-muted)]">
                {zh
                  ? '每次对话写入、手动编辑、显式遗忘与夜间 Tidy-Up 都会在此留痕，支持 90 天内一键撤销。'
                  : 'All memory edits and Tidy-Up runs are tracked here with 1-click Undo.'}
              </p>
            </div>
          ) : (
            history.map((entry) => (
              <div
                key={entry.id}
                className="space-y-2 rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3 text-[12px]"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="font-medium text-[var(--text)]">
                    {actorLabel(entry.actorKind, zh)}
                  </span>
                  <span className="tabular-nums text-[11px] text-[var(--text-muted)]">
                    {new Date(entry.createdAt * 1000).toLocaleString()}
                  </span>
                </div>

                {entry.removed.length > 0 && (
                  <div className="select-text space-y-0.5 rounded-lg bg-red-50/80 p-2 font-mono text-[11px] text-red-700 dark:bg-red-950/30 dark:text-red-300">
                    {entry.removed.slice(0, 6).map((diff, i) => (
                      <div key={i} className="truncate">
                        - {diff.line}
                      </div>
                    ))}
                  </div>
                )}

                {entry.added.length > 0 && (
                  <div className="select-text space-y-0.5 rounded-lg bg-emerald-50/80 p-2 font-mono text-[11px] text-emerald-800 dark:bg-emerald-950/30 dark:text-emerald-300">
                    {entry.added.slice(0, 6).map((diff, i) => (
                      <div key={i} className="truncate">
                        + {diff.line}
                      </div>
                    ))}
                  </div>
                )}

                <div className="flex items-center justify-end">
                  {entry.undoneBy ? (
                    <span className="text-[11px] text-[var(--text-muted)]">
                      {zh ? '已撤销' : 'Undone'}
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
            ))
          )}
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col gap-2.5 p-3">
          {/* 说明与预算提示栏 */}
          <div className="flex flex-wrap items-center justify-between gap-2 text-[11.5px] text-[var(--text-muted)]">
            <span>
              {subTab === 'soul'
                ? zh
                  ? '定义它的身份、沟通语气与红线，每轮对话常驻生效。'
                  : 'Standing identity, tone, and hard boundaries.'
                : zh
                  ? `前 200 行常驻注入（当前 ${currentLineCount} / 200 行），防未授权误删。`
                  : `First 200 lines injected (${currentLineCount} / 200 lines).`}
            </span>

            {subTab === 'memory' && (
              <Button
                size="sm"
                disabled={tidying || dirty}
                title={dirty ? (zh ? '请先保存当前修改' : 'Save changes first') : undefined}
                onClick={() => void handleRunTidyUp()}
              >
                <Sparkles size={12} />
                <span>{tidying ? (zh ? '整理中…' : 'Tidying…') : zh ? '立即整理' : 'Tidy-Up'}</span>
              </Button>
            )}
          </div>

          {lastTidyOutcome && subTab === 'memory' && (
            <div className="rounded-lg border border-blue-200/80 bg-blue-50/70 px-2.5 py-1.5 text-[11.5px] text-blue-800 dark:border-blue-800/60 dark:bg-blue-950/30 dark:text-blue-200">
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
            <div className="flex items-center justify-between gap-2 rounded-lg border border-amber-300 bg-amber-50 px-2.5 py-2 text-[11.5px] text-amber-900 dark:border-amber-800 dark:bg-amber-950/30 dark:text-amber-200">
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
            <TextArea
              rows={16}
              className="min-h-[260px] flex-1 font-mono"
              value={draft}
              onChange={setDraft}
              placeholder={
                subTab === 'soul'
                  ? '# 名称\n\n描述它的职责、工作风格与边界…'
                  : '- 记录长期偏好与关键事实…'
              }
            />
          </div>

          <div className="flex shrink-0 items-center justify-end gap-2">
            {savedFlash && !dirty && (
              <span className="text-[11.5px] font-medium text-emerald-600 dark:text-emerald-400" role="status">
                {zh ? '已保存' : 'Saved'}
              </span>
            )}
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
      )}
    </div>
  )
}
