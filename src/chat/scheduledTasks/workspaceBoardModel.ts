import type {
  WorkspaceBoardConfig,
  WorkspaceBoardConversation,
  WorkspaceBoardEntry,
  WorkspaceBoardItemPatch,
  WorkspaceBoardSnapshot,
  WorkspaceStatusColorId,
  WorkspaceStatusDefinition,
  WorkspaceStatusIconId,
} from '../../api/workspaceBoardContracts'
import type { i18n, Lang } from '../../components/i18n'
import type { ChatProject, ConversationListItem } from '../types'

export const WORKSPACE_BOARD_COLUMN_WIDTH_DEFAULT = 304
export const WORKSPACE_BOARD_COLUMN_WIDTH_MIN = 240
export const WORKSPACE_BOARD_COLUMN_WIDTH_MAX = 520
export const WORKSPACE_BOARD_COLUMN_WIDTH_STEP = 20
export const DEFAULT_WORKSPACE_STATUS_ID = 'in-progress'
export const LEGACY_STORAGE_PREFIX = 'kivio.workspace-board.v1.'
export const FALLBACK_CONFIG_STORAGE_KEY = 'kivio.workspace-board.v2.config'
export const FALLBACK_ITEMS_STORAGE_KEY = 'kivio.workspace-board.v2.items'

export const STATUS_COLOR_IDS: readonly WorkspaceStatusColorId[] = [
  'neutral',
  'blue',
  'sky',
  'violet',
  'amber',
  'emerald',
  'rose',
  'zinc',
]

export const STATUS_ICON_IDS: readonly WorkspaceStatusIconId[] = [
  'circle',
  'circle-dot',
  'circle-dashed',
  'circle-ellipsis',
  'git-pull-request',
  'timer',
  'flag',
  'circle-alert',
  'circle-pause',
  'circle-play',
  'circle-check',
  'ban',
]

export const DEFAULT_WORKSPACE_STATUSES: readonly WorkspaceStatusDefinition[] = [
  { id: 'todo', label: '', color: 'neutral', icon: 'circle' },
  { id: 'in-progress', label: '', color: 'amber', icon: 'circle-dot' },
  { id: 'in-review', label: '', color: 'violet', icon: 'git-pull-request' },
  { id: 'done', label: '', color: 'emerald', icon: 'circle-check' },
]

export function createDefaultBoardConfig(): WorkspaceBoardConfig {
  return {
    statuses: DEFAULT_WORKSPACE_STATUSES.map(item => ({ ...item })),
    columnWidth: WORKSPACE_BOARD_COLUMN_WIDTH_DEFAULT,
    sortBy: 'recent',
    showArchived: false,
    hideEmptyWorkspaces: false,
  }
}

export function clampBoardColumnWidth(width: number): number {
  if (!Number.isFinite(width)) return WORKSPACE_BOARD_COLUMN_WIDTH_DEFAULT
  return Math.min(WORKSPACE_BOARD_COLUMN_WIDTH_MAX, Math.max(WORKSPACE_BOARD_COLUMN_WIDTH_MIN, Math.round(width)))
}

export function resolveStatusLabel(
  status: WorkspaceStatusDefinition,
  t: (typeof i18n)[Lang],
): string {
  const custom = status.label.trim()
  if (custom) return custom
  switch (status.id) {
    case 'todo': return t.chatWorkspaceBoardTodo
    case 'in-progress': return t.chatWorkspaceBoardInProgress
    case 'in-review': return t.chatWorkspaceBoardInReview
    case 'done':
    case 'completed':
      return t.chatWorkspaceBoardDone
    default:
      return status.id
  }
}

export function resolveDefaultStatusId(statuses: readonly WorkspaceStatusDefinition[]): string {
  if (statuses.some(item => item.id === DEFAULT_WORKSPACE_STATUS_ID)) {
    return DEFAULT_WORKSPACE_STATUS_ID
  }
  return statuses[0]?.id ?? DEFAULT_WORKSPACE_STATUS_ID
}

export function resolveWorkspaceStatusId(
  raw: string | null | undefined,
  statuses: readonly WorkspaceStatusDefinition[],
): string {
  const normalized = raw === 'completed' ? 'done' : raw
  if (normalized && statuses.some(item => item.id === normalized)) {
    return normalized
  }
  return resolveDefaultStatusId(statuses)
}

export function makeUniqueStatusId(
  seed: string,
  statuses: readonly WorkspaceStatusDefinition[],
): string {
  const slug = seed
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_]+/g, '-')
    .replace(/^-+|-+$/g, '') || 'status'
  const existing = new Set(statuses.map(item => item.id))
  if (!existing.has(slug)) return slug
  for (let index = 2; index < 200; index++) {
    const candidate = `${slug}-${index}`
    if (!existing.has(candidate)) return candidate
  }
  return `status-${Date.now().toString(36)}`
}

export function shortenHomePath(path: string): string {
  const unixMatch = path.match(/^\/Users\/[^/]+(\/.*)?$/) ?? path.match(/^\/home\/[^/]+(\/.*)?$/)
  if (unixMatch) {
    return `~${unixMatch[1] ?? ''}`
  }
  const winMatch = path.match(/^[A-Za-z]:\\Users\\[^\\]+(\\.*)?$/)
  if (winMatch) {
    return `~${(winMatch[1] ?? '').replaceAll('\\', '/')}`
  }
  return path
}

export function formatBoardRelativeTime(
  unixSeconds: number,
  lang: Lang,
  nowMs = Date.now(),
): string {
  if (!unixSeconds || unixSeconds <= 0) return ''
  const diffSec = Math.max(0, Math.floor(nowMs / 1000) - unixSeconds)
  if (diffSec < 60) return lang === 'zh' ? '刚刚' : 'now'
  const mins = Math.floor(diffSec / 60)
  if (mins < 60) return `${mins}m`
  const hours = Math.floor(mins / 60)
  if (hours < 24) return `${hours}h`
  const days = Math.floor(hours / 24)
  if (days < 14) return `${days}d`
  const date = new Date(unixSeconds * 1000)
  const month = String(date.getMonth() + 1).padStart(2, '0')
  const day = String(date.getDate()).padStart(2, '0')
  return `${month}-${day}`
}

export function conversationAgentPresentation(conversation: WorkspaceBoardConversation): {
  agentIconId: string
  modelLabel: string
} {
  const runtime = conversation.agentRuntime
  if (runtime?.kind === 'external' && runtime.externalAgentId) {
    const cli = runtime.externalAgentId.trim()
    const extModel = runtime.externalModel?.trim()
    return {
      agentIconId: cli || 'kivio',
      modelLabel: extModel || cli,
    }
  }
  return {
    agentIconId: 'kivio',
    modelLabel: conversation.model.trim(),
  }
}

export function workspacePrimaryTitle(workspace: WorkspaceBoardEntry): string {
  const alias = workspace.displayName?.trim()
  if (alias) return alias
  if (workspace.isRoot) return workspace.projectName
  return workspace.branch?.trim() || workspace.projectName
}

export interface LaneProjection {
  status: WorkspaceStatusDefinition
  totalCount: number
  items: WorkspaceBoardEntry[]
}

export interface BoardProjectionResult {
  lanes: LaneProjection[]
  totalVisibleCount: number
  matchingCount: number
  pinnedCount: number
  archivedCount: number
  isFilteringByQuery: boolean
}

function compareWorkspaceNames(a: WorkspaceBoardEntry, b: WorkspaceBoardEntry): number {
  return workspacePrimaryTitle(a).localeCompare(workspacePrimaryTitle(b), undefined, { numeric: true })
    || a.path.localeCompare(b.path)
}

function sortLaneWorkspaces(
  items: WorkspaceBoardEntry[],
  sortBy: WorkspaceBoardConfig['sortBy'],
): void {
  if (sortBy === 'manual') {
    items.sort((a, b) => {
      const rankA = a.manualOrder ?? a.lastActivityAt
      const rankB = b.manualOrder ?? b.lastActivityAt
      return rankB - rankA || compareWorkspaceNames(a, b)
    })
    return
  }
  items.sort((a, b) => (
    Number(b.pinned) - Number(a.pinned)
    || b.lastActivityAt - a.lastActivityAt
    || compareWorkspaceNames(a, b)
  ))
}

export function projectBoardLanes({
  workspaces,
  config,
  query,
  projectId,
  pinnedOnly,
}: {
  workspaces: readonly WorkspaceBoardEntry[]
  config: WorkspaceBoardConfig
  query: string
  projectId: string
  pinnedOnly: boolean
}): BoardProjectionResult {
  const statuses = config.statuses.length > 0 ? config.statuses : DEFAULT_WORKSPACE_STATUSES
  const needle = query.trim().toLocaleLowerCase()
  const isFilteringByQuery = needle.length > 0

  let archivedCount = 0
  let pinnedCount = 0
  let totalVisibleCount = 0
  let matchingCount = 0

  const totalByStatus = new Map<string, number>(statuses.map(s => [s.id, 0]))
  const itemsByStatus = new Map<string, WorkspaceBoardEntry[]>(statuses.map(s => [s.id, []]))

  for (const workspace of workspaces) {
    if (workspace.archived) archivedCount += 1
    if (projectId && workspace.projectId !== projectId) continue
    if (!config.showArchived && workspace.archived) continue
    if (config.hideEmptyWorkspaces && workspace.conversations.length === 0 && !workspace.pinned && workspace.changedFiles === 0) {
      continue
    }
    if (workspace.pinned) pinnedCount += 1
    if (pinnedOnly && !workspace.pinned) continue

    const resolvedStatus = resolveWorkspaceStatusId(workspace.status, statuses)
    totalVisibleCount += 1
    totalByStatus.set(resolvedStatus, (totalByStatus.get(resolvedStatus) ?? 0) + 1)

    if (!isFilteringByQuery) {
      matchingCount += 1
      itemsByStatus.get(resolvedStatus)?.push({ ...workspace, status: resolvedStatus })
      continue
    }

    const headerMatches = [
      workspace.displayName,
      workspace.projectName,
      workspace.branch,
      workspace.path,
      shortenHomePath(workspace.path),
      workspace.comment,
    ].some(text => text?.toLocaleLowerCase().includes(needle))

    if (headerMatches) {
      matchingCount += 1
      itemsByStatus.get(resolvedStatus)?.push({ ...workspace, status: resolvedStatus })
      continue
    }

    const matchedConversations = workspace.conversations.filter(item =>
      item.title.toLocaleLowerCase().includes(needle)
      || item.model.toLocaleLowerCase().includes(needle)
      || item.agentRuntime?.externalAgentId?.toLocaleLowerCase().includes(needle),
    )
    if (matchedConversations.length > 0) {
      matchingCount += 1
      itemsByStatus.get(resolvedStatus)?.push({
        ...workspace,
        status: resolvedStatus,
        conversations: matchedConversations,
      })
    }
  }

  const lanes: LaneProjection[] = statuses.map(status => {
    const items = itemsByStatus.get(status.id) ?? []
    sortLaneWorkspaces(items, config.sortBy)
    return {
      status,
      totalCount: totalByStatus.get(status.id) ?? 0,
      items,
    }
  })

  return {
    lanes,
    totalVisibleCount,
    matchingCount,
    pinnedCount,
    archivedCount,
    isFilteringByQuery,
  }
}

/**
 * 计算拖拽落点后的卡片更新集：
 * - 跨列移动且落到末尾（未指定中间槽位）时，若当前是 recent 排序，只更新 status，保持时间序；
 * - 列内重排、当前处于 manual 排序，或明确拖到某张卡片前后位置时，重算目标列卡片递减 manualOrder 并返回 `switchedToManual`。
 */
export function computeDropUpdates({
  fullLaneItems,
  draggedWorkspace,
  targetStatus,
  dropIndex,
  sortBy,
  explicitSlot,
  now = Date.now(),
}: {
  fullLaneItems: readonly WorkspaceBoardEntry[]
  draggedWorkspace: WorkspaceBoardEntry
  targetStatus: string
  dropIndex: number
  sortBy: WorkspaceBoardConfig['sortBy']
  explicitSlot: boolean
  now?: number
}): {
  patches: WorkspaceBoardItemPatch[]
  switchToManual: boolean
} {
  const sameLane = draggedWorkspace.status === targetStatus
  const writeManualOrder = sameLane || sortBy === 'manual' || explicitSlot

  if (!writeManualOrder) {
    if (sameLane) return { patches: [], switchToManual: false }
    return {
      patches: [{ id: draggedWorkspace.id, status: targetStatus }],
      switchToManual: false,
    }
  }

  const withoutDragged = fullLaneItems.filter(item => item.id !== draggedWorkspace.id)
  let adjustedIndex = dropIndex
  if (sameLane) {
    const originalIdx = fullLaneItems.findIndex(item => item.id === draggedWorkspace.id)
    if (originalIdx !== -1 && originalIdx < dropIndex) {
      adjustedIndex = Math.max(0, dropIndex - 1)
    }
  }
  const boundedIndex = Math.max(0, Math.min(withoutDragged.length, adjustedIndex))

  if (sameLane) {
    const originalIdx = fullLaneItems.findIndex(item => item.id === draggedWorkspace.id)
    if (originalIdx === boundedIndex) {
      return { patches: [], switchToManual: false }
    }
  }

  const nextOrder = [...withoutDragged]
  nextOrder.splice(boundedIndex, 0, draggedWorkspace)

  const baseOrder = now * 1000
  const patches: WorkspaceBoardItemPatch[] = nextOrder.map((item, idx) => {
    const desiredOrder = baseOrder - idx * 1000
    const patch: WorkspaceBoardItemPatch = {
      id: item.id,
      manualOrder: desiredOrder,
    }
    if (item.id === draggedWorkspace.id && !sameLane) {
      patch.status = targetStatus
    }
    return patch
  })

  return {
    patches,
    switchToManual: sortBy !== 'manual' && (sameLane || explicitSlot),
  }
}

export function readFallbackBoardConfig(): WorkspaceBoardConfig | null {
  try {
    const raw = window.localStorage.getItem(FALLBACK_CONFIG_STORAGE_KEY)
    if (!raw) return null
    const parsed = JSON.parse(raw) as Partial<WorkspaceBoardConfig>
    const defaults = createDefaultBoardConfig()
    return {
      statuses: Array.isArray(parsed.statuses) && parsed.statuses.length > 0
        ? parsed.statuses
        : defaults.statuses,
      columnWidth: typeof parsed.columnWidth === 'number'
        ? clampBoardColumnWidth(parsed.columnWidth)
        : defaults.columnWidth,
      sortBy: parsed.sortBy === 'manual' ? 'manual' : 'recent',
      showArchived: Boolean(parsed.showArchived),
      hideEmptyWorkspaces: Boolean(parsed.hideEmptyWorkspaces),
    }
  } catch {
    return null
  }
}

export function writeFallbackBoardConfig(config: WorkspaceBoardConfig): void {
  try {
    window.localStorage.setItem(FALLBACK_CONFIG_STORAGE_KEY, JSON.stringify(config))
  } catch {
    // Ignore storage quota errors in fallback cache.
  }
}

export function readFallbackBoardItems(): Map<string, WorkspaceBoardItemPatch> {
  const byId = new Map<string, WorkspaceBoardItemPatch>()
  for (const patch of readLegacyLocalStorageMigration()) {
    byId.set(patch.id, patch)
  }
  try {
    const raw = window.localStorage.getItem(FALLBACK_ITEMS_STORAGE_KEY)
    if (raw) {
      const parsed = JSON.parse(raw) as WorkspaceBoardItemPatch[]
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          if (item && typeof item.id === 'string' && item.id) {
            byId.set(item.id, { ...byId.get(item.id), ...item })
          }
        }
      }
    }
  } catch {
    // Ignore malformed fallback entries.
  }
  return byId
}

export function writeFallbackBoardItems(items: ReadonlyMap<string, WorkspaceBoardItemPatch>): void {
  try {
    window.localStorage.setItem(FALLBACK_ITEMS_STORAGE_KEY, JSON.stringify([...items.values()]))
  } catch {
    // Ignore storage quota errors in fallback cache.
  }
}

export function readLegacyLocalStorageMigration(): WorkspaceBoardItemPatch[] {
  const byId = new Map<string, WorkspaceBoardItemPatch>()
  try {
    const storage = window.localStorage
    const pinPrefix = `${LEGACY_STORAGE_PREFIX}pin.`
    const statusPrefix = `${LEGACY_STORAGE_PREFIX}status.`
    for (let index = 0; index < storage.length; index++) {
      const key = storage.key(index)
      if (!key) continue
      if (key.startsWith(pinPrefix)) {
        const id = key.slice(pinPrefix.length)
        if (!id) continue
        const current = byId.get(id) ?? { id }
        current.pinned = storage.getItem(key) === '1'
        byId.set(id, current)
      } else if (key.startsWith(statusPrefix)) {
        const id = key.slice(statusPrefix.length)
        const value = storage.getItem(key)
        if (!id || !value) continue
        const current = byId.get(id) ?? { id }
        current.status = value
        byId.set(id, current)
      }
    }
    const v2Raw = storage.getItem(FALLBACK_ITEMS_STORAGE_KEY)
    if (v2Raw) {
      const parsed = JSON.parse(v2Raw) as WorkspaceBoardItemPatch[]
      if (Array.isArray(parsed)) {
        for (const patch of parsed) {
          if (patch && typeof patch.id === 'string' && patch.id) {
            byId.set(patch.id, { ...byId.get(patch.id), ...patch })
          }
        }
      }
    }
  } catch {
    return []
  }
  return [...byId.values()]
}

export function clearLegacyLocalStorageMigration(): void {
  try {
    const storage = window.localStorage
    const keysToRemove: string[] = [FALLBACK_CONFIG_STORAGE_KEY, FALLBACK_ITEMS_STORAGE_KEY]
    for (let index = 0; index < storage.length; index++) {
      const key = storage.key(index)
      if (key?.startsWith(LEGACY_STORAGE_PREFIX)) keysToRemove.push(key)
    }
    for (const key of keysToRemove) storage.removeItem(key)
  } catch {
    // Ignore restricted storage environments.
  }
}

/** 纯浏览器模式或未 mock 新命令的单测回退：由已有 projects + conversations 组装同构快照。 */
export function buildBoardSnapshotFromCatalog({
  projects,
  conversations,
  config = createDefaultBoardConfig(),
  itemOverrides = new Map<string, WorkspaceBoardItemPatch>(),
}: {
  projects: readonly ChatProject[]
  conversations: readonly ConversationListItem[]
  config?: WorkspaceBoardConfig
  itemOverrides?: ReadonlyMap<string, WorkspaceBoardItemPatch>
}): WorkspaceBoardSnapshot {
  const activeProjects: ChatProject[] = []
  const roots = new Map<string, WorkspaceBoardEntry>()
  const byProjectName = new Map<string, string>()
  const worktrees = new Map<string, WorkspaceBoardEntry>()

  for (const project of projects) {
    const path = (project.root_path ?? project.rootPath)?.trim()
    if (!path) continue
    activeProjects.push(project)
    byProjectName.set(project.name, project.id)
    const id = JSON.stringify([project.id, path])
    const override = itemOverrides.get(id)
    roots.set(project.id, {
      id,
      projectId: project.id,
      projectName: project.name,
      projectColor: project.color ?? null,
      path,
      isRoot: true,
      isGitRepo: false,
      branch: null,
      headSha: null,
      detached: false,
      existsOnDisk: true,
      changedFiles: 0,
      conflictedFiles: 0,
      ahead: 0,
      behind: 0,
      status: resolveWorkspaceStatusId(override?.status, config.statuses),
      pinned: override?.pinned ?? false,
      manualOrder: override?.manualOrder ?? null,
      displayName: override?.displayName || null,
      comment: override?.comment || null,
      archived: override?.archived ?? false,
      lastActivityAt: project.updated_at ?? 0,
      conversations: [],
    })
  }

  for (const conv of conversations) {
    if (conv.archived || (conv.set_id ?? conv.setId) || (conv.bot_id ?? conv.botId)) continue
    const projectId = conv.project_id ?? conv.projectId ?? byProjectName.get(conv.folder?.trim() ?? '')
    const root = projectId ? roots.get(projectId) : undefined
    if (!root) continue

    const summary: WorkspaceBoardConversation = {
      id: conv.id,
      title: conv.title,
      providerId: conv.provider_id,
      model: conv.model,
      agentRuntime: conv.agent_runtime ?? conv.agentRuntime ?? null,
      updatedAt: conv.updated_at,
      createdAt: conv.created_at,
      messageCount: conv.message_count,
      pinned: Boolean(conv.pinned),
    }

    const wt = conv.worktree
    const wtPath = wt?.path.trim()
    if (!wt || !wtPath || wtPath === root.path) {
      root.conversations.push(summary)
      root.lastActivityAt = Math.max(root.lastActivityAt, conv.updated_at)
      continue
    }

    const id = JSON.stringify([root.projectId, wtPath])
    let entry = worktrees.get(id)
    if (!entry) {
      const override = itemOverrides.get(id)
      entry = {
        id,
        projectId: root.projectId,
        projectName: root.projectName,
        projectColor: root.projectColor,
        path: wtPath,
        isRoot: false,
        isGitRepo: true,
        branch: wt.branch || null,
        headSha: null,
        detached: false,
        existsOnDisk: true,
        changedFiles: 0,
        conflictedFiles: 0,
        ahead: 0,
        behind: 0,
        status: resolveWorkspaceStatusId(override?.status, config.statuses),
        pinned: override?.pinned ?? false,
        manualOrder: override?.manualOrder ?? null,
        displayName: override?.displayName || null,
        comment: override?.comment || null,
        archived: override?.archived ?? false,
        lastActivityAt: 0,
        conversations: [],
      }
      worktrees.set(id, entry)
    }
    entry.conversations.push(summary)
    entry.lastActivityAt = Math.max(entry.lastActivityAt, conv.updated_at)
  }

  const workspaces = [...roots.values(), ...worktrees.values()]
  for (const ws of workspaces) {
    ws.conversations.sort((a, b) => b.updatedAt - a.updatedAt)
  }
  workspaces.sort((a, b) => b.lastActivityAt - a.lastActivityAt)

  return {
    config,
    projects: activeProjects,
    workspaces,
  }
}
