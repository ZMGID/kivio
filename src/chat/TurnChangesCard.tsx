import { memo, useEffect, useRef, useState } from 'react'
import { ChevronRight, FileDiff } from 'lucide-react'
import { Button } from '../components/Button'
import { FileIcon } from '../components/FileIcon'
import { notifyError } from '../components/appNoticeStore'
import { useT } from '../components/i18n'
import { ChatDisclosureBody } from './ChatDisclosureBody'
import { requestDockDiffPreview, requestDockPreview } from './dock/dockPreview'
import { loadTurnChangesPatch, type TurnChangedFileItem, type TurnChangesView } from './turnChanges'
import { useWorkDisclosure } from './workDisclosure'

function replaceCount(template: string, count: number): string {
  return template.replace('{n}', () => String(count))
}

function DiffCountBadge({ additions, deletions, className = 'text-[12px]' }: {
  additions: number
  deletions: number
  className?: string
}) {
  if (additions <= 0 && deletions <= 0) return null
  return (
    <span className={`shrink-0 font-mono tabular-nums ${className}`}>
      {additions > 0 && <span className="text-success">+{additions}</span>}
      {additions > 0 && deletions > 0 && ' '}
      {deletions > 0 && <span className="text-danger">-{deletions}</span>}
    </span>
  )
}

export const TurnChangesCard = memo(function TurnChangesCard({
  messageId,
  conversationId,
  changes,
}: {
  messageId: string
  conversationId?: string | null
  changes: TurnChangesView
}) {
  const t = useT()
  const [open, setOpen] = useWorkDisclosure('turn-changes', messageId, false)
  const [loading, setLoading] = useState(false)
  const scopeRef = useRef({ active: true, conversationId })
  scopeRef.current.conversationId = conversationId
  useEffect(() => {
    const scope = scopeRef.current
    scope.active = true
    return () => {
      scope.active = false
    }
  }, [])

  const summaryTitle = changes.totalFiles === 1
    ? t.chatTurnFileChangedOne
    : replaceCount(t.chatTurnFilesChanged, changes.totalFiles)
  const canOpenDiff = Boolean((changes.diffId && conversationId) || changes.fallbackPatch)
  const hiddenFileCount = Math.max(0, changes.totalFiles - changes.files.length)

  const openDiff = async (focusPath?: string) => {
    if (!canOpenDiff || loading) return
    const targetConversationId = conversationId
    setLoading(true)
    try {
      const patch = await loadTurnChangesPatch(targetConversationId, changes)
      if (!scopeRef.current.active || scopeRef.current.conversationId !== targetConversationId) return
      requestDockDiffPreview({
        title: `${t.chatTurnReview} · ${summaryTitle}`,
        patch,
        truncated: changes.truncated,
        focusPath,
        conversationId: targetConversationId,
      })
    } catch (error) {
      if (scopeRef.current.active && scopeRef.current.conversationId === targetConversationId) {
        notifyError(`${t.chatTurnDiffLoadFailed}${String(error)}`)
      }
    } finally {
      if (scopeRef.current.active) setLoading(false)
    }
  }

  const handleFileClick = (file: TurnChangedFileItem) => {
    if (canOpenDiff) {
      void openDiff(file.path)
      return
    }
    if (file.status !== 'D') {
      requestDockPreview(file.path, { conversationId })
    }
  }

  return (
    <section
      aria-label={summaryTitle}
      data-turn-changes-card
      className="not-prose mt-3 overflow-hidden rounded-xl border border-neutral-200/80 bg-[var(--theme-surface)]"
    >
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <button
          type="button"
          onClick={() => setOpen(!open)}
          aria-expanded={open}
          data-chat-disclosure
          data-tauri-drag-region="false"
          className="group flex min-w-0 flex-1 items-center gap-2 rounded-md py-0.5 text-left text-[13px] leading-5 text-neutral-800 transition-colors hover:text-neutral-950"
        >
          <span className="truncate font-medium">{summaryTitle}</span>
          <DiffCountBadge additions={changes.additions} deletions={changes.deletions} />
          <ChevronRight
            size={14}
            strokeWidth={2}
            aria-hidden="true"
            className={`shrink-0 text-neutral-400 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-out)] group-hover:text-neutral-600 ${open ? 'rotate-90' : ''}`}
          />
        </button>
        <Button
          size="sm"
          disabled={loading || !canOpenDiff}
          onClick={() => void openDiff()}
        >
          <FileDiff />
          {t.chatTurnReview}
        </Button>
      </div>

      <ChatDisclosureBody open={open}>
        {() => (
          <div className="custom-scrollbar max-h-64 overflow-y-auto border-t border-neutral-200/70 px-1.5 py-1.5">
            <div className="flex flex-col gap-0.5">
              {changes.files.map((file) => {
                const subPath = file.status === 'R' && file.oldPath
                  ? `${file.oldPath} → ${file.path}`
                  : file.directory
                const rowInteractive = canOpenDiff || file.status !== 'D'
                return (
                  <button
                    key={`${file.status}:${file.oldPath ?? ''}->${file.path}`}
                    type="button"
                    disabled={!rowInteractive || loading}
                    onClick={() => handleFileClick(file)}
                    title={file.path}
                    className="flex w-full min-w-0 items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[12px] leading-4 transition-colors enabled:hover:bg-neutral-500/8 disabled:opacity-70"
                  >
                    <FileIcon name={file.basename} size={14} className="shrink-0" />
                    <span className={`font-medium text-neutral-800 ${subPath ? 'max-w-[55%] shrink-0 truncate' : 'min-w-0 flex-1 truncate'}`}>
                      {file.basename}
                    </span>
                    {subPath && (
                      <span className="min-w-0 flex-1 truncate text-[11px] text-neutral-400 dark:text-neutral-500">
                        {subPath}
                      </span>
                    )}
                    <span className="ml-auto flex shrink-0 items-center gap-1.5">
                      {file.status === 'A' && (
                        <span className="rounded bg-emerald-500/15 px-1 py-0.5 text-[10px] leading-none text-success">
                          {t.dockDiffNewFile}
                        </span>
                      )}
                      {file.status === 'D' && (
                        <span className="rounded bg-red-500/15 px-1 py-0.5 text-[10px] leading-none text-danger">
                          {t.dockDiffDeletedFile}
                        </span>
                      )}
                      {file.status === 'R' && (
                        <span className="rounded bg-sky-500/15 px-1 py-0.5 text-[10px] leading-none text-sky-700 dark:text-sky-300">
                          {t.dockDiffRenamedFile}
                        </span>
                      )}
                      {file.binary && (
                        <span className="rounded bg-neutral-500/15 px-1 py-0.5 text-[10px] leading-none text-neutral-500">
                          {t.dockDiffBinary}
                        </span>
                      )}
                      <DiffCountBadge
                        additions={file.additions}
                        deletions={file.deletions}
                        className="text-[11px]"
                      />
                    </span>
                  </button>
                )
              })}
              {hiddenFileCount > 0 && canOpenDiff && (
                <button
                  type="button"
                  disabled={loading}
                  onClick={() => void openDiff()}
                  className="mt-0.5 rounded-lg px-2 py-1 text-left text-[11px] text-neutral-500 transition-colors hover:bg-neutral-500/8 hover:text-neutral-800"
                >
                  {replaceCount(t.chatTurnFilesMore, hiddenFileCount)}
                </button>
              )}
            </div>
          </div>
        )}
      </ChatDisclosureBody>
    </section>
  )
})
