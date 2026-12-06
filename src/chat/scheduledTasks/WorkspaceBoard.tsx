import { useEffect, useLayoutEffect, useMemo, useRef, useState, type DragEvent } from 'react'
import { ArrowRightLeft, CheckCircle2, Circle, CircleDot, CircleEllipsis, Folder, GitBranch, MessageSquare, Pin, Plus } from 'lucide-react'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { useT } from '../../components/i18n'
import { SearchInput, Select } from '../../settings/public/controls'
import type { RunInteractionSnapshot } from '../runInteractionInbox'
import type { ChatProject, ConversationListItem } from '../types'
import { scheduledConversationCli } from './scheduleSummary'
import type { BoardWorkspace } from './workspaceBoardModel'
import './workspaceBoard.css'

const LANES = [
  { status: 'todo', label: 'chatWorkspaceBoardTodo', icon: Circle },
  { status: 'in-progress', label: 'chatWorkspaceBoardInProgress', icon: CircleDot },
  { status: 'in-review', label: 'chatWorkspaceBoardInReview', icon: CircleEllipsis },
  { status: 'done', label: 'chatWorkspaceBoardDone', icon: CheckCircle2 },
] as const

type Status = (typeof LANES)[number]['status']
type Target = Status | 'pinned'
const STORAGE_PREFIX = 'kivio.workspace-board.v1.'
const DRAG_TYPE = 'application/x-kivio-board-workspace'
const PREVIEW_LIMIT = 2

function statusOf(value: string | null): Status {
  return LANES.find(lane => lane.status === value)?.status ?? 'in-progress'
}

type PreferenceChange = { field: 'status', value: Status } | { field: 'pin', value: boolean }
function storageKey(id: string, field: PreferenceChange['field']) {
  return `${STORAGE_PREFIX}${field}.${id}`
}

type Position = { pinned: boolean, status: Status }
const DEFAULT_POSITION: Position = { pinned: false, status: 'in-progress' }

function readPositions() {
  const positions = new Map<string, Position>()
  try {
    const storage = window.localStorage
    const pinPrefix = storageKey('', 'pin')
    const statusPrefix = storageKey('', 'status')
    for (let index = 0; index < storage.length; index++) {
      const key = storage.key(index)
      if (!key || !(key.startsWith(pinPrefix) || key.startsWith(statusPrefix))) continue
      const pin = key.startsWith(pinPrefix)
      const id = key.slice((pin ? pinPrefix : statusPrefix).length)
      const current = positions.get(id) ?? DEFAULT_POSITION
      const value = storage.getItem(key)
      positions.set(id, pin ? { ...current, pinned: value === '1' } : { ...current, status: statusOf(value) })
    }
  } catch {
    // Storage may be unavailable. Keep the board readable and report failed edits at the action.
  }
  return positions
}

function controlId(id: string, field: PreferenceChange['field']) {
  return `workspace-board-${field}-${encodeURIComponent(id)}`
}

function WorkspaceChats({ conversations, activeConversationIds, waitingConversations, expanded, onExpandedChange, onOpenConversation }: {
  conversations: readonly ConversationListItem[]
  activeConversationIds: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  expanded: boolean
  onExpandedChange: (open: boolean) => void
  onOpenConversation: (id: string) => void
}) {
  const t = useT()
  const remaining = conversations.length - PREVIEW_LIMIT
  const waitingBelow = !expanded && Boolean(waitingConversations?.size)
    && conversations.some((item, index) => index >= PREVIEW_LIMIT && waitingConversations?.has(item.id))
  const activeBelow = !expanded && !waitingBelow && activeConversationIds.size > 0
    && conversations.some((item, index) => index >= PREVIEW_LIMIT && activeConversationIds.has(item.id))

  function renderConversation(conversation: ConversationListItem) {
    const active = activeConversationIds.has(conversation.id)
    const waiting = waitingConversations?.has(conversation.id)
    const title = conversation.title || t.chatLibUntitled
    const model = scheduledConversationCli(conversation) || conversation.model
    return (
      <button key={conversation.id} type="button" className="kv-workspace-chat" onClick={() => onOpenConversation(conversation.id)}>
        <MessageSquare size={13} aria-hidden="true" />
        <span className="kv-workspace-chat-copy">
          <span className="kv-workspace-truncate" title={title}>{title}</span>
          {(waiting || active) && <span className="kv-workspace-activity" data-waiting={waiting || undefined}>
            {waiting ? t.chatAskWaiting : t.chatSchedulesRunning}
          </span>}
          {model && <span className="kv-workspace-chat-model kv-workspace-truncate" title={model}>{model}</span>}
        </span>
      </button>
    )
  }

  if (!conversations.length) return null
  return <div className="kv-workspace-chats">
    {conversations.slice(0, PREVIEW_LIMIT).map(renderConversation)}
    {remaining > 0 && <details className="kv-workspace-more" open={expanded} onToggle={event => onExpandedChange(event.currentTarget.open)}>
      <summary>
        {t.chatWorkspaceBoardMoreConversations.replace('{n}', String(remaining))}
        {(waitingBelow || activeBelow) && <span className="kv-workspace-activity" data-waiting={waitingBelow || undefined}>
          {waitingBelow ? t.chatAskWaiting : t.chatSchedulesRunning}
        </span>}
      </summary>
      {expanded && conversations.slice(PREVIEW_LIMIT).map(renderConversation)}
    </details>}
  </div>
}

export function WorkspaceBoard({ workspaces, activeConversationIds, waitingConversations, loading, onOpenConversation, onNewProjectChat }: {
  workspaces: readonly BoardWorkspace[]
  activeConversationIds: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  loading: boolean
  onOpenConversation: (id: string) => void
  onNewProjectChat: (project: ChatProject) => void
}) {
  const t = useT()
  const [query, setQuery] = useState('')
  const [projectId, setProjectId] = useState('')
  const [positions, setPositions] = useState(readPositions)
  const [expandedWorkspaces, setExpandedWorkspaces] = useState<ReadonlySet<string>>(() => new Set())
  const [dragging, setDragging] = useState<string | null>(null)
  const [over, setOver] = useState<Target | null>(null)
  const focusAfterMove = useRef<string | null>(null)

  useEffect(() => {
    const refresh = (event: StorageEvent) => {
      if (event.key === null || event.key.startsWith(STORAGE_PREFIX)) setPositions(readPositions())
    }
    window.addEventListener('storage', refresh)
    return () => window.removeEventListener('storage', refresh)
  }, [])

  useLayoutEffect(() => {
    const control = focusAfterMove.current
    if (control) document.getElementById(control)?.querySelector('button')?.focus()
    focusAfterMove.current = null
  }, [positions])

  function update(id: string, change: PreferenceChange, restoreFocus = false) {
    const key = storageKey(id, change.field)
    const value = change.field === 'pin'
      ? (change.value ? '1' : null)
      : (change.value === DEFAULT_POSITION.status ? null : change.value)
    try {
      // Each workspace field has its own key. Concurrent pin and status edits in other windows stay independent.
      if (window.localStorage.getItem(key) !== value) {
        if (value === null) window.localStorage.removeItem(key)
        else window.localStorage.setItem(key, value)
      }
      if (restoreFocus) focusAfterMove.current = controlId(id, change.field)
      setPositions(readPositions())
    } catch (error) {
      notifyError(`${t.chatWorkspaceBoardSaveFailed}\n${String(error)}`)
    }
  }

  const projects = useMemo(() => new Map(workspaces.map(({ project }) => [project.id, project.name])), [workspaces])
  const selectedProject = projects.has(projectId) ? projectId : ''
  const needle = query.trim().toLocaleLowerCase()
  const cards = useMemo(() => workspaces.flatMap(workspace => {
    const card = { workspace, ...(positions.get(workspace.id) ?? DEFAULT_POSITION) }
    if (selectedProject && workspace.project.id !== selectedProject) return []
    if (!needle || [workspace.project.name, workspace.path, workspace.branch].some(text => text?.toLocaleLowerCase().includes(needle))) {
      return [{ ...card, conversations: workspace.conversations }]
    }
    const conversations = workspace.conversations.filter(item => item.title.toLocaleLowerCase().includes(needle))
    return conversations.length ? [{ ...card, conversations }] : []
  }), [workspaces, positions, selectedProject, needle])

  const statusOptions = LANES.map(lane => ({ value: lane.status, label: t[lane.label] }))
  const pinnedCount = cards.filter(card => card.pinned).length

  function setWorkspaceExpanded(id: string, expanded: boolean) {
    setExpandedWorkspaces(previous => {
      if (previous.has(id) === expanded) return previous
      const next = new Set(previous)
      if (expanded) next.add(id)
      else next.delete(id)
      return next
    })
  }

  function endDrag() {
    setDragging(null)
    setOver(null)
  }

  function dropHandlers(target: Target) {
    return {
      onDragOver(event: DragEvent<HTMLElement>) {
        if (!dragging || !event.dataTransfer.types.includes(DRAG_TYPE)) return
        event.preventDefault()
        event.dataTransfer.dropEffect = 'move'
        setOver(target)
      },
      onDragLeave(event: DragEvent<HTMLElement>) {
        if (!(event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget))) {
          setOver(current => current === target ? null : current)
        }
      },
      onDrop(event: DragEvent<HTMLElement>) {
        if (!event.dataTransfer.types.includes(DRAG_TYPE)) return
        event.preventDefault()
        const id = event.dataTransfer.getData(DRAG_TYPE)
        if (id === dragging && cards.some(({ workspace }) => workspace.id === id)) {
          update(id, target === 'pinned' ? { field: 'pin', value: true } : { field: 'status', value: target })
        }
        endDrag()
      },
    }
  }

  function renderCard({ workspace, conversations, pinned, status }: (typeof cards)[number]) {
    const isRoot = workspace.branch === null
    const Icon = isRoot ? Folder : GitBranch
    const name = workspace.branch ?? workspace.project.name
    return (
      <article
        key={workspace.id} aria-label={name} className="kv-workspace-card" data-dragging={dragging === workspace.id || undefined}
        draggable
        onDragStart={event => {
          event.dataTransfer.setData(DRAG_TYPE, workspace.id)
          event.dataTransfer.effectAllowed = 'move'
          setDragging(workspace.id)
        }}
        onDragEnd={endDrag}
      >
        <div className="kv-workspace-card-heading">
          <Icon className="kv-workspace-kind" size={16} strokeWidth={1.65} aria-hidden="true" />
          <div className="kv-workspace-card-name">
            <h4 className="kv-workspace-truncate" title={name}>{name}</h4>
            <span className="kv-workspace-truncate" title={workspace.path}>{isRoot ? workspace.path : workspace.project.name}</span>
          </div>
          <div className="kv-workspace-card-actions">
            {isRoot && <IconButton size="xs" variant="ghost" label={t.chatSchedulesNewConversation} onClick={() => onNewProjectChat(workspace.project)}>
              <Plus size={14} aria-hidden="true" />
            </IconButton>}
            <div id={controlId(workspace.id, 'pin')}>
              <IconButton size="xs" variant="ghost" label={pinned ? t.chatWorkspaceBoardUnpin : t.chatWorkspaceBoardPin}
                onClick={() => update(workspace.id, { field: 'pin', value: !pinned }, true)}>
                <Pin size={13} fill={pinned ? 'currentColor' : 'none'} aria-hidden="true" />
              </IconButton>
            </div>
            <div id={controlId(workspace.id, 'status')}>
              <Select size="sm" ariaLabel={t.chatSchedulesFilterStatus} value={status} options={statusOptions}
                triggerIcon={<ArrowRightLeft size={13} aria-hidden="true" />}
                onChange={value => update(workspace.id, { field: 'status', value: statusOf(value) }, true)} />
            </div>
          </div>
        </div>
        <WorkspaceChats conversations={conversations} activeConversationIds={activeConversationIds}
          waitingConversations={waitingConversations}
          expanded={expandedWorkspaces.has(workspace.id)} onExpandedChange={expanded => setWorkspaceExpanded(workspace.id, expanded)}
          onOpenConversation={onOpenConversation} />
      </article>
    )
  }

  return (
    <div className="kv-workspace-board" aria-busy={loading}>
      <div className="kv-workspace-toolbar">
        <div className="kv-workspace-search">
          <SearchInput aria-label={t.chatWorkspaceBoardSearch} placeholder={t.chatWorkspaceBoardSearch}
            clearLabel={t.chatSchedulesClearSearch} value={query} onChange={setQuery} />
        </div>
        <Select className="kv-workspace-project-filter" value={selectedProject} ariaLabel={t.chatSchedulesFilterProject} onChange={setProjectId} size="sm"
          triggerIcon={<Folder size={14} />} triggerLabel={projects.get(selectedProject) ?? t.chatWorkspaceBoardAllProjects}
          options={[{ value: '', label: t.chatWorkspaceBoardAllProjects }, ...Array.from(projects, ([value, label]) => ({ value, label }))]} />
      </div>

      {!cards.length ? <p className="kv-workspace-empty" role="status">
        {loading ? t.chatSchedulesLoading : workspaces.length ? t.chatWorkspaceBoardNoMatches : t.chatWorkspaceBoardEmpty}
      </p> : <>
        <section className="kv-workspace-shelf" aria-label={t.chatWorkspaceBoardPinned}
          data-drop-active={over === 'pinned' || undefined} {...dropHandlers('pinned')}>
          <div className="kv-workspace-lane-heading">
            <Pin size={14} aria-hidden="true" />
            <h3>{t.chatWorkspaceBoardPinned}</h3>
            {pinnedCount > 0 && <span className="kv-workspace-count">{pinnedCount}</span>}
            {(dragging || !pinnedCount) && <span className="kv-workspace-drop-hint kv-workspace-truncate">{t.chatWorkspaceBoardDropToPin}</span>}
          </div>
        </section>

        <div className="kv-workspace-lanes custom-scrollbar" role="region" aria-label={t.chatWorkspaceBoard} tabIndex={0}>
          {LANES.map(({ status, label, icon: Icon }) => {
            const laneCards = cards.filter(card => card.status === status).sort((a, b) => Number(b.pinned) - Number(a.pinned))
            return <section key={status} className="kv-workspace-lane" aria-label={t[label]} data-status={status}
              data-drop-active={over === status || undefined} {...dropHandlers(status)}>
              <div className="kv-workspace-lane-heading">
                <Icon size={15} aria-hidden="true" /><h3>{t[label]}</h3><span className="kv-workspace-count">{laneCards.length}</span>
              </div>
              <div className="kv-workspace-lane-cards custom-scrollbar">{laneCards.map(renderCard)}</div>
            </section>
          })}
        </div>
      </>}
    </div>
  )
}
