import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type DragEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
} from 'react'
import {
  AlertTriangle,
  ChevronRight,
  Folder,
  FolderGit2,
  GitBranch,
  House,
  ListFilter,
  MoreHorizontal,
  Pin,
  PinOff,
  Plus,
  Settings2,
} from 'lucide-react'
import type {
  CreateBoardWorkspaceInput,
  CreateBoardWorkspaceResult,
  WorkspaceBoardConfigPatch,
  WorkspaceBoardConversation,
  WorkspaceBoardEntry,
  WorkspaceBoardItemPatch,
  WorkspaceBoardSnapshot,
} from '../../api/workspaceBoardContracts'
import { AgentIcon } from '../../components/AgentIcon'
import { notifyError } from '../../components/appNoticeStore'
import { Button, IconButton } from '../../components/Button'
import { useLang, useT } from '../../components/i18n'
import { SearchInput, Select } from '../../settings/public/controls'
import { copyToClipboard } from '../../utils/clipboard'
import { dockApi } from '../dock/api'
import type { RunInteractionSnapshot } from '../runInteractionInbox'
import type { ChatProject } from '../types'
import {
  BoardFilterPopover,
  BoardSettingsPopover,
  CreateWorkspaceDialog,
  EditWorkspaceDialog,
  StatusGlyph,
  WorkspaceCardContextMenu,
  type CardMenuAction,
} from './WorkspaceBoardOverlays'
import {
  clampBoardColumnWidth,
  computeDropUpdates,
  conversationAgentPresentation,
  formatBoardRelativeTime,
  projectBoardLanes,
  resolveDefaultStatusId,
  resolveStatusLabel,
  shortenHomePath,
  WORKSPACE_BOARD_COLUMN_WIDTH_MAX,
  WORKSPACE_BOARD_COLUMN_WIDTH_MIN,
  WORKSPACE_BOARD_COLUMN_WIDTH_STEP,
  workspacePrimaryTitle,
} from './workspaceBoardModel'
import './workspaceBoard.css'

const DRAG_TYPE = 'application/x-kivio-board-workspace'
const PREVIEW_LIMIT = 3

type DropTargetState =
  | { kind: 'pin' }
  | { kind: 'lane'; statusId: string; dropIndex: number; explicitSlot: boolean }
  | null

function WorkspaceChats({
  conversations,
  activeConversationIds,
  waitingConversations,
  expanded,
  onExpandedChange,
  onOpenConversation,
}: {
  conversations: readonly WorkspaceBoardConversation[]
  activeConversationIds: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  expanded: boolean
  onExpandedChange: (open: boolean) => void
  onOpenConversation: (id: string) => void
}) {
  const t = useT()
  const lang = useLang()

  if (!conversations.length) return null

  const remaining = conversations.length - PREVIEW_LIMIT
  const visible = expanded ? conversations : conversations.slice(0, PREVIEW_LIMIT)
  const waitingBelow = !expanded && Boolean(waitingConversations?.size)
    && conversations.some((item, index) => index >= PREVIEW_LIMIT && waitingConversations?.has(item.id))
  const activeBelow = !expanded && !waitingBelow && activeConversationIds.size > 0
    && conversations.some((item, index) => index >= PREVIEW_LIMIT && activeConversationIds.has(item.id))

  return (
    <div className="kv-workspace-chats" onClick={e => e.stopPropagation()}>
      {visible.map(conversation => {
        const active = activeConversationIds.has(conversation.id)
        const waiting = Boolean(waitingConversations?.has(conversation.id))
        const title = conversation.title || t.chatLibUntitled
        const { agentIconId, modelLabel } = conversationAgentPresentation(conversation)
        const age = formatBoardRelativeTime(conversation.updatedAt, lang)
        return (
          <button
            key={conversation.id}
            type="button"
            className="kv-workspace-chat"
            data-running={active || undefined}
            data-waiting={waiting || undefined}
            onClick={() => onOpenConversation(conversation.id)}
          >
            <span className="kv-workspace-chat-lead">
              {(waiting || active) && (
                <span className="kv-workspace-chat-dot" data-waiting={waiting || undefined}
                  title={waiting ? t.chatAskWaiting : t.chatSchedulesRunning} />
              )}
              <AgentIcon id={agentIconId} size={13} />
            </span>
            <span className="kv-workspace-chat-title kv-workspace-truncate" title={title}>{title}</span>
            {modelLabel && (
              <span className="kv-workspace-chat-model kv-workspace-truncate" title={modelLabel}>
                {modelLabel}
              </span>
            )}
            {age && <span className="kv-workspace-chat-age">{age}</span>}
          </button>
        )
      })}
      {remaining > 0 && (
        <button
          type="button"
          className="kv-workspace-more-btn"
          aria-expanded={expanded}
          onClick={() => onExpandedChange(!expanded)}
        >
          <ChevronRight size={12} className="kv-workspace-more-chevron" data-open={expanded || undefined} />
          <span>
            {expanded
              ? t.chatWorkspaceBoardCollapseConversations
              : t.chatWorkspaceBoardMoreConversations.replace('{n}', String(remaining))}
          </span>
          {(waitingBelow || activeBelow) && (
            <span className="kv-workspace-activity" data-waiting={waitingBelow || undefined}>
              {waitingBelow ? t.chatAskWaiting : t.chatSchedulesRunning}
            </span>
          )}
        </button>
      )}
    </div>
  )
}

export function WorkspaceBoard({
  snapshot,
  availableEditors,
  activeConversationIds,
  waitingConversations,
  loading,
  onOpenConversation,
  onNewProjectChat,
  onUpdateConfig,
  onUpdateItems,
  onCreateWorkspace,
}: {
  snapshot: WorkspaceBoardSnapshot
  availableEditors: readonly string[]
  activeConversationIds: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  loading: boolean
  onOpenConversation: (id: string) => void
  onNewProjectChat: (project: ChatProject) => void
  onUpdateConfig: (patch: WorkspaceBoardConfigPatch) => void | Promise<void>
  onUpdateItems: (updates: WorkspaceBoardItemPatch[]) => void | Promise<void>
  onCreateWorkspace: (input: CreateBoardWorkspaceInput) => Promise<CreateBoardWorkspaceResult | null>
}) {
  const t = useT()
  const { config, projects, workspaces } = snapshot

  const [query, setQuery] = useState('')
  const [projectId, setProjectId] = useState('')
  const [pinnedOnly, setPinnedOnly] = useState(false)
  const [expandedWorkspaces, setExpandedWorkspaces] = useState<ReadonlySet<string>>(() => new Set())
  const [draggingId, setDraggingId] = useState<string | null>(null)
  const [dropTarget, setDropTarget] = useState<DropTargetState>(null)

  const [filterMenuAnchor, setFilterMenuAnchor] = useState<{ left: number; top: number } | null>(null)
  const [settingsMenuAnchor, setSettingsMenuAnchor] = useState<{ left: number; top: number } | null>(null)
  const [cardMenu, setCardMenu] = useState<{ workspaceId: string; anchor: { left: number; top: number } } | null>(null)
  const [editingWorkspace, setEditingWorkspace] = useState<WorkspaceBoardEntry | null>(null)
  const [creatingInStatus, setCreatingInStatus] = useState<string | null>(null)

  const [draftColWidth, setDraftColWidth] = useState(() => clampBoardColumnWidth(config.columnWidth))
  const [isResizingCol, setIsResizingCol] = useState(false)
  const resizingRef = useRef(false)
  const resizeStartXRef = useRef(0)
  const resizeStartWidthRef = useRef(draftColWidth)
  const lanesScrollerRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!resizingRef.current) {
      setDraftColWidth(clampBoardColumnWidth(config.columnWidth))
    }
  }, [config.columnWidth])

  useEffect(() => {
    if (!isResizingCol) return
    const onMove = (event: PointerEvent) => {
      if (!resizingRef.current) return
      const next = clampBoardColumnWidth(resizeStartWidthRef.current + event.clientX - resizeStartXRef.current)
      setDraftColWidth(next)
    }
    const onStop = () => {
      if (!resizingRef.current) return
      resizingRef.current = false
      setIsResizingCol(false)
      document.body.style.cursor = ''
      document.body.style.userSelect = ''
    }
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onStop)
    window.addEventListener('pointercancel', onStop)
    return () => {
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onStop)
      window.removeEventListener('pointercancel', onStop)
      document.body.style.cursor = ''
      document.body.style.userSelect = ''
    }
  }, [isResizingCol])

  const commitResizedWidth = useCallback((width: number) => {
    const clamped = clampBoardColumnWidth(width)
    if (clamped !== config.columnWidth) {
      void onUpdateConfig({ columnWidth: clamped })
    }
  }, [config.columnWidth, onUpdateConfig])

  useEffect(() => {
    if (!isResizingCol && draftColWidth !== config.columnWidth) {
      commitResizedWidth(draftColWidth)
    }
  }, [commitResizedWidth, config.columnWidth, draftColWidth, isResizingCol])

  // Shift + 滚轮横向滚动看板列（与 Orca 行为一致）
  useEffect(() => {
    const scroller = lanesScrollerRef.current
    if (!scroller) return
    const onWheel = (event: WheelEvent) => {
      if (!event.shiftKey || Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return
      if (scroller.scrollWidth <= scroller.clientWidth) return
      event.preventDefault()
      scroller.scrollLeft += event.deltaY
    }
    scroller.addEventListener('wheel', onWheel, { passive: false })
    return () => scroller.removeEventListener('wheel', onWheel)
  }, [])

  const projectMap = useMemo(() => new Map(projects.map(p => [p.id, p])), [projects])
  const selectedProject = projectMap.has(projectId) ? projectId : ''

  const rootGitByProjectId = useMemo(() => {
    const map = new Map<string, boolean>()
    for (const ws of workspaces) {
      if (ws.isRoot || ws.isGitRepo) {
        map.set(ws.projectId, Boolean(map.get(ws.projectId) || ws.isGitRepo))
      }
    }
    return map
  }, [workspaces])

  const projection = useMemo(() => projectBoardLanes({
    workspaces,
    config,
    query,
    projectId: selectedProject,
    pinnedOnly,
  }), [config, pinnedOnly, query, selectedProject, workspaces])

  const unfilteredProjection = useMemo(() => projectBoardLanes({
    workspaces,
    config,
    query: '',
    projectId: '',
    pinnedOnly: false,
  }), [config, workspaces])

  const workspaceById = useMemo(
    () => new Map(workspaces.map(ws => [ws.id, ws])),
    [workspaces],
  )

  const draggingWorkspace = draggingId ? workspaceById.get(draggingId) ?? null : null
  const activeMenuWorkspace = cardMenu ? workspaceById.get(cardMenu.workspaceId) ?? null : null

  const activeFilterCount = Number(pinnedOnly)
    + Number(config.hideEmptyWorkspaces)
    + Number(config.showArchived)
    + Number(config.sortBy !== 'recent')

  function setWorkspaceExpanded(id: string, expanded: boolean) {
    setExpandedWorkspaces(prev => {
      if (prev.has(id) === expanded) return prev
      const next = new Set(prev)
      if (expanded) next.add(id)
      else next.delete(id)
      return next
    })
  }

  function endDrag() {
    setDraggingId(null)
    setDropTarget(null)
  }

  function startColumnResize(event: ReactPointerEvent<HTMLElement>) {
    if (event.button !== 0) return
    event.preventDefault()
    event.stopPropagation()
    resizingRef.current = true
    resizeStartXRef.current = event.clientX
    resizeStartWidthRef.current = draftColWidth
    setIsResizingCol(true)
    document.body.style.cursor = 'col-resize'
    document.body.style.userSelect = 'none'
  }

  function handleColumnResizeKeyDown(event: ReactKeyboardEvent<HTMLElement>) {
    if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return
    event.preventDefault()
    event.stopPropagation()
    const delta = (event.key === 'ArrowRight' ? 1 : -1) * WORKSPACE_BOARD_COLUMN_WIDTH_STEP * (event.shiftKey ? 2 : 1)
    const next = clampBoardColumnWidth(draftColWidth + delta)
    setDraftColWidth(next)
    commitResizedWidth(next)
  }

  function resolveLaneDropSlot(laneEl: HTMLElement, clientY: number, itemCount: number): {
    dropIndex: number
    explicitSlot: boolean
  } {
    const cards = Array.from(laneEl.querySelectorAll<HTMLElement>('[data-workspace-card-index]'))
    if (!cards.length) {
      return { dropIndex: 0, explicitSlot: false }
    }
    for (let idx = 0; idx < cards.length; idx++) {
      const rect = cards[idx].getBoundingClientRect()
      if (clientY < (rect.top + rect.bottom) / 2) {
        return { dropIndex: idx, explicitSlot: true }
      }
    }
    const lastRect = cards[cards.length - 1].getBoundingClientRect()
    return {
      dropIndex: itemCount,
      explicitSlot: clientY <= lastRect.bottom + 24,
    }
  }

  function handleDropOnPin(event: DragEvent<HTMLElement>) {
    if (!event.dataTransfer.types.includes(DRAG_TYPE)) return
    event.preventDefault()
    const id = event.dataTransfer.getData(DRAG_TYPE) || draggingId
    const ws = id ? workspaceById.get(id) : undefined
    if (ws) {
      void onUpdateItems([{ id: ws.id, pinned: !ws.pinned }])
    }
    endDrag()
  }

  function handleDropOnLane(event: DragEvent<HTMLElement>, statusId: string, renderedItems: readonly WorkspaceBoardEntry[]) {
    if (!event.dataTransfer.types.includes(DRAG_TYPE)) return
    event.preventDefault()
    const id = event.dataTransfer.getData(DRAG_TYPE) || draggingId
    const dragged = id ? workspaceById.get(id) : undefined
    if (!dragged) {
      endDrag()
      return
    }
    const { dropIndex, explicitSlot } = resolveLaneDropSlot(event.currentTarget, event.clientY, renderedItems.length)
    const fullLane = unfilteredProjection.lanes.find(l => l.status.id === statusId)?.items ?? renderedItems

    let fullDropIndex = fullLane.length
    if (dropIndex < renderedItems.length) {
      const anchorId = renderedItems[dropIndex]?.id
      const idxInFull = anchorId ? fullLane.findIndex(item => item.id === anchorId) : -1
      if (idxInFull !== -1) fullDropIndex = idxInFull
    }

    const { patches, switchToManual } = computeDropUpdates({
      fullLaneItems: fullLane,
      draggedWorkspace: dragged,
      targetStatus: statusId,
      dropIndex: fullDropIndex,
      sortBy: config.sortBy,
      explicitSlot,
    })

    if (patches.length > 0) {
      void onUpdateItems(patches)
    }
    if (switchToManual) {
      void onUpdateConfig({ sortBy: 'manual' })
    }
    endDrag()
  }

  function startNewChatInWorkspace(workspace: WorkspaceBoardEntry) {
    if (workspace.isRoot) {
      const proj = projectMap.get(workspace.projectId)
      if (proj) {
        onNewProjectChat(proj as ChatProject)
        return
      }
    }
    void onCreateWorkspace({
      projectId: workspace.projectId,
      mode: workspace.isRoot ? 'root' : 'existing_worktree',
      worktreePath: workspace.isRoot ? undefined : workspace.path,
      branchName: workspace.branch ?? undefined,
      status: workspace.status,
      openChat: true,
    })
  }

  function handleCardMenuAction(workspace: WorkspaceBoardEntry, action: CardMenuAction) {
    switch (action.type) {
      case 'new_chat':
        startNewChatInWorkspace(workspace)
        return
      case 'new_worktree':
        setProjectId(prev => prev)
        setCreatingInStatus(workspace.status)
        return
      case 'status':
        if (workspace.status !== action.statusId) {
          void onUpdateItems([{ id: workspace.id, status: action.statusId }])
        }
        return
      case 'toggle_pin':
        void onUpdateItems([{ id: workspace.id, pinned: !workspace.pinned }])
        return
      case 'edit_details':
        setEditingWorkspace(workspace)
        return
      case 'open_folder':
        void dockApi.fsOpenPath(workspace.path, '', 'open').catch((err: unknown) => notifyError(String(err)))
        return
      case 'open_editor':
        void dockApi.openInEditor(workspace.path, action.editor).catch(err => notifyError(String(err)))
        return
      case 'copy_path':
        void copyToClipboard(workspace.path)
        return
      case 'copy_branch':
        if (workspace.branch) void copyToClipboard(workspace.branch)
        return
      case 'toggle_archive':
        void onUpdateItems([{ id: workspace.id, archived: !workspace.archived }])
        return
    }
  }

  function openElementAnchor(event: ReactMouseEvent<HTMLElement>) {
    const rect = event.currentTarget.getBoundingClientRect()
    return { left: rect.left, top: rect.bottom + 6 }
  }

  function renderCard(workspace: WorkspaceBoardEntry, indexInLane: number) {
    const title = workspacePrimaryTitle(workspace)
    const shortPath = shortenHomePath(workspace.path)
    const hasCustomAlias = Boolean(workspace.displayName?.trim())
    const showBranchPill = Boolean(workspace.branch && (workspace.isRoot || hasCustomAlias))
    const menuOpen = cardMenu?.workspaceId === workspace.id

    const anyChatRunning = workspace.conversations.some(c => activeConversationIds.has(c.id))
    const anyChatWaiting = Boolean(
      waitingConversations?.size && workspace.conversations.some(c => waitingConversations.has(c.id)),
    )

    return (
      <article
        key={workspace.id}
        aria-label={title}
        className="kv-workspace-card"
        data-workspace-card-index={indexInLane}
        data-dragging={draggingId === workspace.id || undefined}
        data-pinned={workspace.pinned || undefined}
        data-archived={workspace.archived || undefined}
        data-menu-open={menuOpen || undefined}
        draggable
        onDragStart={event => {
          event.dataTransfer.setData(DRAG_TYPE, workspace.id)
          event.dataTransfer.effectAllowed = 'move'
          setDraggingId(workspace.id)
        }}
        onDragEnd={endDrag}
        onContextMenu={event => {
          const target = event.target as HTMLElement | null
          if (target?.closest('input, textarea')) return
          event.preventDefault()
          setCardMenu({
            workspaceId: workspace.id,
            anchor: { left: event.clientX, top: event.clientY },
          })
        }}
      >
        <div className="kv-workspace-card-top">
          <span
            className="kv-workspace-card-mark"
            style={workspace.projectColor ? { '--project-dot': workspace.projectColor } as CSSProperties : undefined}
            data-has-color={Boolean(workspace.projectColor) || undefined}
            aria-hidden="true"
          >
            {workspace.isRoot
              ? (workspace.isGitRepo ? <FolderGit2 size={14} strokeWidth={1.75} /> : <Folder size={14} strokeWidth={1.75} />)
              : <GitBranch size={14} strokeWidth={1.75} />}
          </span>

          <div className="kv-workspace-card-title-row">
            <h4 className="kv-workspace-card-title kv-workspace-truncate" title={title}>{title}</h4>
            {workspace.isRoot && (
              <span className="kv-workspace-badge" title={t.chatWorkspaceBoardPrimaryHint}>
                <House size={10} aria-hidden="true" />
                {t.chatWorkspaceBoardPrimary}
              </span>
            )}
            {workspace.archived && (
              <span className="kv-workspace-badge" data-tone="muted">
                {t.chatWorkspaceBoardArchived}
              </span>
            )}
            {!workspace.existsOnDisk && (
              <span className="kv-workspace-badge" data-tone="warning" title={workspace.path}>
                <AlertTriangle size={10} aria-hidden="true" />
                {t.chatWorkspaceBoardMissingDir}
              </span>
            )}
            {!workspace.conversations.length && (anyChatWaiting || anyChatRunning) && (
              <span className="kv-workspace-chat-dot" data-waiting={anyChatWaiting || undefined} />
            )}
          </div>

          <div className="kv-workspace-card-actions" onClick={e => e.stopPropagation()}>
            <div className="kv-workspace-pin-slot" data-pinned={workspace.pinned || undefined}>
              <IconButton
                size="xs"
                variant="ghost"
                label={workspace.pinned ? t.chatWorkspaceBoardUnpin : t.chatWorkspaceBoardPin}
                onClick={() => void onUpdateItems([{ id: workspace.id, pinned: !workspace.pinned }])}
              >
                <Pin size={12.5} fill={workspace.pinned ? 'currentColor' : 'none'} aria-hidden="true" />
              </IconButton>
            </div>
            <div className="kv-workspace-hover-actions">
              {workspace.existsOnDisk && (
                <IconButton
                  size="xs"
                  variant="ghost"
                  label={t.chatWorkspaceBoardNewChatHere}
                  onClick={() => startNewChatInWorkspace(workspace)}
                >
                  <Plus size={13.5} aria-hidden="true" />
                </IconButton>
              )}
              <IconButton
                size="xs"
                variant="ghost"
                label={t.chatWorkspaceBoardMoreActions}
                onClick={event => setCardMenu({
                  workspaceId: workspace.id,
                  anchor: openElementAnchor(event),
                })}
              >
                <MoreHorizontal size={13.5} aria-hidden="true" />
              </IconButton>
            </div>
          </div>
        </div>

        <div className="kv-workspace-card-meta">
          {!workspace.isRoot && (
            <span className="kv-workspace-meta-project kv-workspace-truncate" title={workspace.projectName}>
              {workspace.projectColor && (
                <span className="kv-workspace-project-dot" style={{ background: workspace.projectColor }} />
              )}
              {workspace.projectName}
            </span>
          )}
          {showBranchPill && (
            <span className="kv-workspace-meta-branch kv-workspace-truncate" title={workspace.branch ?? undefined}>
              <GitBranch size={11} aria-hidden="true" />
              {workspace.branch}
            </span>
          )}
          {workspace.detached && (
            <span className="kv-workspace-meta-branch" title={workspace.headSha ?? undefined}>
              {t.chatWorkspaceBoardDetached}{workspace.headSha ? ` · ${workspace.headSha}` : ''}
            </span>
          )}
          {workspace.isRoot && (
            <span className="kv-workspace-meta-path kv-workspace-truncate" title={workspace.path}>
              {shortPath}
            </span>
          )}
          {workspace.conflictedFiles > 0 ? (
            <span className="kv-workspace-git-pill" data-tone="danger">
              {t.chatWorkspaceBoardConflicted.replace('{n}', String(workspace.conflictedFiles))}
            </span>
          ) : workspace.changedFiles > 0 ? (
            <span className="kv-workspace-git-pill" data-tone="warning">
              {t.chatWorkspaceBoardDirtyFiles.replace('{n}', String(workspace.changedFiles))}
            </span>
          ) : null}
          {(workspace.ahead > 0 || workspace.behind > 0) && (
            <span className="kv-workspace-git-sync">
              {workspace.ahead > 0 && `↑${workspace.ahead}`}
              {workspace.ahead > 0 && workspace.behind > 0 && ' '}
              {workspace.behind > 0 && `↓${workspace.behind}`}
            </span>
          )}
        </div>

        {workspace.comment && (
          <p className="kv-workspace-card-note" title={workspace.comment}>{workspace.comment}</p>
        )}

        <WorkspaceChats
          conversations={workspace.conversations}
          activeConversationIds={activeConversationIds}
          waitingConversations={waitingConversations}
          expanded={expandedWorkspaces.has(workspace.id)}
          onExpandedChange={expanded => setWorkspaceExpanded(workspace.id, expanded)}
          onOpenConversation={onOpenConversation}
        />
      </article>
    )
  }

  const boardStyle = { '--board-col-width': `${draftColWidth}px` } as CSSProperties
  const hasAnyProjects = projects.length > 0 || workspaces.length > 0

  return (
    <div className="kv-workspace-board" style={boardStyle} aria-busy={loading && !hasAnyProjects}>
      <div className="kv-workspace-toolbar">
        <div className="kv-workspace-toolbar-left">
          <div className="kv-workspace-search">
            <SearchInput
              aria-label={t.chatWorkspaceBoardSearch}
              placeholder={t.chatWorkspaceBoardSearch}
              clearLabel={t.chatSchedulesClearSearch}
              value={query}
              onChange={setQuery}
            />
            {projection.isFilteringByQuery && (
              <span className="kv-workspace-search-count" aria-live="polite">
                {projection.matchingCount} / {projection.totalVisibleCount}
              </span>
            )}
          </div>

          <div className="kv-workspace-project-filter">
            <Select
              value={selectedProject}
              ariaLabel={t.chatSchedulesFilterProject}
              onChange={setProjectId}
              size="sm"
              triggerIcon={<Folder size={14} />}
              triggerLabel={projectMap.get(selectedProject)?.name ?? t.chatWorkspaceBoardAllProjects}
              options={[
                { value: '', label: t.chatWorkspaceBoardAllProjects },
                ...projects.map(p => ({ value: p.id, label: p.name })),
              ]}
            />
          </div>

          {projection.pinnedCount > 0 && (
            <button
              type="button"
              className="kv-workspace-pinned-chip"
              aria-pressed={pinnedOnly}
              data-active={pinnedOnly || undefined}
              onClick={() => setPinnedOnly(value => !value)}
            >
              <Pin size={12} fill={pinnedOnly ? 'currentColor' : 'none'} aria-hidden="true" />
              <span>{t.chatWorkspaceBoardPinned}</span>
              <span className="kv-workspace-pinned-chip-count">{projection.pinnedCount}</span>
            </button>
          )}
        </div>

        <div className="kv-workspace-toolbar-right">
          {loading && hasAnyProjects && (
            <span className="kv-workspace-loading" role="status">{t.chatSchedulesLoading}</span>
          )}
          <div className="kv-workspace-filter-btn-wrap">
            <IconButton
              size="sm"
              variant="ghost"
              label={t.chatWorkspaceBoardFilters}
              onClick={event => setFilterMenuAnchor(openElementAnchor(event))}
            >
              <ListFilter size={15} strokeWidth={1.85} />
            </IconButton>
            {activeFilterCount > 0 && (
              <span className="kv-workspace-filter-badge" aria-hidden="true">{activeFilterCount}</span>
            )}
          </div>

          <IconButton
            size="sm"
            variant="ghost"
            label={t.chatWorkspaceBoardSettings}
            onClick={event => setSettingsMenuAnchor(openElementAnchor(event))}
          >
            <Settings2 size={15} strokeWidth={1.8} />
          </IconButton>

          {projects.length > 0 && (
            <Button
              size="sm"
              onClick={() => setCreatingInStatus(resolveDefaultStatusId(config.statuses))}
            >
              <Plus size={14} strokeWidth={1.85} />
              {t.chatWorkspaceBoardNewWorkspace}
            </Button>
          )}
        </div>
      </div>

      {!hasAnyProjects ? (
        <div className="kv-workspace-empty" role="status">
          <p>{loading ? t.chatSchedulesLoading : t.chatWorkspaceBoardEmpty}</p>
        </div>
      ) : (
        <>
          {draggingWorkspace && (
            <section
              className="kv-workspace-pin-drop"
              aria-label={t.chatWorkspaceBoardPinned}
              data-drop-active={dropTarget?.kind === 'pin' || undefined}
              onDragOver={event => {
                if (!event.dataTransfer.types.includes(DRAG_TYPE)) return
                event.preventDefault()
                event.dataTransfer.dropEffect = 'move'
                setDropTarget({ kind: 'pin' })
              }}
              onDragLeave={event => {
                if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) {
                  setDropTarget(current => current?.kind === 'pin' ? null : current)
                }
              }}
              onDrop={handleDropOnPin}
            >
              {draggingWorkspace.pinned
                ? <PinOff size={14} aria-hidden="true" />
                : <Pin size={14} aria-hidden="true" />}
              <strong>{t.chatWorkspaceBoardPinned}</strong>
              <span className="kv-workspace-truncate">
                {draggingWorkspace.pinned ? t.chatWorkspaceBoardDropToUnpin : t.chatWorkspaceBoardDropToPin}
              </span>
            </section>
          )}

          {!loading && projection.matchingCount === 0 && (projection.isFilteringByQuery || pinnedOnly) ? (
            <div className="kv-workspace-empty" role="status">
              <p>{t.chatWorkspaceBoardNoMatches}</p>
              <Button variant="ghost" size="sm" onClick={() => {
                setQuery('')
                setPinnedOnly(false)
              }}>
                {t.chatWorkspaceBoardResetFilters}
              </Button>
            </div>
          ) : (
            <div
              ref={lanesScrollerRef}
              className="kv-workspace-lanes custom-scrollbar"
              role="region"
              aria-label={t.chatWorkspaceBoard}
              tabIndex={0}
            >
              {projection.lanes.map(({ status, totalCount, items }) => {
                const label = resolveStatusLabel(status, t)
                const isLaneDrop = dropTarget?.kind === 'lane' && dropTarget.statusId === status.id
                const showFilteredFraction = projection.isFilteringByQuery && totalCount > 0
                const newInStatusLabel = t.chatWorkspaceBoardNewInStatus.replace('{status}', label)

                return (
                  <section
                    key={status.id}
                    className="kv-workspace-lane"
                    aria-label={label}
                    data-status={status.id}
                    data-tone={status.color}
                    data-drop-active={isLaneDrop || undefined}
                    onDragOver={event => {
                      if (!draggingId || !event.dataTransfer.types.includes(DRAG_TYPE)) return
                      event.preventDefault()
                      event.dataTransfer.dropEffect = 'move'
                      const slot = resolveLaneDropSlot(event.currentTarget, event.clientY, items.length)
                      setDropTarget(prev => (
                        prev?.kind === 'lane'
                        && prev.statusId === status.id
                        && prev.dropIndex === slot.dropIndex
                        && prev.explicitSlot === slot.explicitSlot
                      ) ? prev : {
                        kind: 'lane',
                        statusId: status.id,
                        dropIndex: slot.dropIndex,
                        explicitSlot: slot.explicitSlot,
                      })
                    }}
                    onDragLeave={event => {
                      if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) {
                        setDropTarget(current => (current?.kind === 'lane' && current.statusId === status.id) ? null : current)
                      }
                    }}
                    onDrop={event => handleDropOnLane(event, status.id, items)}
                  >
                    <div
                      role="separator"
                      aria-orientation="vertical"
                      aria-label={t.chatWorkspaceBoardResizeColumns}
                      aria-valuemin={WORKSPACE_BOARD_COLUMN_WIDTH_MIN}
                      aria-valuemax={WORKSPACE_BOARD_COLUMN_WIDTH_MAX}
                      aria-valuenow={draftColWidth}
                      tabIndex={0}
                      className="kv-workspace-col-resizer"
                      data-resizing={isResizingCol || undefined}
                      onPointerDown={startColumnResize}
                      onKeyDown={handleColumnResizeKeyDown}
                    />

                    <header className="kv-workspace-lane-heading">
                      <span className="kv-workspace-lane-icon" data-tone={status.color}>
                        <StatusGlyph icon={status.icon} size={14.5} />
                      </span>
                      <h3 className="kv-workspace-truncate" title={label}>{label}</h3>
                      <span className="kv-workspace-count">
                        {showFilteredFraction ? `${items.length} / ${totalCount}` : items.length}
                      </span>
                      {projects.length > 0 && (
                        <div className="kv-workspace-lane-add">
                          <IconButton
                            size="xs"
                            variant="ghost"
                            label={newInStatusLabel}
                            onClick={() => setCreatingInStatus(status.id)}
                          >
                            <Plus size={14} aria-hidden="true" />
                          </IconButton>
                        </div>
                      )}
                    </header>

                    <div className="kv-workspace-lane-cards custom-scrollbar">
                      {items.length > 0 ? (
                        <>
                          {items.map((item, idx) => (
                            <Fragment key={item.id}>
                              {isLaneDrop && dropTarget.explicitSlot && dropTarget.dropIndex === idx && (
                                <div className="kv-workspace-drop-line" aria-hidden="true" />
                              )}
                              {renderCard(item, idx)}
                            </Fragment>
                          ))}
                          {isLaneDrop && dropTarget.explicitSlot && dropTarget.dropIndex >= items.length && (
                            <div className="kv-workspace-drop-line" aria-hidden="true" />
                          )}
                        </>
                      ) : !loading && (
                        <div className="kv-workspace-lane-empty">
                          {showFilteredFraction ? t.chatWorkspaceBoardLaneNoMatches : t.chatWorkspaceBoardLaneEmpty}
                        </div>
                      )}

                      {projects.length > 0 && (
                        <button
                          type="button"
                          className="kv-workspace-lane-footer-add"
                          aria-label={newInStatusLabel}
                          onClick={() => setCreatingInStatus(status.id)}
                        >
                          <Plus size={13.5} aria-hidden="true" />
                        </button>
                      )}
                    </div>
                  </section>
                )
              })}
            </div>
          )}
        </>
      )}

      {filterMenuAnchor && (
        <BoardFilterPopover
          anchor={filterMenuAnchor}
          config={config}
          pinnedOnly={pinnedOnly}
          archivedCount={projection.archivedCount}
          onPinnedOnlyChange={setPinnedOnly}
          onUpdateConfig={patch => void onUpdateConfig(patch)}
          onResetFilters={() => {
            setPinnedOnly(false)
            void onUpdateConfig({
              sortBy: 'recent',
              hideEmptyWorkspaces: false,
              showArchived: false,
            })
          }}
          onClose={() => setFilterMenuAnchor(null)}
        />
      )}

      {settingsMenuAnchor && (
        <BoardSettingsPopover
          anchor={settingsMenuAnchor}
          config={config}
          onUpdateConfig={patch => void onUpdateConfig(patch)}
          onClose={() => setSettingsMenuAnchor(null)}
        />
      )}

      {cardMenu && activeMenuWorkspace && (
        <WorkspaceCardContextMenu
          anchor={cardMenu.anchor}
          workspace={activeMenuWorkspace}
          statuses={config.statuses}
          availableEditors={availableEditors}
          onAction={action => handleCardMenuAction(activeMenuWorkspace, action)}
          onClose={() => setCardMenu(null)}
        />
      )}

      {editingWorkspace && (
        <EditWorkspaceDialog
          workspace={editingWorkspace}
          onSave={(displayName, comment) => {
            void onUpdateItems([{
              id: editingWorkspace.id,
              displayName: displayName.trim(),
              comment: comment.trim(),
            }])
          }}
          onClose={() => setEditingWorkspace(null)}
        />
      )}

      {creatingInStatus !== null && projects.length > 0 && (
        <CreateWorkspaceDialog
          projects={projects}
          statuses={config.statuses}
          initialProjectId={selectedProject}
          initialStatusId={creatingInStatus}
          rootGitByProjectId={rootGitByProjectId}
          onSubmit={onCreateWorkspace}
          onClose={() => setCreatingInStatus(null)}
        />
      )}
    </div>
  )
}
