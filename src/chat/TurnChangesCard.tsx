import { memo, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from 'react'
import {
  AtSign,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Copy,
  Eye,
  FileDiff,
} from 'lucide-react'
import { Button, IconButton } from '../components/Button'
import { FileIcon, FolderIcon } from '../components/FileIcon'
import { notifyError } from '../components/appNoticeStore'
import { useT } from '../components/i18n'
import { ChatDisclosureBody } from './ChatDisclosureBody'
import { insertTextIntoComposer } from './composerInsert'
import { DockContextMenu, type DockMenuAnchor, type DockMenuItem } from './dock/DockContextMenu'
import { requestDockDiffPreview, requestDockPreview } from './dock/dockPreview'
import { formatComposerFileMention } from './slashCommands'
import {
  buildTurnChangesTree,
  formatCompactDiffCount,
  loadTurnChangesPatch,
  type TurnChangedFileItem,
  type TurnChangesTreeNode,
  type TurnChangesView,
} from './turnChanges'
import { useWorkDisclosure } from './workDisclosure'

function replaceCount(template: string, count: number): string {
  return template.replace('{n}', () => String(count))
}

function DiffCountBadge({
  additions,
  deletions,
  aligned = false,
  className = 'text-[12px]',
}: {
  additions: number
  deletions: number
  aligned?: boolean
  className?: string
}) {
  if (additions <= 0 && deletions <= 0) return null
  if (aligned) {
    return (
      <span
        aria-label={`+${additions} -${deletions}`}
        className={`inline-grid shrink-0 grid-cols-[auto_auto] items-center gap-1.5 text-right font-mono tabular-nums ${className}`}
      >
        <span className="text-success">
          {additions > 0 ? `+${formatCompactDiffCount(additions)}` : ''}
        </span>
        <span className="text-danger">
          {deletions > 0 ? `-${formatCompactDiffCount(deletions)}` : ''}
        </span>
      </span>
    )
  }
  return (
    <span className={`inline-flex shrink-0 items-center gap-1 font-mono tabular-nums ${className}`}>
      {additions > 0 && <span className="text-success">+{formatCompactDiffCount(additions)}</span>}
      {deletions > 0 && <span className="text-danger">-{formatCompactDiffCount(deletions)}</span>}
    </span>
  )
}

interface VisibleTreeRow {
  node: TurnChangesTreeNode
  depth: number
}

function collectDirectoryPaths(nodes: readonly TurnChangesTreeNode[], out: string[] = []): string[] {
  for (const node of nodes) {
    if (node.kind === 'directory') {
      out.push(node.path)
      collectDirectoryPaths(node.children, out)
    }
  }
  return out
}

function collectVisibleRows(
  nodes: readonly TurnChangesTreeNode[],
  overrides: Readonly<Record<string, boolean>>,
  defaultExpanded: boolean,
  depth = 0,
  out: VisibleTreeRow[] = [],
): VisibleTreeRow[] {
  for (const node of nodes) {
    out.push({ node, depth })
    if (node.kind === 'directory' && (overrides[node.path] ?? defaultExpanded)) {
      collectVisibleRows(node.children, overrides, defaultExpanded, depth + 1, out)
    }
  }
  return out
}

const EMPTY_OVERRIDES: Readonly<Record<string, boolean>> = {}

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
  const [open, setOpen] = useWorkDisclosure('turn-changes', messageId, true)
  const [allDirsExpanded, setAllDirsExpanded] = useState(() => changes.files.length <= 6)
  const [dirExpansionState, setDirExpansionState] = useState<{
    key: string
    overrides: Record<string, boolean>
  }>({ key: '', overrides: {} })
  const [loading, setLoading] = useState(false)
  const [contextMenu, setContextMenu] = useState<{
    anchor: DockMenuAnchor
    file: TurnChangedFileItem
  } | null>(null)

  const scopeRef = useRef({ active: true, conversationId })
  scopeRef.current.conversationId = conversationId
  useEffect(() => {
    const scope = scopeRef.current
    scope.active = true
    return () => {
      scope.active = false
    }
  }, [])

  const treeNodes = useMemo(() => buildTurnChangesTree(changes.files), [changes.files])
  const directoryPaths = useMemo(() => collectDirectoryPaths(treeNodes), [treeNodes])
  const hasDirectories = directoryPaths.length > 0
  const expansionKey = `${allDirsExpanded ? '1' : '0'}\u0000${directoryPaths.join('\u0000')}`
  const overrides = dirExpansionState.key === expansionKey ? dirExpansionState.overrides : EMPTY_OVERRIDES

  const rows = useMemo(
    () => collectVisibleRows(treeNodes, overrides, allDirsExpanded),
    [treeNodes, overrides, allDirsExpanded],
  )

  const everyDirectoryCurrentlyExpanded = useMemo(
    () => hasDirectories && directoryPaths.every((p) => overrides[p] ?? allDirsExpanded),
    [hasDirectories, directoryPaths, overrides, allDirsExpanded],
  )

  const summaryTitle = changes.totalFiles === 1
    ? t.chatTurnFileChangedOne
    : replaceCount(t.chatTurnFilesChanged, changes.totalFiles)
  const canOpenDiff = Boolean((changes.diffId && conversationId) || changes.fallbackPatch)
  const hiddenFileCount = Math.max(0, changes.totalFiles - changes.files.length)

  const toggleAllDirectories = () => {
    const next = !everyDirectoryCurrentlyExpanded
    setAllDirsExpanded(next)
    setDirExpansionState({ key: '', overrides: {} })
    if (!open) setOpen(true)
  }

  const toggleDirectory = (dirPath: string) => {
    setDirExpansionState((current) => {
      const prev = current.key === expansionKey ? current.overrides : {}
      return {
        key: expansionKey,
        overrides: {
          ...prev,
          [dirPath]: !(prev[dirPath] ?? allDirsExpanded),
        },
      }
    })
  }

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
        focusPath: focusPath ?? changes.files[0]?.path,
        conversationId: targetConversationId,
        turnMessageId: messageId,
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

  const handleFileContextMenu = (e: ReactMouseEvent, file: TurnChangedFileItem) => {
    e.preventDefault()
    setContextMenu({ anchor: { left: e.clientX, top: e.clientY }, file })
  }

  const buildMenuItems = (file: TurnChangedFileItem): DockMenuItem[] => {
    const items: DockMenuItem[] = []
    if (canOpenDiff) {
      items.push({
        key: 'review-diff',
        label: t.chatTurnReview,
        icon: <FileDiff strokeWidth={1.75} />,
        onSelect: () => void openDiff(file.path),
      })
    }
    if (file.status !== 'D') {
      items.push({
        key: 'open-preview',
        label: t.chatTurnOpenPreview,
        icon: <Eye strokeWidth={1.75} />,
        onSelect: () => {
          requestDockPreview(file.path, { conversationId })
        },
      })
    }
    items.push({
      key: 'copy-path',
      label: t.dockCopyPath,
      icon: <Copy strokeWidth={1.75} />,
      onSelect: () => {
        void navigator.clipboard?.writeText(file.path).catch(() => {})
      },
    })
    items.push({
      key: 'insert-mention',
      label: t.dockInsertMention,
      icon: <AtSign strokeWidth={1.75} />,
      onSelect: () => {
        insertTextIntoComposer(`${formatComposerFileMention(file.path)} `)
      },
    })
    return items
  }

  return (
    <section
      aria-label={summaryTitle}
      data-turn-changes-card
      className="not-prose mt-3 overflow-hidden rounded-xl border border-neutral-200/70 bg-[var(--theme-surface-soft)]"
    >
      <div className="flex items-center justify-between gap-2 px-3 py-1.5">
        <button
          type="button"
          onClick={() => setOpen(!open)}
          aria-expanded={open}
          data-chat-disclosure
          data-tauri-drag-region="false"
          className="group flex min-w-0 flex-1 items-center gap-2 rounded-md py-0.5 text-left text-[12.5px] leading-5 text-foreground transition-colors"
        >
          <ChevronRight
            size={14}
            strokeWidth={2}
            aria-hidden="true"
            className={`shrink-0 text-neutral-400 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-out)] group-hover:text-neutral-600 dark:group-hover:text-neutral-300 ${open ? 'rotate-90' : ''}`}
          />
          <span className="truncate font-medium">{summaryTitle}</span>
          <DiffCountBadge additions={changes.additions} deletions={changes.deletions} />
        </button>

        <div className="flex shrink-0 items-center gap-1">
          {hasDirectories && (
            <IconButton
              size="sm"
              variant="ghost"
              label={everyDirectoryCurrentlyExpanded ? t.chatTurnCollapseFolders : t.chatTurnExpandFolders}
              onClick={toggleAllDirectories}
            >
              {everyDirectoryCurrentlyExpanded ? (
                <ChevronsDownUp size={13} strokeWidth={1.85} />
              ) : (
                <ChevronsUpDown size={13} strokeWidth={1.85} />
              )}
            </IconButton>
          )}
          <Button
            size="sm"
            variant="ghost"
            disabled={loading || !canOpenDiff}
            onClick={() => void openDiff()}
          >
            <FileDiff size={13} />
            {t.chatTurnReview}
          </Button>
        </div>
      </div>

      <ChatDisclosureBody open={open}>
        {() => (
          <div className="custom-scrollbar max-h-72 overflow-x-hidden overflow-y-auto border-t border-neutral-200/60 px-1.5 py-1.5">
            <div className="flex flex-col">
              {rows.map(({ node, depth }) => {
                const indentDepth = Math.min(depth, 5)
                const leftPadding = 8 + indentDepth * 14
                const indentGuides = Array.from({ length: indentDepth }, (_, level) => (
                  <span
                    key={level}
                    aria-hidden="true"
                    className="pointer-events-none absolute bottom-0 top-0 w-px bg-neutral-500/12"
                    style={{ left: 8 + level * 14 + 6 }}
                  />
                ))

                if (node.kind === 'directory') {
                  const isExpanded = overrides[node.path] ?? allDirsExpanded
                  return (
                    <button
                      key={`dir:${node.path}`}
                      type="button"
                      aria-expanded={isExpanded}
                      onClick={() => toggleDirectory(node.path)}
                      title={node.path}
                      style={{ paddingLeft: leftPadding }}
                      className="group relative flex h-7 w-full min-w-0 items-center gap-1.5 rounded-md pr-2 text-left text-[12px] leading-4 transition-colors hover:bg-neutral-500/8"
                    >
                      {indentGuides}
                      <ChevronRight
                        size={13}
                        strokeWidth={2}
                        aria-hidden="true"
                        className={`shrink-0 text-neutral-400 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-out)] group-hover:text-neutral-600 dark:group-hover:text-neutral-300 ${isExpanded ? 'rotate-90' : ''}`}
                      />
                      <FolderIcon open={isExpanded} size={14} className="shrink-0" />
                      <span className="min-w-0 flex-1 truncate font-mono text-[11.5px] text-neutral-600 group-hover:text-foreground dark:text-neutral-400">
                        {node.name}
                      </span>
                      <DiffCountBadge
                        additions={node.additions}
                        deletions={node.deletions}
                        aligned
                        className="text-[11px]"
                      />
                    </button>
                  )
                }

                const { file } = node
                const rowInteractive = canOpenDiff || file.status !== 'D'
                const renameOrigin = file.status === 'R' && file.oldPath ? file.oldPath : null
                return (
                  <button
                    key={`file:${file.status}:${file.oldPath ?? ''}->${file.path}`}
                    type="button"
                    disabled={!rowInteractive || loading}
                    onClick={() => handleFileClick(file)}
                    onContextMenu={(e) => handleFileContextMenu(e, file)}
                    title={renameOrigin ? `${renameOrigin} → ${file.path}` : file.path}
                    style={{ paddingLeft: leftPadding }}
                    className="group relative flex h-7 w-full min-w-0 items-center gap-1.5 rounded-md pr-2 text-left text-[12px] leading-4 transition-colors enabled:hover:bg-neutral-500/8 disabled:opacity-70"
                  >
                    {indentGuides}
                    {(hasDirectories || depth > 0) && (
                      <span aria-hidden="true" className="w-[13px] shrink-0" />
                    )}
                    <FileIcon name={file.path} size={14} className="shrink-0" />
                    <span className="min-w-0 truncate font-mono text-[12px] text-neutral-800 group-hover:text-foreground">
                      {node.name}
                    </span>
                    {renameOrigin && (
                      <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-neutral-400 dark:text-neutral-500">
                        ← {renameOrigin}
                      </span>
                    )}
                    <span className="ml-auto flex shrink-0 items-center gap-1.5 pl-1">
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
                        aligned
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
                  className="mt-0.5 rounded-md px-2 py-1 text-left text-[11px] text-neutral-500 transition-colors hover:bg-neutral-500/8 hover:text-foreground"
                >
                  {replaceCount(t.chatTurnFilesMore, hiddenFileCount)}
                </button>
              )}
            </div>
          </div>
        )}
      </ChatDisclosureBody>

      {contextMenu && (
        <DockContextMenu
          anchor={contextMenu.anchor}
          items={buildMenuItems(contextMenu.file)}
          onClose={() => setContextMenu(null)}
        />
      )}
    </section>
  )
})
