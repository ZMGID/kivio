import type { AgentRuntimeConfig } from './externalCliSettings'

export type WorkspaceStatusColorId =
  | 'neutral'
  | 'blue'
  | 'sky'
  | 'violet'
  | 'amber'
  | 'emerald'
  | 'rose'
  | 'zinc'

export type WorkspaceStatusIconId =
  | 'circle'
  | 'circle-dot'
  | 'circle-dashed'
  | 'circle-ellipsis'
  | 'git-pull-request'
  | 'timer'
  | 'flag'
  | 'circle-alert'
  | 'circle-pause'
  | 'circle-play'
  | 'circle-check'
  | 'ban'

export interface WorkspaceStatusDefinition {
  id: string
  /** 内置列未改名时为空字符串，前端按当前语言展示；重命名或新建列存实际文本。 */
  label: string
  color: WorkspaceStatusColorId | string
  icon: WorkspaceStatusIconId | string
}

export type WorkspaceBoardSortBy = 'recent' | 'manual'

export interface WorkspaceBoardConfig {
  statuses: WorkspaceStatusDefinition[]
  columnWidth: number
  sortBy: WorkspaceBoardSortBy
  showArchived: boolean
  hideEmptyWorkspaces: boolean
}

export interface WorkspaceBoardConfigPatch {
  statuses?: WorkspaceStatusDefinition[]
  columnWidth?: number
  sortBy?: WorkspaceBoardSortBy
  showArchived?: boolean
  hideEmptyWorkspaces?: boolean
}

export interface WorkspaceBoardItemPatch {
  id: string
  status?: string
  pinned?: boolean
  manualOrder?: number
  /** 传 `""` 清除自定义名称。 */
  displayName?: string
  /** 传 `""` 清除备注。 */
  comment?: string
  archived?: boolean
}

export interface WorkspaceBoardProjectRef {
  id: string
  name: string
  description?: string | null
  color?: string | null
  root_path?: string | null
  rootPath?: string | null
  created_at: number
  updated_at: number
}

export interface WorkspaceBoardConversation {
  id: string
  title: string
  providerId: string
  model: string
  agentRuntime?: AgentRuntimeConfig | null
  updatedAt: number
  createdAt: number
  messageCount: number
  pinned: boolean
}

export interface WorkspaceBoardEntry {
  id: string
  projectId: string
  projectName: string
  projectColor?: string | null
  path: string
  isRoot: boolean
  isGitRepo: boolean
  branch?: string | null
  headSha?: string | null
  detached: boolean
  existsOnDisk: boolean
  changedFiles: number
  conflictedFiles: number
  ahead: number
  behind: number
  status: string
  pinned: boolean
  manualOrder?: number | null
  displayName?: string | null
  comment?: string | null
  archived: boolean
  lastActivityAt: number
  conversations: WorkspaceBoardConversation[]
}

export interface WorkspaceBoardSnapshot {
  config: WorkspaceBoardConfig
  projects: WorkspaceBoardProjectRef[]
  workspaces: WorkspaceBoardEntry[]
}

export interface WorkspaceBoardSnapshotResponse extends WorkspaceBoardSnapshot {
  cachedGit?: WorkspaceBoardEntry[]
}

export interface CreateBoardWorkspaceInput {
  projectId: string
  mode: 'new_worktree' | 'existing_worktree' | 'root'
  status?: string
  worktreePath?: string
  baseBranch?: string
  branchName?: string
  displayName?: string
  comment?: string
  openChat?: boolean
}

export interface CreateBoardWorkspaceResult {
  workspaceId: string
  path: string
  branch?: string | null
  conversationId?: string | null
  warnings?: string[]
}
