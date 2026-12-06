import { useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import {
  AlertCircle,
  Archive,
  ArchiveRestore,
  ArrowDown,
  ArrowUp,
  Ban,
  Check,
  CheckCircle2,
  Circle,
  CircleDashed,
  CircleDot,
  CircleEllipsis,
  CirclePause,
  CirclePlay,
  Code2,
  Copy,
  Flag,
  FolderGit2,
  FolderOpen,
  GitBranch,
  GitPullRequest,
  House,
  Minus,
  Pencil,
  Pin,
  PinOff,
  Plus,
  RotateCcw,
  Timer,
  Trash2,
  X,
} from 'lucide-react'
import type {
  CreateBoardWorkspaceInput,
  WorkspaceBoardConfig,
  WorkspaceBoardConfigPatch,
  WorkspaceBoardEntry,
  WorkspaceBoardProjectRef,
  WorkspaceStatusDefinition,
} from '../../api/workspaceBoardContracts'
import { Button, IconButton } from '../../components/Button'
import { useT } from '../../components/i18n'
import { Input, Select, TextArea, Toggle } from '../../settings/public/controls'
import { dockApi } from '../dock/api'
import { useClampedMenuPosition } from '../useClampedMenuPosition'
import { usePopoverMenu } from '../usePopoverMenu'
import {
  clampBoardColumnWidth,
  DEFAULT_WORKSPACE_STATUSES,
  makeUniqueStatusId,
  resolveStatusLabel,
  STATUS_COLOR_IDS,
  STATUS_ICON_IDS,
  WORKSPACE_BOARD_COLUMN_WIDTH_MAX,
  WORKSPACE_BOARD_COLUMN_WIDTH_MIN,
  WORKSPACE_BOARD_COLUMN_WIDTH_STEP,
} from './workspaceBoardModel'

const EDITOR_DISPLAY_NAMES: Record<string, string> = {
  vscode: 'VS Code',
  cursor: 'Cursor',
  zed: 'Zed',
  windsurf: 'Windsurf',
}

export function StatusGlyph({
  icon,
  size = 14,
}: {
  icon: string
  size?: number
}) {
  switch (icon) {
    case 'circle': return <Circle size={size} aria-hidden="true" />
    case 'circle-dashed': return <CircleDashed size={size} aria-hidden="true" />
    case 'circle-ellipsis': return <CircleEllipsis size={size} aria-hidden="true" />
    case 'git-pull-request': return <GitPullRequest size={size} aria-hidden="true" />
    case 'timer': return <Timer size={size} aria-hidden="true" />
    case 'flag': return <Flag size={size} aria-hidden="true" />
    case 'circle-alert': return <AlertCircle size={size} aria-hidden="true" />
    case 'circle-pause': return <CirclePause size={size} aria-hidden="true" />
    case 'circle-play': return <CirclePlay size={size} aria-hidden="true" />
    case 'circle-check': return <CheckCircle2 size={size} aria-hidden="true" />
    case 'ban': return <Ban size={size} aria-hidden="true" />
    case 'circle-dot':
    default:
      return <CircleDot size={size} aria-hidden="true" />
  }
}

function useDismissOutside(
  ref: React.RefObject<HTMLElement | null>,
  onClose: () => void,
) {
  useEffect(() => {
    const handler = (event: PointerEvent) => {
      const target = event.target
      if (target instanceof Node && !ref.current?.contains(target)) {
        onClose()
      }
    }
    window.addEventListener('pointerdown', handler)
    return () => window.removeEventListener('pointerdown', handler)
  }, [onClose, ref])
}

export function BoardFilterPopover({
  anchor,
  config,
  pinnedOnly,
  archivedCount,
  onPinnedOnlyChange,
  onUpdateConfig,
  onResetFilters,
  onClose,
}: {
  anchor: { left: number; top: number }
  config: WorkspaceBoardConfig
  pinnedOnly: boolean
  archivedCount: number
  onPinnedOnlyChange: (next: boolean) => void
  onUpdateConfig: (patch: WorkspaceBoardConfigPatch) => void
  onResetFilters: () => void
  onClose: () => void
}) {
  const t = useT()
  const ref = useRef<HTMLDivElement>(null)
  usePopoverMenu(true, onClose, ref)
  useDismissOutside(ref, onClose)
  const position = useClampedMenuPosition(ref, anchor)
  const hasCustomFilter = pinnedOnly || config.hideEmptyWorkspaces || config.showArchived || config.sortBy !== 'recent'

  return createPortal(
    <div ref={ref} role="dialog" aria-label={t.chatWorkspaceBoardFilters}
      className="kv-menu chat-motion-popover kv-workspace-popover" style={position}>
      <div className="kv-workspace-popover-section">
        <div className="kv-workspace-popover-label">{t.chatWorkspaceBoardSortBy}</div>
        <div className="kv-workspace-sort-pills" role="radiogroup" aria-label={t.chatWorkspaceBoardSortBy}>
          {(['recent', 'manual'] as const).map(mode => {
            const active = config.sortBy === mode
            const label = mode === 'recent' ? t.chatWorkspaceBoardSortRecent : t.chatWorkspaceBoardSortManual
            return (
              <button
                key={mode}
                type="button"
                role="radio"
                aria-checked={active}
                className="kv-workspace-sort-pill"
                data-active={active || undefined}
                onClick={() => onUpdateConfig({ sortBy: mode })}
              >
                {label}
              </button>
            )
          })}
        </div>
      </div>

      <div className="kv-workspace-popover-divider" />

      <div className="kv-workspace-popover-toggles">
        <label className="kv-workspace-toggle-row">
          <span>{t.chatWorkspaceBoardPinnedOnly}</span>
          <Toggle checked={pinnedOnly} onChange={onPinnedOnlyChange} />
        </label>
        <label className="kv-workspace-toggle-row">
          <span>{t.chatWorkspaceBoardHideEmpty}</span>
          <Toggle checked={config.hideEmptyWorkspaces}
            onChange={checked => onUpdateConfig({ hideEmptyWorkspaces: checked })} />
        </label>
        <label className="kv-workspace-toggle-row">
          <span className="kv-workspace-toggle-with-count">
            <span>{t.chatWorkspaceBoardShowArchived}</span>
            {archivedCount > 0 && <span className="kv-workspace-mini-count">{archivedCount}</span>}
          </span>
          <Toggle checked={config.showArchived}
            onChange={checked => onUpdateConfig({ showArchived: checked })} />
        </label>
      </div>

      {hasCustomFilter && <>
        <div className="kv-workspace-popover-divider" />
        <button type="button" className="kv-menu-item" onClick={onResetFilters}>
          <RotateCcw size={14} strokeWidth={1.75} />
          {t.chatWorkspaceBoardResetFilters}
        </button>
      </>}
    </div>,
    document.body,
  )
}

export function BoardSettingsPopover({
  anchor,
  config,
  onUpdateConfig,
  onClose,
}: {
  anchor: { left: number; top: number }
  config: WorkspaceBoardConfig
  onUpdateConfig: (patch: WorkspaceBoardConfigPatch) => void
  onClose: () => void
}) {
  const t = useT()
  const ref = useRef<HTMLDivElement>(null)
  const [editingAppearanceId, setEditingAppearanceId] = useState<string | null>(null)
  usePopoverMenu(true, onClose, ref)
  useDismissOutside(ref, onClose)
  const position = useClampedMenuPosition(ref, anchor)

  const statuses = config.statuses

  function commitStatuses(next: WorkspaceStatusDefinition[]) {
    onUpdateConfig({ statuses: next })
  }

  function handleRename(status: WorkspaceStatusDefinition, rawValue: string) {
    const trimmed = rawValue.trim()
    const currentDisplay = resolveStatusLabel(status, t)
    if (!trimmed || trimmed === currentDisplay) return
    commitStatuses(statuses.map(item => item.id === status.id ? { ...item, label: trimmed } : item))
  }

  function handleMove(index: number, direction: -1 | 1) {
    const target = index + direction
    if (target < 0 || target >= statuses.length) return
    const next = [...statuses]
    const [moved] = next.splice(index, 1)
    next.splice(target, 0, moved)
    commitStatuses(next)
  }

  function handleRemove(statusId: string) {
    if (statuses.length <= 1) return
    commitStatuses(statuses.filter(item => item.id !== statusId))
    if (editingAppearanceId === statusId) setEditingAppearanceId(null)
  }

  function handleAddStatus() {
    const num = statuses.length + 1
    const id = makeUniqueStatusId(`status-${num}`, statuses)
    const color = STATUS_COLOR_IDS[statuses.length % STATUS_COLOR_IDS.length]
    const label = t.chatWorkspaceBoardStatusDefaultName.replace('{n}', String(num))
    commitStatuses([...statuses, { id, label, color, icon: 'circle-dot' }])
  }

  function handleResetStatuses() {
    commitStatuses(DEFAULT_WORKSPACE_STATUSES.map(item => ({ ...item })))
    setEditingAppearanceId(null)
  }

  return createPortal(
    <div ref={ref} role="dialog" aria-label={t.chatWorkspaceBoardSettings}
      className="kv-menu chat-motion-popover kv-workspace-popover kv-workspace-settings-popover custom-scrollbar"
      style={position}>
      <div className="kv-workspace-popover-section">
        <div className="kv-workspace-popover-head-row">
          <span className="kv-workspace-popover-label">{t.chatWorkspaceBoardColumnWidth}</span>
          <div className="kv-workspace-width-stepper">
            <IconButton size="xs" variant="ghost" label="-"
              disabled={config.columnWidth <= WORKSPACE_BOARD_COLUMN_WIDTH_MIN}
              onClick={() => onUpdateConfig({
                columnWidth: clampBoardColumnWidth(config.columnWidth - WORKSPACE_BOARD_COLUMN_WIDTH_STEP),
              })}>
              <Minus size={13} />
            </IconButton>
            <span className="kv-workspace-width-value">{config.columnWidth}px</span>
            <IconButton size="xs" variant="ghost" label="+"
              disabled={config.columnWidth >= WORKSPACE_BOARD_COLUMN_WIDTH_MAX}
              onClick={() => onUpdateConfig({
                columnWidth: clampBoardColumnWidth(config.columnWidth + WORKSPACE_BOARD_COLUMN_WIDTH_STEP),
              })}>
              <Plus size={13} />
            </IconButton>
          </div>
        </div>
      </div>

      <div className="kv-workspace-popover-divider" />

      <div className="kv-workspace-popover-section">
        <div className="kv-workspace-popover-head-row">
          <span className="kv-workspace-popover-label">{t.chatWorkspaceBoardStatuses}</span>
          <button type="button" className="kv-workspace-text-link" onClick={handleResetStatuses}>
            {t.chatWorkspaceBoardResetStatuses}
          </button>
        </div>

        <div className="kv-workspace-status-editor-list">
          {statuses.map((status, index) => {
            const displayLabel = resolveStatusLabel(status, t)
            const appearanceOpen = editingAppearanceId === status.id
            return (
              <div key={status.id} className="kv-workspace-status-editor-item">
                <div className="kv-workspace-status-editor-row">
                  <button
                    type="button"
                    className="kv-workspace-appearance-trigger"
                    data-tone={status.color}
                    data-open={appearanceOpen || undefined}
                    aria-expanded={appearanceOpen}
                    aria-label={t.chatWorkspaceBoardAppearance.replace('{name}', displayLabel)}
                    onClick={() => setEditingAppearanceId(current => current === status.id ? null : status.id)}
                  >
                    <StatusGlyph icon={status.icon} size={14} />
                  </button>
                  <input
                    key={`${status.id}:${displayLabel}`}
                    type="text"
                    className="kv-workspace-status-name-input"
                    defaultValue={displayLabel}
                    maxLength={32}
                    aria-label={t.chatWorkspaceBoardRenameStatus.replace('{name}', displayLabel)}
                    onBlur={event => handleRename(status, event.currentTarget.value)}
                    onKeyDown={event => {
                      event.stopPropagation()
                      if (event.key === 'Enter') event.currentTarget.blur()
                    }}
                  />
                  <IconButton size="xs" variant="ghost" disabled={index === 0}
                    label={t.chatWorkspaceBoardMoveStatusLeft.replace('{name}', displayLabel)}
                    onClick={() => handleMove(index, -1)}>
                    <ArrowUp size={13} />
                  </IconButton>
                  <IconButton size="xs" variant="ghost" disabled={index === statuses.length - 1}
                    label={t.chatWorkspaceBoardMoveStatusRight.replace('{name}', displayLabel)}
                    onClick={() => handleMove(index, 1)}>
                    <ArrowDown size={13} />
                  </IconButton>
                  <IconButton size="xs" variant="ghost" disabled={statuses.length <= 1}
                    label={t.chatWorkspaceBoardRemoveStatus.replace('{name}', displayLabel)}
                    onClick={() => handleRemove(status.id)}>
                    <Trash2 size={13} />
                  </IconButton>
                </div>

                {appearanceOpen && (
                  <div className="kv-workspace-appearance-panel">
                    <div className="kv-workspace-appearance-sub">{t.chatWorkspaceBoardColor}</div>
                    <div className="kv-workspace-swatch-grid">
                      {STATUS_COLOR_IDS.map(colorId => (
                        <button
                          key={colorId}
                          type="button"
                          className="kv-workspace-swatch-btn"
                          data-tone={colorId}
                          data-selected={status.color === colorId || undefined}
                          aria-label={colorId}
                          onClick={() => commitStatuses(statuses.map(item =>
                            item.id === status.id ? { ...item, color: colorId } : item,
                          ))}
                        >
                          <span className="kv-workspace-swatch-dot" />
                        </button>
                      ))}
                    </div>
                    <div className="kv-workspace-appearance-sub">{t.chatWorkspaceBoardIcon}</div>
                    <div className="kv-workspace-icon-grid">
                      {STATUS_ICON_IDS.map(iconId => (
                        <button
                          key={iconId}
                          type="button"
                          className="kv-workspace-icon-btn"
                          data-selected={status.icon === iconId || undefined}
                          aria-label={iconId}
                          onClick={() => commitStatuses(statuses.map(item =>
                            item.id === status.id ? { ...item, icon: iconId } : item,
                          ))}
                        >
                          <StatusGlyph icon={iconId} size={14} />
                        </button>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )
          })}
        </div>

        <button type="button" className="kv-menu-item kv-workspace-add-status-btn" onClick={handleAddStatus}>
          <Plus size={14} strokeWidth={1.75} />
          {t.chatWorkspaceBoardAddStatus}
        </button>
      </div>
    </div>,
    document.body,
  )
}

export type CardMenuAction =
  | { type: 'new_chat' }
  | { type: 'new_worktree' }
  | { type: 'status'; statusId: string }
  | { type: 'toggle_pin' }
  | { type: 'edit_details' }
  | { type: 'open_folder' }
  | { type: 'open_editor'; editor: string }
  | { type: 'copy_path' }
  | { type: 'copy_branch' }
  | { type: 'toggle_archive' }

export function WorkspaceCardContextMenu({
  anchor,
  workspace,
  statuses,
  availableEditors,
  onAction,
  onClose,
}: {
  anchor: { left: number; top: number }
  workspace: WorkspaceBoardEntry
  statuses: readonly WorkspaceStatusDefinition[]
  availableEditors: readonly string[]
  onAction: (action: CardMenuAction) => void
  onClose: () => void
}) {
  const t = useT()
  const ref = useRef<HTMLDivElement>(null)
  usePopoverMenu(true, onClose, ref)
  useDismissOutside(ref, onClose)
  const position = useClampedMenuPosition(ref, anchor)

  const trigger = (action: CardMenuAction) => {
    onClose()
    onAction(action)
  }

  return createPortal(
    <div ref={ref} role="menu" className="kv-menu chat-motion-popover kv-workspace-card-menu custom-scrollbar" style={position}>
      <button type="button" role="menuitem" className="kv-menu-item"
        disabled={!workspace.existsOnDisk}
        onClick={() => trigger({ type: 'new_chat' })}>
        <Plus size={14} strokeWidth={1.75} />
        {t.chatWorkspaceBoardNewChatHere}
      </button>
      {workspace.isGitRepo && (
        <button type="button" role="menuitem" className="kv-menu-item"
          onClick={() => trigger({ type: 'new_worktree' })}>
          <GitBranch size={14} strokeWidth={1.75} />
          {t.chatWorkspaceBoardNewWorktree}
        </button>
      )}

      <div className="kv-workspace-popover-divider" />
      <div className="kv-workspace-menu-group-label">{t.chatWorkspaceBoardMoveToStatus}</div>
      {statuses.map(status => {
        const active = workspace.status === status.id
        const label = resolveStatusLabel(status, t)
        return (
          <button
            key={status.id}
            type="button"
            role="menuitemradio"
            aria-checked={active}
            className="kv-menu-item kv-workspace-status-menu-item"
            onClick={() => trigger({ type: 'status', statusId: status.id })}
          >
            <span className="kv-workspace-status-menu-icon" data-tone={status.color}>
              <StatusGlyph icon={status.icon} size={14} />
            </span>
            <span className="kv-workspace-truncate">{label}</span>
            {active && <Check size={13} strokeWidth={2} className="kv-workspace-menu-check" />}
          </button>
        )
      })}

      <div className="kv-workspace-popover-divider" />
      <button type="button" role="menuitem" className="kv-menu-item"
        onClick={() => trigger({ type: 'toggle_pin' })}>
        {workspace.pinned ? <PinOff size={14} strokeWidth={1.75} /> : <Pin size={14} strokeWidth={1.75} />}
        {workspace.pinned ? t.chatWorkspaceBoardUnpin : t.chatWorkspaceBoardPin}
      </button>
      <button type="button" role="menuitem" className="kv-menu-item"
        onClick={() => trigger({ type: 'edit_details' })}>
        <Pencil size={14} strokeWidth={1.75} />
        {t.chatWorkspaceBoardEditDetails}
      </button>

      {workspace.existsOnDisk && <>
        <div className="kv-workspace-popover-divider" />
        <button type="button" role="menuitem" className="kv-menu-item"
          onClick={() => trigger({ type: 'open_folder' })}>
          <FolderOpen size={14} strokeWidth={1.75} />
          {t.chatWorkspaceBoardOpenFolder}
        </button>
        {availableEditors.map(editor => (
          <button key={editor} type="button" role="menuitem" className="kv-menu-item"
            onClick={() => trigger({ type: 'open_editor', editor })}>
            <Code2 size={14} strokeWidth={1.75} />
            {t.chatWorkspaceBoardOpenInEditor.replace('{editor}', EDITOR_DISPLAY_NAMES[editor] ?? editor)}
          </button>
        ))}
      </>}

      <div className="kv-workspace-popover-divider" />
      <button type="button" role="menuitem" className="kv-menu-item"
        onClick={() => trigger({ type: 'copy_path' })}>
        <Copy size={14} strokeWidth={1.75} />
        {t.chatWorkspaceBoardCopyPath}
      </button>
      {workspace.branch && (
        <button type="button" role="menuitem" className="kv-menu-item"
          onClick={() => trigger({ type: 'copy_branch' })}>
          <GitBranch size={14} strokeWidth={1.75} />
          {t.chatWorkspaceBoardCopyBranch}
        </button>
      )}

      <div className="kv-workspace-popover-divider" />
      <button type="button" role="menuitem" className="kv-menu-item"
        onClick={() => trigger({ type: 'toggle_archive' })}>
        {workspace.archived ? <ArchiveRestore size={14} strokeWidth={1.75} /> : <Archive size={14} strokeWidth={1.75} />}
        {workspace.archived ? t.chatWorkspaceBoardUnarchive : t.chatWorkspaceBoardArchive}
      </button>
    </div>,
    document.body,
  )
}

export function EditWorkspaceDialog({
  workspace,
  onSave,
  onClose,
}: {
  workspace: WorkspaceBoardEntry
  onSave: (displayName: string, comment: string) => void
  onClose: () => void
}) {
  const t = useT()
  const [displayName, setDisplayName] = useState(workspace.displayName ?? '')
  const [comment, setComment] = useState(workspace.comment ?? '')
  const fallbackTitle = workspace.isRoot ? workspace.projectName : (workspace.branch || workspace.projectName)

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  return createPortal(
    <div className="kv-modal-backdrop kv-modal-backdrop--portal" onMouseDown={event => {
      if (event.target === event.currentTarget) onClose()
    }}>
      <form className="kv-modal kv-workspace-dialog" role="dialog" aria-modal="true"
        aria-label={t.chatWorkspaceBoardEditTitle}
        onSubmit={event => {
          event.preventDefault()
          onSave(displayName, comment)
          onClose()
        }}>
        <div className="kv-workspace-dialog-head">
          <h3>{t.chatWorkspaceBoardEditTitle}</h3>
          <IconButton size="xs" variant="ghost" label={t.dockViewerCancel} onClick={onClose}>
            <X size={15} />
          </IconButton>
        </div>

        <div className="kv-workspace-dialog-body">
          <div className="kv-workspace-field">
            <label htmlFor="ws-edit-name">{t.chatWorkspaceBoardDisplayName}</label>
            <Input
              id="ws-edit-name"
              value={displayName}
              placeholder={`${fallbackTitle} · ${t.chatWorkspaceBoardDisplayNamePlaceholder}`}
              onChange={setDisplayName}
              autoFocus
            />
          </div>
          <div className="kv-workspace-field">
            <label htmlFor="ws-edit-note">{t.chatWorkspaceBoardNote}</label>
            <TextArea
              id="ws-edit-note"
              rows={3}
              value={comment}
              placeholder={t.chatWorkspaceBoardNotePlaceholder}
              onChange={setComment}
            />
          </div>
        </div>

        <div className="kv-workspace-dialog-foot">
          <Button variant="ghost" onClick={onClose}>{t.dockViewerCancel}</Button>
          <Button type="submit" variant="primary">{t.dockViewerSave}</Button>
        </div>
      </form>
    </div>,
    document.body,
  )
}

export function CreateWorkspaceDialog({
  projects,
  statuses,
  initialProjectId,
  initialStatusId,
  rootGitByProjectId,
  onSubmit,
  onClose,
}: {
  projects: readonly WorkspaceBoardProjectRef[]
  statuses: readonly WorkspaceStatusDefinition[]
  initialProjectId: string
  initialStatusId: string
  rootGitByProjectId: ReadonlyMap<string, boolean>
  onSubmit: (input: CreateBoardWorkspaceInput) => Promise<unknown>
  onClose: () => void
}) {
  const t = useT()
  const [projectId, setProjectId] = useState(() =>
    projects.some(p => p.id === initialProjectId) ? initialProjectId : (projects[0]?.id ?? ''),
  )
  const [statusId, setStatusId] = useState(initialStatusId)
  const isGitRepo = rootGitByProjectId.get(projectId) ?? false
  const [mode, setMode] = useState<'new_worktree' | 'root'>(() => isGitRepo ? 'new_worktree' : 'root')
  const [branchName, setBranchName] = useState('')
  const [baseBranch, setBaseBranch] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [branches, setBranches] = useState<string[]>([])
  const [submitting, setSubmitting] = useState(false)

  const selectedProject = useMemo(
    () => projects.find(p => p.id === projectId) ?? projects[0] ?? null,
    [projectId, projects],
  )
  const effectiveMode = isGitRepo ? mode : 'root'

  useEffect(() => {
    setMode(rootGitByProjectId.get(projectId) ? 'new_worktree' : 'root')
    setBaseBranch('')
  }, [projectId, rootGitByProjectId])

  useEffect(() => {
    const rootPath = (selectedProject?.root_path ?? selectedProject?.rootPath)?.trim()
    if (!rootPath || !isGitRepo) {
      setBranches([])
      return
    }
    let cancelled = false
    void dockApi.gitBranches(rootPath)
      .then(res => {
        if (!cancelled) setBranches(res.branches.map(item => item.name))
      })
      .catch(() => {
        if (!cancelled) setBranches([])
      })
    return () => { cancelled = true }
  }, [isGitRepo, selectedProject])

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !submitting) {
        event.preventDefault()
        onClose()
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose, submitting])

  async function submit(openChat: boolean) {
    if (!selectedProject || submitting) return
    setSubmitting(true)
    try {
      const created = await onSubmit({
        projectId: selectedProject.id,
        mode: effectiveMode,
        status: statusId,
        branchName: effectiveMode === 'new_worktree' ? (branchName.trim() || undefined) : undefined,
        baseBranch: effectiveMode === 'new_worktree' ? (baseBranch.trim() || undefined) : undefined,
        displayName: displayName.trim() || undefined,
        openChat,
      })
      if (created !== null) onClose()
    } finally {
      setSubmitting(false)
    }
  }

  const projectOptions = projects.map(p => ({ value: p.id, label: p.name }))
  const statusOptions = statuses.map(s => ({ value: s.id, label: resolveStatusLabel(s, t) }))
  const baseBranchOptions = [
    { value: '', label: t.chatWorkspaceBoardBaseBranchDefault },
    ...branches.map(name => ({ value: name, label: name })),
  ]

  return createPortal(
    <div className="kv-modal-backdrop kv-modal-backdrop--portal" onMouseDown={event => {
      if (event.target === event.currentTarget && !submitting) onClose()
    }}>
      <form className="kv-modal kv-workspace-dialog kv-workspace-dialog--create" role="dialog" aria-modal="true"
        aria-label={t.chatWorkspaceBoardNewWorkspace}
        onSubmit={event => {
          event.preventDefault()
          void submit(true)
        }}>
        <div className="kv-workspace-dialog-head">
          <h3>{t.chatWorkspaceBoardNewWorkspace}</h3>
          <IconButton size="xs" variant="ghost" label={t.dockViewerCancel} disabled={submitting} onClick={onClose}>
            <X size={15} />
          </IconButton>
        </div>

        <div className="kv-workspace-dialog-body">
          <div className="kv-workspace-dialog-grid-2">
            <div className="kv-workspace-field">
              <label>{t.chatSchedulesFilterProject}</label>
              <Select
                ariaLabel={t.chatSchedulesFilterProject}
                value={projectId}
                options={projectOptions}
                onChange={setProjectId}
              />
            </div>
            <div className="kv-workspace-field">
              <label>{t.chatSchedulesFilterStatus}</label>
              <Select
                ariaLabel={t.chatSchedulesFilterStatus}
                value={statusId}
                options={statusOptions}
                onChange={setStatusId}
              />
            </div>
          </div>

          {isGitRepo && (
            <div className="kv-workspace-mode-cards" role="radiogroup" aria-label={t.chatWorkspaceBoardNewWorkspace}>
              <button
                type="button"
                role="radio"
                aria-checked={effectiveMode === 'new_worktree'}
                className="kv-workspace-mode-card"
                data-selected={effectiveMode === 'new_worktree' || undefined}
                onClick={() => setMode('new_worktree')}
              >
                <div className="kv-workspace-mode-card-title">
                  <FolderGit2 size={15} />
                  <span>{t.chatWorkspaceBoardCreateModeWorktree}</span>
                </div>
                <p>{t.chatWorkspaceBoardCreateModeWorktreeHint}</p>
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={effectiveMode === 'root'}
                className="kv-workspace-mode-card"
                data-selected={effectiveMode === 'root' || undefined}
                onClick={() => setMode('root')}
              >
                <div className="kv-workspace-mode-card-title">
                  <House size={15} />
                  <span>{t.chatWorkspaceBoardCreateModeRoot}</span>
                </div>
                <p>{t.chatWorkspaceBoardCreateModeRootHint}</p>
              </button>
            </div>
          )}

          {effectiveMode === 'new_worktree' && (
            <div className="kv-workspace-dialog-grid-2">
              <div className="kv-workspace-field">
                <label htmlFor="ws-create-branch">{t.chatWorkspaceBoardBranchName}</label>
                <Input
                  id="ws-create-branch"
                  value={branchName}
                  placeholder={t.chatWorkspaceBoardBranchPlaceholder}
                  onChange={setBranchName}
                />
              </div>
              <div className="kv-workspace-field">
                <label>{t.chatWorkspaceBoardBaseBranch}</label>
                <Select
                  ariaLabel={t.chatWorkspaceBoardBaseBranch}
                  value={baseBranch}
                  options={baseBranchOptions}
                  onChange={setBaseBranch}
                />
              </div>
            </div>
          )}

          {effectiveMode === 'new_worktree' && (
            <div className="kv-workspace-field">
              <label htmlFor="ws-create-alias">{t.chatWorkspaceBoardDisplayName}</label>
              <Input
                id="ws-create-alias"
                value={displayName}
                placeholder={t.chatWorkspaceBoardDisplayNamePlaceholder}
                onChange={setDisplayName}
              />
            </div>
          )}
        </div>

        <div className="kv-workspace-dialog-foot">
          <Button variant="ghost" disabled={submitting} onClick={onClose}>{t.dockViewerCancel}</Button>
          {effectiveMode === 'new_worktree' && (
            <Button disabled={submitting || !selectedProject} onClick={() => void submit(false)}>
              {t.chatWorkspaceBoardCreateOnly}
            </Button>
          )}
          <Button type="submit" variant="primary" disabled={submitting || !selectedProject}>
            {t.chatWorkspaceBoardCreateAndChat}
          </Button>
        </div>
      </form>
    </div>,
    document.body,
  )
}
