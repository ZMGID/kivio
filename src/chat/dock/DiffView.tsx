// 轻量 Diff 渲染与轮次审查面板：文件分组卡片 + 单栏/双栏对比 + 双行号 + 词级差异高亮 + 轮次切换 + 文件树速跳。
import { useEffect, useMemo, useRef, useState } from 'react'
import {
  Check,
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Columns2,
  Copy,
  Eye,
  FolderTree,
  Rows3,
  WrapText,
  X,
} from 'lucide-react'
import { IconButton } from '../../components/Button'
import { FileIcon, FolderIcon } from '../../components/FileIcon'
import { notifyError } from '../../components/appNoticeStore'
import { i18n, type Lang } from '../../components/i18n'
import { copyToClipboard } from '../../utils/clipboard'
import {
  buildTurnChangesTree,
  collectConversationTurnChanges,
  formatCompactDiffCount,
  loadTurnChangesPatch,
  type ConversationTurnChangesItem,
  type TurnChangedFileItem,
  type TurnChangesTreeNode,
} from '../turnChanges'
import type { ChatMessage } from '../types'
import { usePopoverMenu } from '../usePopoverMenu'
import { countDiffStats, intralineRanges, parseDiff, type DiffFile, type DiffLine } from './diffParse'

export type DiffLayoutMode = 'unified' | 'split'

type DiffViewProps = {
  patch: string
  truncated?: boolean
  lang: Lang
  /** patch 为空时的占位文案；不传则不渲染空态。 */
  emptyText?: string
  /** 打开时自动展开并滚动定位的目标文件路径。 */
  focusPath?: string
  focusNonce?: number
  layout?: DiffLayoutMode
  wordWrap?: boolean
  collapsedKeys?: ReadonlySet<string>
  onToggleFileCollapsed?: (fileKey: string) => void
  onOpenFile?: (path: string) => void
}

function normalizeDiffPath(path: string): string {
  return path.replace(/\\/g, '/').replace(/^(\/\/\?\/|\.\/*)/, '')
}

function fileMatchesFocus(file: DiffFile, focusPath?: string): boolean {
  if (!focusPath) return false
  const target = normalizeDiffPath(focusPath)
  if (!target) return false
  const candidates = [file.newPath, file.oldPath].filter(Boolean).map(normalizeDiffPath)
  return candidates.some(
    (candidate) =>
      candidate === target
      || candidate.endsWith(`/${target}`)
      || target.endsWith(`/${candidate}`),
  )
}

function diffFileKey(file: DiffFile, index: number): string {
  return `${file.oldPath}->${file.newPath}:${index}`
}

/** 行内容：有词级差异区间时中段加深色底。 */
function LineContent({ line, range }: { line: DiffLine; range?: [number, number] }) {
  if (!range) return <>{line.content || ' '}</>
  const [start, end] = range
  const mark = line.type === 'add' ? 'rounded-[2px] bg-emerald-500/25' : 'rounded-[2px] bg-red-500/25'
  return (
    <>
      {line.content.slice(0, start)}
      <span className={mark}>{line.content.slice(start, end)}</span>
      {line.content.slice(end) || ' '}
    </>
  )
}

interface SplitPairRow {
  left: { line: DiffLine; index: number } | null
  right: { line: DiffLine; index: number } | null
}

function buildSplitRows(lines: readonly DiffLine[]): SplitPairRow[] {
  const rows: SplitPairRow[] = []
  let i = 0
  while (i < lines.length) {
    const line = lines[i]!
    if (line.type === 'context') {
      rows.push({ left: { line, index: i }, right: { line, index: i } })
      i += 1
      continue
    }
    const dels: { line: DiffLine; index: number }[] = []
    while (i < lines.length && lines[i]!.type === 'del') {
      dels.push({ line: lines[i]!, index: i })
      i += 1
    }
    const adds: { line: DiffLine; index: number }[] = []
    while (i < lines.length && lines[i]!.type === 'add') {
      adds.push({ line: lines[i]!, index: i })
      i += 1
    }
    const maxLen = Math.max(dels.length, adds.length)
    for (let k = 0; k < maxLen; k += 1) {
      rows.push({ left: dels[k] ?? null, right: adds[k] ?? null })
    }
  }
  return rows
}

function DiffFileCard({
  file,
  fileKey,
  defaultOpen,
  controlledCollapsed,
  onToggleControlled,
  focused,
  focusNonce,
  layout,
  wordWrap,
  lang,
  onOpenFile,
}: {
  file: DiffFile
  fileKey: string
  defaultOpen: boolean
  controlledCollapsed?: boolean
  onToggleControlled?: (fileKey: string) => void
  focused?: boolean
  focusNonce?: number
  layout: DiffLayoutMode
  wordWrap: boolean
  lang: Lang
  onOpenFile?: (path: string) => void
}) {
  const t = i18n[lang]
  const [uncontrolledOpen, setUncontrolledOpen] = useState(defaultOpen || Boolean(focused))
  const [copied, setCopied] = useState(false)
  const cardRef = useRef<HTMLDivElement>(null)
  const { adds, dels } = useMemo(() => countDiffStats(file), [file])
  const hunkRanges = useMemo(() => file.hunks.map((hunk) => intralineRanges(hunk.lines)), [file])
  const primaryPath = file.isDeleted ? file.oldPath : (file.newPath || file.oldPath)
  const displayPath = file.isRenamed && file.oldPath && file.newPath && file.oldPath !== file.newPath
    ? `${file.oldPath} → ${file.newPath}`
    : primaryPath

  const isControlled = controlledCollapsed !== undefined && onToggleControlled !== undefined
  const open = isControlled ? !controlledCollapsed : uncontrolledOpen

  useEffect(() => {
    if (!isControlled) {
      setUncontrolledOpen(defaultOpen || Boolean(focused))
    }
  }, [defaultOpen, file, focused, isControlled])

  useEffect(() => {
    if (!focused) return
    if (isControlled && controlledCollapsed) {
      onToggleControlled(fileKey)
    } else if (!isControlled) {
      setUncontrolledOpen(true)
    }
    cardRef.current?.scrollIntoView?.({ block: 'start' })
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focused, focusNonce])

  const handleToggle = () => {
    if (isControlled) onToggleControlled(fileKey)
    else setUncontrolledOpen((prev) => !prev)
  }

  const handleCopyPath = async () => {
    if (!primaryPath) return
    const ok = await copyToClipboard(primaryPath)
    if (!ok) return
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1500)
  }

  const codeWrapClass = wordWrap ? 'whitespace-pre-wrap break-all' : 'whitespace-pre'

  return (
    <div
      ref={cardRef}
      className="overflow-hidden rounded-lg border border-neutral-200/80 bg-[var(--theme-surface)] dark:border-neutral-800"
      data-diff-file={file.newPath || file.oldPath}
    >
      <div className="group flex items-center gap-1 bg-neutral-100/70 px-2 py-1.5 dark:bg-neutral-800/50">
        <button
          type="button"
          aria-expanded={open}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left transition-colors hover:text-foreground"
          onClick={handleToggle}
        >
          {open ? (
            <ChevronDown size={13} strokeWidth={2} className="shrink-0 text-neutral-400" />
          ) : (
            <ChevronRight size={13} strokeWidth={2} className="shrink-0 text-neutral-400" />
          )}
          <FileIcon name={primaryPath} size={14} className="shrink-0" />
          <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-neutral-700 dark:text-neutral-200" title={displayPath}>
            {displayPath}
          </span>
        </button>

        <div className="flex shrink-0 items-center gap-1">
          {primaryPath && (
            <IconButton
              size="xs"
              variant="ghost"
              label={copied ? t.chatMessageCopied : t.dockCopyPath}
              className="opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
              onClick={() => void handleCopyPath()}
            >
              {copied ? <Check size={11} strokeWidth={2} /> : <Copy size={11} strokeWidth={1.85} />}
            </IconButton>
          )}
          {onOpenFile && !file.isDeleted && primaryPath && (
            <IconButton
              size="xs"
              variant="ghost"
              label={t.chatTurnOpenPreview}
              className="opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
              onClick={() => onOpenFile(primaryPath)}
            >
              <Eye size={11} strokeWidth={1.85} />
            </IconButton>
          )}
          {file.isNew && (
            <span className="shrink-0 rounded bg-emerald-500/15 px-1 text-[10px] text-success">
              {t.dockDiffNewFile}
            </span>
          )}
          {file.isDeleted && (
            <span className="shrink-0 rounded bg-red-500/15 px-1 text-[10px] text-danger">
              {t.dockDiffDeletedFile}
            </span>
          )}
          {file.isRenamed && !file.isNew && !file.isDeleted && (
            <span className="shrink-0 rounded bg-sky-500/15 px-1 text-[10px] text-sky-700 dark:text-sky-300">
              {t.dockDiffRenamedFile}
            </span>
          )}
          {file.isBinary && (
            <span className="shrink-0 rounded bg-neutral-500/15 px-1 text-[10px] text-neutral-500">
              {t.dockDiffBinary}
            </span>
          )}
          <span className="shrink-0 font-mono text-[10px] tabular-nums">
            {adds > 0 && <span className="text-success">+{adds}</span>}
            {adds > 0 && dels > 0 && ' '}
            {dels > 0 && <span className="text-danger">−{dels}</span>}
          </span>
        </div>
      </div>

      {open && !file.isBinary && (
        <div className={wordWrap ? 'overflow-x-hidden' : 'custom-scrollbar overflow-x-auto'}>
          {file.hunks.map((hunk, hunkIndex) => (
            <div key={hunkIndex}>
              {/^@@ -\d/.test(hunk.header) && hunkIndex > 0 && (
                <div className="bg-sky-500/10 px-2 py-0.5 font-mono text-[10px] text-sky-700 dark:text-sky-300">
                  {hunk.header}
                </div>
              )}

              {layout === 'split' ? (
                <div className={`font-mono text-[11px] leading-[1.6] ${wordWrap ? 'w-full' : 'w-max min-w-full'}`}>
                  {buildSplitRows(hunk.lines).map((pair, rowIndex) => {
                    const leftRange = pair.left ? hunkRanges[hunkIndex]?.get(pair.left.index) : undefined
                    const rightRange = pair.right ? hunkRanges[hunkIndex]?.get(pair.right.index) : undefined
                    return (
                      <div key={rowIndex} className="grid min-w-full grid-cols-2 divide-x divide-neutral-500/15">
                        <div
                          className={
                            pair.left?.line.type === 'del'
                              ? 'flex min-w-0 bg-red-500/10 text-red-900 dark:text-red-100'
                              : pair.left
                                ? 'flex min-w-0 text-neutral-600 dark:text-neutral-300'
                                : 'flex min-w-0 bg-neutral-500/[0.04]'
                          }
                        >
                          <span
                            className={`w-8 shrink-0 select-none border-r pr-1 text-right tabular-nums ${
                              pair.left?.line.type === 'del'
                                ? 'border-red-500/20 text-red-700/60 dark:text-red-300/50'
                                : 'border-neutral-500/15 text-neutral-400/80 dark:text-neutral-500/80'
                            }`}
                          >
                            {pair.left?.line.oldNo ?? ''}
                          </span>
                          <span className={`min-w-0 flex-1 pl-1.5 pr-2 ${codeWrapClass}`}>
                            {pair.left ? <LineContent line={pair.left.line} range={leftRange} /> : ' '}
                          </span>
                        </div>

                        <div
                          className={
                            pair.right?.line.type === 'add'
                              ? 'flex min-w-0 bg-emerald-500/10 text-emerald-900 dark:text-emerald-100'
                              : pair.right
                                ? 'flex min-w-0 text-neutral-600 dark:text-neutral-300'
                                : 'flex min-w-0 bg-neutral-500/[0.04]'
                          }
                        >
                          <span
                            className={`w-8 shrink-0 select-none border-r pr-1 text-right tabular-nums ${
                              pair.right?.line.type === 'add'
                                ? 'border-emerald-500/20 text-emerald-700/60 dark:text-emerald-300/50'
                                : 'border-neutral-500/15 text-neutral-400/80 dark:text-neutral-500/80'
                            }`}
                          >
                            {pair.right?.line.newNo ?? ''}
                          </span>
                          <span className={`min-w-0 flex-1 pl-1.5 pr-2 ${codeWrapClass}`}>
                            {pair.right ? <LineContent line={pair.right.line} range={rightRange} /> : ' '}
                          </span>
                        </div>
                      </div>
                    )
                  })}
                </div>
              ) : (
                <pre className={`font-mono text-[11px] leading-[1.6] ${wordWrap ? 'w-full' : 'w-max min-w-full'}`}>
                  {hunk.lines.map((line, lineIndex) => (
                    <div
                      key={lineIndex}
                      className={
                        line.type === 'add'
                          ? 'flex bg-emerald-500/10 text-emerald-900 dark:text-emerald-100'
                          : line.type === 'del'
                            ? 'flex bg-red-500/10 text-red-900 dark:text-red-100'
                            : 'flex text-neutral-600 dark:text-neutral-300'
                      }
                    >
                      <span
                        className={`w-8 shrink-0 select-none pr-1 text-right tabular-nums ${
                          line.type === 'del'
                            ? 'text-red-700/60 dark:text-red-300/50'
                            : 'text-neutral-400/80 dark:text-neutral-500/80'
                        }`}
                      >
                        {line.type === 'add' ? '' : (line.oldNo ?? '')}
                      </span>
                      <span
                        className={`w-8 shrink-0 select-none border-r pr-1.5 text-right tabular-nums ${
                          line.type === 'add'
                            ? 'border-emerald-500/20 text-emerald-700/60 dark:text-emerald-300/50'
                            : line.type === 'del'
                              ? 'border-red-500/20 text-red-700/60 dark:text-red-300/50'
                              : 'border-neutral-500/15 text-neutral-400/80 dark:text-neutral-500/80'
                        }`}
                      >
                        {line.type === 'del' ? '' : (line.newNo ?? '')}
                      </span>
                      <span className={`min-w-0 flex-1 pl-2 pr-2 ${codeWrapClass}`}>
                        <LineContent line={line} range={hunkRanges[hunkIndex]?.get(lineIndex)} />
                      </span>
                    </div>
                  ))}
                </pre>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

export function DiffView({
  patch,
  truncated = false,
  lang,
  emptyText,
  focusPath,
  focusNonce,
  layout = 'unified',
  wordWrap = false,
  collapsedKeys,
  onToggleFileCollapsed,
  onOpenFile,
}: DiffViewProps) {
  const t = i18n[lang]
  const files = useMemo(() => parseDiff(patch), [patch])
  const focusedIndex = useMemo(
    () => (focusPath ? files.findIndex((file) => fileMatchesFocus(file, focusPath)) : -1),
    [files, focusPath],
  )

  if (files.length === 0 && !truncated) {
    return emptyText ? (
      <div className="px-3 py-6 text-center text-[12px] text-neutral-400 dark:text-neutral-500">
        {emptyText}
      </div>
    ) : null
  }

  return (
    <div className="flex flex-col gap-2">
      {truncated && (
        <div className="rounded-md bg-amber-500/10 px-2 py-1.5 text-[11px] text-warning">
          {t.dockDiffTruncated}
        </div>
      )}
      {files.map((file, index) => {
        const key = diffFileKey(file, index)
        return (
          <DiffFileCard
            key={key}
            file={file}
            fileKey={key}
            lang={lang}
            layout={layout}
            wordWrap={wordWrap}
            defaultOpen={files.length <= 3}
            controlledCollapsed={collapsedKeys ? collapsedKeys.has(key) : undefined}
            onToggleControlled={onToggleFileCollapsed}
            focused={index === focusedIndex}
            focusNonce={focusNonce}
            onOpenFile={onOpenFile}
          />
        )
      })}
    </div>
  )
}

// ---------------------------------------------------------------------------
// Dock Turn / Patch Review Pane (with Turn Switcher, File Tree Jump & Controls)
// ---------------------------------------------------------------------------

function parsedFilesToTreeItems(files: readonly DiffFile[]): TurnChangedFileItem[] {
  return files.map((f) => {
    const path = (f.isDeleted ? f.oldPath : (f.newPath || f.oldPath)).replace(/\\/g, '/')
    const slash = path.lastIndexOf('/')
    const { adds, dels } = countDiffStats(f)
    return {
      path,
      oldPath: f.isRenamed ? f.oldPath : undefined,
      basename: slash >= 0 ? path.slice(slash + 1) : path,
      directory: slash >= 0 ? path.slice(0, slash) : '',
      status: f.isNew ? 'A' : f.isDeleted ? 'D' : f.isRenamed ? 'R' : 'M',
      additions: adds,
      deletions: dels,
      binary: f.isBinary,
    }
  })
}

function QuickJumpTreeRows({
  nodes,
  depth = 0,
  selectedPath,
  onSelectPath,
}: {
  nodes: readonly TurnChangesTreeNode[]
  depth?: number
  selectedPath?: string
  onSelectPath: (path: string) => void
}) {
  const [collapsedDirs, setCollapsedDirs] = useState<Record<string, boolean>>({})
  return (
    <>
      {nodes.map((node) => {
        const left = 8 + depth * 12
        if (node.kind === 'directory') {
          const isOpen = !collapsedDirs[node.path]
          return (
            <div key={`dir:${node.path}`}>
              <button
                type="button"
                style={{ paddingLeft: left }}
                onClick={() => setCollapsedDirs((prev) => ({ ...prev, [node.path]: !prev[node.path] }))}
                className="flex h-6 w-full items-center gap-1.5 rounded px-1.5 text-left text-[11px] text-neutral-600 hover:bg-neutral-500/8 dark:text-neutral-400"
              >
                <ChevronRight
                  size={12}
                  className={`shrink-0 text-neutral-400 transition-transform ${isOpen ? 'rotate-90' : ''}`}
                />
                <FolderIcon open={isOpen} size={13} className="shrink-0" />
                <span className="min-w-0 flex-1 truncate font-mono">{node.name}</span>
              </button>
              {isOpen && (
                <QuickJumpTreeRows
                  nodes={node.children}
                  depth={depth + 1}
                  selectedPath={selectedPath}
                  onSelectPath={onSelectPath}
                />
              )}
            </div>
          )
        }
        const active = selectedPath && normalizeDiffPath(selectedPath) === normalizeDiffPath(node.path)
        return (
          <button
            key={`file:${node.path}`}
            type="button"
            style={{ paddingLeft: left + 14 }}
            onClick={() => onSelectPath(node.path)}
            className={`flex h-6 w-full items-center gap-1.5 rounded pr-2 text-left text-[11px] transition-colors ${
              active
                ? 'bg-accent-soft font-medium text-foreground'
                : 'text-neutral-700 hover:bg-neutral-500/8 dark:text-neutral-300'
            }`}
          >
            <FileIcon name={node.path} size={13} className="shrink-0" />
            <span className="min-w-0 flex-1 truncate font-mono">{node.name}</span>
            <span className="shrink-0 font-mono text-[10px] tabular-nums">
              {node.file.additions > 0 && <span className="text-success">+{formatCompactDiffCount(node.file.additions)}</span>}
              {node.file.additions > 0 && node.file.deletions > 0 && ' '}
              {node.file.deletions > 0 && <span className="text-danger">-{formatCompactDiffCount(node.file.deletions)}</span>}
            </span>
          </button>
        )
      })}
    </>
  )
}

export function DiffReviewPane({
  title,
  patch: initialPatch,
  truncated: initialTruncated = false,
  focusPath: initialFocusPath,
  focusNonce: initialFocusNonce = 0,
  turnMessageId,
  conversationId,
  conversationMessages,
  lang,
  onOpenFile,
  onClose,
}: {
  title: string
  patch: string
  truncated?: boolean
  focusPath?: string
  focusNonce?: number
  turnMessageId?: string
  conversationId?: string | null
  conversationMessages?: readonly ChatMessage[]
  lang: Lang
  onOpenFile?: (path: string) => void
  onClose: () => void
}) {
  const t = i18n[lang]
  const [layout, setLayout] = useState<DiffLayoutMode>('unified')
  const [wordWrap, setWordWrap] = useState(false)
  const [treeOpen, setTreeOpen] = useState(false)
  const [turnMenuOpen, setTurnMenuOpen] = useState(false)
  usePopoverMenu(turnMenuOpen, () => setTurnMenuOpen(false))

  const [activeState, setActiveState] = useState<{
    messageId?: string
    patch: string
    truncated: boolean
    focusPath?: string
    focusNonce: number
  }>({
    messageId: turnMessageId,
    patch: initialPatch,
    truncated: initialTruncated,
    focusPath: initialFocusPath,
    focusNonce: initialFocusNonce,
  })

  useEffect(() => {
    setActiveState({
      messageId: turnMessageId,
      patch: initialPatch,
      truncated: initialTruncated,
      focusPath: initialFocusPath,
      focusNonce: initialFocusNonce,
    })
  }, [turnMessageId, initialPatch, initialTruncated, initialFocusPath, initialFocusNonce])

  const turnItems = useMemo(
    () => (turnMessageId ? collectConversationTurnChanges(conversationMessages) : []),
    [turnMessageId, conversationMessages],
  )
  const orderedTurns = useMemo(() => [...turnItems].reverse(), [turnItems])
  const latestTurn = orderedTurns[0]
  const selectedTurn = useMemo(
    () => orderedTurns.find((item) => item.messageId === activeState.messageId),
    [orderedTurns, activeState.messageId],
  )

  const parsedFiles = useMemo(() => parseDiff(activeState.patch), [activeState.patch])
  const fileKeys = useMemo(
    () => parsedFiles.map((file, index) => diffFileKey(file, index)),
    [parsedFiles],
  )
  const totalStats = useMemo(() => {
    let adds = 0
    let dels = 0
    for (const file of parsedFiles) {
      const s = countDiffStats(file)
      adds += s.adds
      dels += s.dels
    }
    return { adds, dels }
  }, [parsedFiles])

  const [collapsedByScope, setCollapsedByScope] = useState<{
    scope: string
    keys: Set<string>
  }>({ scope: '', keys: new Set() })

  const collapseScope = `${activeState.messageId ?? title}:${fileKeys.join('|')}`
  const defaultCollapsed = useMemo(
    () => {
      if (parsedFiles.length <= 3) return new Set<string>()
      const set = new Set(fileKeys)
      if (activeState.focusPath) {
        const focusIdx = parsedFiles.findIndex((f) => fileMatchesFocus(f, activeState.focusPath))
        if (focusIdx >= 0) set.delete(fileKeys[focusIdx]!)
      }
      return set
    },
    [parsedFiles, fileKeys, activeState.focusPath],
  )
  const collapsedKeys = collapsedByScope.scope === collapseScope ? collapsedByScope.keys : defaultCollapsed
  const allCollapsed = fileKeys.length > 0 && fileKeys.every((k) => collapsedKeys.has(k))

  const toggleFileCollapsed = (key: string) => {
    setCollapsedByScope((prev) => {
      const next = new Set(prev.scope === collapseScope ? prev.keys : defaultCollapsed)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return { scope: collapseScope, keys: next }
    })
  }

  const toggleAllFiles = () => {
    setCollapsedByScope({
      scope: collapseScope,
      keys: allCollapsed ? new Set() : new Set(fileKeys),
    })
  }

  const jumpTreeNodes = useMemo(
    () => buildTurnChangesTree(parsedFilesToTreeItems(parsedFiles)),
    [parsedFiles],
  )

  const handleSelectTurn = async (item: ConversationTurnChangesItem) => {
    setTurnMenuOpen(false)
    if (item.messageId === activeState.messageId) return
    try {
      const patch = await loadTurnChangesPatch(conversationId, item.changes)
      setActiveState((prev) => ({
        messageId: item.messageId,
        patch,
        truncated: item.changes.truncated,
        focusPath: item.changes.files[0]?.path,
        focusNonce: prev.focusNonce + 1,
      }))
    } catch (error) {
      notifyError(`${t.chatTurnDiffLoadFailed}${String(error)}`)
    }
  }

  const turnLabel = (item: ConversationTurnChangesItem): string => {
    if (latestTurn && item.messageId === latestTurn.messageId) {
      return t.dockDiffLatestTurn
    }
    return t.dockDiffTurnN.replace('{n}', String(item.turnIndex))
  }

  return (
    <div className="absolute inset-0 z-10 flex flex-col bg-[var(--theme-surface-soft)]">
      {/* Header Toolbar */}
      <div className="flex shrink-0 items-center justify-between gap-1.5 border-b border-neutral-200/70 px-2 py-1.5 dark:border-neutral-800">
        <div className="relative flex min-w-0 flex-1 items-center gap-1.5">
          {selectedTurn && orderedTurns.length > 0 ? (
            <div className="relative min-w-0" data-popover-menu>
              <button
                type="button"
                aria-expanded={turnMenuOpen}
                onClick={() => setTurnMenuOpen((prev) => !prev)}
                className="flex max-w-full items-center gap-1 rounded-md bg-neutral-500/10 px-2 py-1 text-[12px] font-medium text-foreground transition-colors hover:bg-neutral-500/15"
              >
                <span className="truncate">{turnLabel(selectedTurn)}</span>
                <ChevronDown size={12} className="shrink-0 opacity-70" />
              </button>
              {turnMenuOpen && (
                <div className="custom-scrollbar absolute left-0 top-full z-30 mt-1 max-h-64 w-56 overflow-y-auto rounded-lg border border-neutral-200/80 bg-[var(--theme-surface)] p-1 shadow-lg dark:border-neutral-700">
                  {orderedTurns.map((item) => {
                    const isCurrent = item.messageId === selectedTurn.messageId
                    return (
                      <button
                        key={item.messageId}
                        type="button"
                        onClick={() => void handleSelectTurn(item)}
                        className={`flex w-full items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left text-[12px] transition-colors ${
                          isCurrent
                            ? 'bg-accent-soft font-medium text-foreground'
                            : 'text-neutral-700 hover:bg-neutral-500/8 dark:text-neutral-200'
                        }`}
                      >
                        <span className="truncate">{turnLabel(item)}</span>
                        <span className="shrink-0 font-mono text-[11px] tabular-nums">
                          <span className="text-neutral-400 mr-1.5">{item.changes.totalFiles}f</span>
                          {item.changes.additions > 0 && (
                            <span className="text-success">+{formatCompactDiffCount(item.changes.additions)}</span>
                          )}
                          {item.changes.additions > 0 && item.changes.deletions > 0 && ' '}
                          {item.changes.deletions > 0 && (
                            <span className="text-danger">-{formatCompactDiffCount(item.changes.deletions)}</span>
                          )}
                        </span>
                      </button>
                    )
                  })}
                </div>
              )}
            </div>
          ) : (
            <span className="min-w-0 truncate px-1 text-[12px] font-medium text-neutral-800 dark:text-neutral-100">
              {title}
            </span>
          )}

          {(totalStats.adds > 0 || totalStats.dels > 0) && (
            <span className="shrink-0 font-mono text-[11px] tabular-nums">
              {totalStats.adds > 0 && <span className="text-success">+{formatCompactDiffCount(totalStats.adds)}</span>}
              {totalStats.adds > 0 && totalStats.dels > 0 && ' '}
              {totalStats.dels > 0 && <span className="text-danger">-{formatCompactDiffCount(totalStats.dels)}</span>}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {parsedFiles.length > 1 && (
            <IconButton
              size="sm"
              variant="ghost"
              label={t.dockDiffFileTree}
              className={treeOpen ? 'bg-neutral-500/12 text-foreground' : ''}
              onClick={() => setTreeOpen((prev) => !prev)}
            >
              <FolderTree size={13} strokeWidth={1.8} />
            </IconButton>
          )}
          {parsedFiles.length > 0 && (
            <IconButton
              size="sm"
              variant="ghost"
              label={allCollapsed ? t.dockDiffExpandAll : t.dockDiffCollapseAll}
              onClick={toggleAllFiles}
            >
              {allCollapsed ? <ChevronsUpDown size={13} strokeWidth={1.8} /> : <ChevronsDownUp size={13} strokeWidth={1.8} />}
            </IconButton>
          )}
          <IconButton
            size="sm"
            variant="ghost"
            label={layout === 'unified' ? t.dockDiffSplitView : t.dockDiffUnifiedView}
            className={layout === 'split' ? 'bg-neutral-500/12 text-foreground' : ''}
            onClick={() => setLayout((prev) => (prev === 'unified' ? 'split' : 'unified'))}
          >
            {layout === 'split' ? <Columns2 size={13} strokeWidth={1.8} /> : <Rows3 size={13} strokeWidth={1.8} />}
          </IconButton>
          <IconButton
            size="sm"
            variant="ghost"
            label={t.dockDiffWordWrap}
            className={wordWrap ? 'bg-neutral-500/12 text-foreground' : ''}
            onClick={() => setWordWrap((prev) => !prev)}
          >
            <WrapText size={13} strokeWidth={1.8} />
          </IconButton>
          <IconButton label={t.dockViewerClose} size="sm" variant="ghost" onClick={onClose}>
            <X size={13} />
          </IconButton>
        </div>
      </div>

      {/* Optional Collapsible Changed Files Quick-Jump Tree */}
      {treeOpen && parsedFiles.length > 1 && (
        <div className="custom-scrollbar max-h-44 shrink-0 overflow-y-auto border-b border-neutral-200/70 bg-[var(--theme-surface)] px-1.5 py-1 dark:border-neutral-800">
          <QuickJumpTreeRows
            nodes={jumpTreeNodes}
            selectedPath={activeState.focusPath}
            onSelectPath={(path) =>
              setActiveState((prev) => ({
                ...prev,
                focusPath: path,
                focusNonce: prev.focusNonce + 1,
              }))
            }
          />
        </div>
      )}

      {/* Diff Content */}
      <div className="custom-scrollbar min-h-0 flex-1 overflow-auto p-2">
        <DiffView
          patch={activeState.patch}
          truncated={activeState.truncated}
          focusPath={activeState.focusPath}
          focusNonce={activeState.focusNonce}
          layout={layout}
          wordWrap={wordWrap}
          collapsedKeys={collapsedKeys}
          onToggleFileCollapsed={toggleFileCollapsed}
          onOpenFile={onOpenFile}
          emptyText={t.dockDiffEmpty}
          lang={lang}
        />
      </div>
    </div>
  )
}
