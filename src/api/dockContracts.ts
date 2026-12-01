// Dock 文件系统与 Git 的 Tauri 传输契约及容错 normalizer。
// 后端（src-tauri/src/dock/*）serde 输出 camelCase，但 normalizer 同时接受 snake_case。

export type DockFsEntryKind = 'file' | 'dir'

export type DockFsEntry = {
  /** 相对 workdir 的路径（POSIX 分隔符）。根目录为 ''。 */
  path: string
  kind: DockFsEntryKind
  hidden: boolean
}

export type DockFsListResult = {
  entries: DockFsEntry[]
  hasMore: boolean
}

export type DockFsSearchResult = {
  entries: DockFsEntry[]
  truncated: boolean
}

export type DockFsMutationResult = {
  path: string
  kind: DockFsEntryKind
  fromPath?: string
}

export type DockFsOpenResult = {
  path: string
  absolutePath: string
  kind: DockFsEntryKind
  mode: 'open' | 'reveal'
}

export type GitStatusEntry = {
  path: string
  oldPath?: string | null
  indexStatus: string
  worktreeStatus: string
  kind: string
  staged: boolean
  conflicted: boolean
  untracked: boolean
}

export type GitRepoState = {
  repoRoot: string
  head: string
  upstream: string | null
  ahead: number
  behind: number
  stashCount: number
  entries: GitStatusEntry[]
  status: 'ready' | 'not_repo' | 'error'
  error?: string | null
}

export type GitDiffResult = {
  baseRef: string
  headRef: string
  mode: 'branch' | 'working_tree' | string
  files: string[]
  patch: string
  stat: string
  truncated: boolean
  binaryFiles: string[]
  fileStats?: GitDiffStatFile[]
}

export type GitCommitItem = {
  sha: string
  shortSha: string
  subject: string
  authorName: string
  authorDate: string
  refs: string[]
  parents?: string[]
}

export type GitLogResult = {
  commits: GitCommitItem[]
  hasMore: boolean
}

export type GitBranchItem = {
  name: string
  current: boolean
  upstream: string | null
  ahead: number
  behind: number
}

export type GitRemoteBranchItem = {
  name: string
  remote: string
}

export type GitBranchesResult = {
  branches: GitBranchItem[]
  remotes: string[]
  remoteBranches: GitRemoteBranchItem[]
  defaultBranch: string
}

/** 状态条 diff 徽标：工作区相对 HEAD 的 numstat 汇总。 */
export type GitDiffStatFile = {
  path: string
  additions: number
  deletions: number
}

export type GitDiffStat = {
  filesChanged: number
  additions: number
  deletions: number
  files: GitDiffStatFile[]
}

export type GitSnapshot = {
  state: GitRepoState
  diffStat: GitDiffStat | null
}

/** 变更类命令统一返回：state 为操作后的全新 GitRepoState。 */
export type GitMutationResult = {
  ok: boolean
  state: GitRepoState
  stdout: string
  stderr: string
  message: string
}

export type WorkspaceActivityEvent = {
  workdir: string
  revision: number
  fs: boolean
  git: boolean
  changedPaths: string[]
  truncated: boolean
}

// ---------- 拉取请求（src-tauri/src/dock/pull_requests.rs） ----------

export type PullRequestState = 'open' | 'draft' | 'merged' | 'closed'
export type PullRequestChecks = 'success' | 'failure' | 'pending' | 'none'
export type PullRequestReviewDecision = 'approved' | 'changes_requested' | 'review_required' | ''
/** 服务端状态筛选；草稿是 open 的子集，由前端过滤。 */
export type PullRequestStateFilter = 'open' | 'merged' | 'closed' | 'all'
export type PullRequestListStatus = 'ready' | 'not_repo' | 'gh_missing' | 'gh_unauthenticated' | 'no_github_remote'

export type PullRequestLabel = { name: string; color: string }

export type LinkedPullRequest = {
  number: number
  title: string
  url: string
  watching: boolean
}

export type PullRequestItem = {
  number: number
  title: string
  url: string
  state: PullRequestState
  createdAt: string
  updatedAt: string
  additions: number
  deletions: number
  changedFiles: number
  headRef: string
  baseRef: string
  crossRepository: boolean
  author: string
  authorAvatar: string
  labels: PullRequestLabel[]
  comments: number
  checks: PullRequestChecks
  reviewDecision: PullRequestReviewDecision
  conflicting: boolean
  reviewRequested: boolean
}

export type PullRequestList = {
  status: PullRequestListStatus
  hint: string
  viewer: string
  repository: string
  repositoryUrl: string
  defaultBranch: string
  currentBranch: string
  current: PullRequestItem | null
  totalCount: number
  items: PullRequestItem[]
  endCursor: string | null
  hasMore: boolean
}

export type PullRequestCheck = {
  name: string
  workflow: string
  status: 'success' | 'failure' | 'pending' | 'skipped'
  url: string
}

export type PullRequestDetail = {
  number: number
  body: string
  checks: PullRequestCheck[]
  reviews: { author: string; state: string }[]
  files: { path: string; additions: number; deletions: number }[]
}

// ---------- normalizers ----------

type RawRecord = Record<string, unknown>

function asRecord(value: unknown): RawRecord {
  return typeof value === 'object' && value !== null ? (value as RawRecord) : {}
}

function pick<T>(record: RawRecord, camel: string, snake: string, fallback: T): T {
  const value = record[camel] ?? record[snake]
  return value === undefined || value === null ? fallback : (value as T)
}

function pickString(record: RawRecord, camel: string, snake: string, fallback = ''): string {
  const value = pick<unknown>(record, camel, snake, fallback)
  return typeof value === 'string' ? value : String(value ?? fallback)
}

function pickNumber(record: RawRecord, camel: string, snake: string, fallback = 0): number {
  const value = pick<unknown>(record, camel, snake, fallback)
  const num = Number(value)
  return Number.isFinite(num) ? num : fallback
}

function pickBoolean(record: RawRecord, camel: string, snake: string, fallback = false): boolean {
  const value = pick<unknown>(record, camel, snake, fallback)
  return value === true || value === 'true' || value === 1
}

function pickStringArray(record: RawRecord, camel: string, snake: string): string[] {
  const value = pick<unknown>(record, camel, snake, [])
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === 'string') : []
}

export function normalizeLinkedPullRequests(raw: unknown): LinkedPullRequest[] {
  if (!Array.isArray(raw)) return []
  return raw.flatMap((value: unknown) => {
    const { number, title, url, watching } = asRecord(value)
    return typeof number === 'number' && Number.isSafeInteger(number) && number > 0
      && typeof title === 'string' && typeof url === 'string' && typeof watching === 'boolean'
      ? [{ number, title, url, watching }]
      : []
  })
}

export function normalizeDockFsEntry(raw: unknown): DockFsEntry {
  const record = asRecord(raw)
  const kind = pickString(record, 'kind', 'kind', 'file')
  return {
    path: pickString(record, 'path', 'path'),
    kind: kind === 'dir' ? 'dir' : 'file',
    hidden: pickBoolean(record, 'hidden', 'hidden'),
  }
}

export function normalizeDockFsListResult(raw: unknown): DockFsListResult {
  const record = asRecord(raw)
  const entries = Array.isArray(record.entries) ? record.entries.map(normalizeDockFsEntry) : []
  return { entries, hasMore: pickBoolean(record, 'hasMore', 'has_more') }
}

export function normalizeDockFsSearchResult(raw: unknown): DockFsSearchResult {
  const record = asRecord(raw)
  const entries = Array.isArray(record.entries) ? record.entries.map(normalizeDockFsEntry) : []
  return { entries, truncated: pickBoolean(record, 'truncated', 'truncated') }
}

export function normalizeGitStatusEntry(raw: unknown): GitStatusEntry {
  const record = asRecord(raw)
  return {
    path: pickString(record, 'path', 'path'),
    oldPath: pick<string | null>(record, 'oldPath', 'old_path', null),
    indexStatus: pickString(record, 'indexStatus', 'index_status', ' '),
    worktreeStatus: pickString(record, 'worktreeStatus', 'worktree_status', ' '),
    kind: pickString(record, 'kind', 'kind', 'file'),
    staged: pickBoolean(record, 'staged', 'staged'),
    conflicted: pickBoolean(record, 'conflicted', 'conflicted'),
    untracked: pickBoolean(record, 'untracked', 'untracked'),
  }
}

export function normalizeGitRepoState(raw: unknown): GitRepoState {
  const record = asRecord(raw)
  const status = pickString(record, 'status', 'status', 'error')
  return {
    repoRoot: pickString(record, 'repoRoot', 'repo_root'),
    head: pickString(record, 'head', 'head'),
    upstream: pick<string | null>(record, 'upstream', 'upstream', null),
    ahead: pickNumber(record, 'ahead', 'ahead'),
    behind: pickNumber(record, 'behind', 'behind'),
    stashCount: pickNumber(record, 'stashCount', 'stash_count'),
    entries: Array.isArray(record.entries) ? record.entries.map(normalizeGitStatusEntry) : [],
    status: status === 'ready' || status === 'not_repo' ? status : 'error',
    error: pick<string | null>(record, 'error', 'error', null),
  }
}

export function normalizeGitDiffResult(raw: unknown): GitDiffResult {
  const record = asRecord(raw)
  return {
    baseRef: pickString(record, 'baseRef', 'base_ref'),
    headRef: pickString(record, 'headRef', 'head_ref'),
    mode: pickString(record, 'mode', 'mode', 'working_tree'),
    files: pickStringArray(record, 'files', 'files'),
    patch: pickString(record, 'patch', 'patch'),
    stat: pickString(record, 'stat', 'stat'),
    truncated: pickBoolean(record, 'truncated', 'truncated'),
    binaryFiles: pickStringArray(record, 'binaryFiles', 'binary_files'),
    fileStats: normalizeGitDiffStat({ files: record.fileStats ?? record.file_stats }).files,
  }
}

export function normalizeGitCommitItem(raw: unknown): GitCommitItem {
  const record = asRecord(raw)
  return {
    sha: pickString(record, 'sha', 'sha'),
    shortSha: pickString(record, 'shortSha', 'short_sha'),
    subject: pickString(record, 'subject', 'subject'),
    authorName: pickString(record, 'authorName', 'author_name'),
    authorDate: pickString(record, 'authorDate', 'author_date'),
    refs: pickStringArray(record, 'refs', 'refs'),
    parents: pickStringArray(record, 'parents', 'parents'),
  }
}

export function normalizeGitLogResult(raw: unknown): GitLogResult {
  const record = asRecord(raw)
  return {
    commits: Array.isArray(record.commits) ? record.commits.map(normalizeGitCommitItem) : [],
    hasMore: pickBoolean(record, 'hasMore', 'has_more'),
  }
}

export function normalizeGitBranchItem(raw: unknown): GitBranchItem {
  const record = asRecord(raw)
  return {
    name: pickString(record, 'name', 'name'),
    current: pickBoolean(record, 'current', 'current'),
    upstream: pick<string | null>(record, 'upstream', 'upstream', null),
    ahead: pickNumber(record, 'ahead', 'ahead'),
    behind: pickNumber(record, 'behind', 'behind'),
  }
}

export function normalizeGitBranchesResult(raw: unknown): GitBranchesResult {
  const record = asRecord(raw)
  return {
    branches: Array.isArray(record.branches) ? record.branches.map(normalizeGitBranchItem) : [],
    remotes: pickStringArray(record, 'remotes', 'remotes'),
    remoteBranches: (() => {
      const raw = record.remoteBranches ?? record.remote_branches
      return Array.isArray(raw) ? raw.map((item) => {
        const entry = asRecord(item)
        return { name: pickString(entry, 'name', 'name'), remote: pickString(entry, 'remote', 'remote') }
      }) : []
    })(),
    defaultBranch: pickString(record, 'defaultBranch', 'default_branch'),
  }
}

export function normalizeGitDiffStat(raw: unknown): GitDiffStat {
  const record = asRecord(raw)
  const files = Array.isArray(record.files) ? record.files : []
  return {
    filesChanged: pickNumber(record, 'filesChanged', 'files_changed'),
    additions: pickNumber(record, 'additions', 'additions'),
    deletions: pickNumber(record, 'deletions', 'deletions'),
    files: files.map((item) => {
      const file = asRecord(item)
      return {
        path: pickString(file, 'path', 'path'),
        additions: pickNumber(file, 'additions', 'additions'),
        deletions: pickNumber(file, 'deletions', 'deletions'),
      }
    }),
  }
}

export function normalizeGitMutationResult(raw: unknown): GitMutationResult {
  const record = asRecord(raw)
  return {
    ok: pickBoolean(record, 'ok', 'ok'),
    state: normalizeGitRepoState(record.state),
    stdout: pickString(record, 'stdout', 'stdout'),
    stderr: pickString(record, 'stderr', 'stderr'),
    message: pickString(record, 'message', 'message'),
  }
}

export function normalizeWorkspaceActivityEvent(raw: unknown): WorkspaceActivityEvent {
  const record = asRecord(raw)
  return {
    workdir: pickString(record, 'workdir', 'workdir'),
    revision: pickNumber(record, 'revision', 'revision'),
    fs: pickBoolean(record, 'fs', 'fs'),
    git: pickBoolean(record, 'git', 'git'),
    changedPaths: pickStringArray(record, 'changedPaths', 'changed_paths'),
    truncated: pickBoolean(record, 'truncated', 'truncated'),
  }
}

function oneOf<T extends string>(value: string, allowed: readonly T[], fallback: T): T {
  return (allowed as readonly string[]).includes(value) ? (value as T) : fallback
}

function asArray(value: unknown): unknown[] {
  return Array.isArray(value) ? value : []
}

export function normalizePullRequestItem(raw: unknown): PullRequestItem {
  const record = asRecord(raw)
  return {
    number: pickNumber(record, 'number', 'number'),
    title: pickString(record, 'title', 'title'),
    url: pickString(record, 'url', 'url'),
    state: oneOf(pickString(record, 'state', 'state'), ['open', 'draft', 'merged', 'closed'], 'open'),
    createdAt: pickString(record, 'createdAt', 'created_at'),
    updatedAt: pickString(record, 'updatedAt', 'updated_at'),
    additions: pickNumber(record, 'additions', 'additions'),
    deletions: pickNumber(record, 'deletions', 'deletions'),
    changedFiles: pickNumber(record, 'changedFiles', 'changed_files'),
    headRef: pickString(record, 'headRef', 'head_ref'),
    baseRef: pickString(record, 'baseRef', 'base_ref'),
    crossRepository: pickBoolean(record, 'crossRepository', 'cross_repository'),
    author: pickString(record, 'author', 'author'),
    authorAvatar: pickString(record, 'authorAvatar', 'author_avatar'),
    labels: asArray(record.labels).map((item) => {
      const label = asRecord(item)
      return { name: pickString(label, 'name', 'name'), color: pickString(label, 'color', 'color') }
    }),
    comments: pickNumber(record, 'comments', 'comments'),
    checks: oneOf(pickString(record, 'checks', 'checks'), ['success', 'failure', 'pending', 'none'], 'none'),
    reviewDecision: oneOf(
      pickString(record, 'reviewDecision', 'review_decision'),
      ['approved', 'changes_requested', 'review_required', ''],
      '',
    ),
    conflicting: pickBoolean(record, 'conflicting', 'conflicting'),
    reviewRequested: pickBoolean(record, 'reviewRequested', 'review_requested'),
  }
}

export function normalizePullRequestList(raw: unknown): PullRequestList {
  const record = asRecord(raw)
  const current = record.current
  return {
    status: oneOf(
      pickString(record, 'status', 'status'),
      ['ready', 'not_repo', 'gh_missing', 'gh_unauthenticated', 'no_github_remote'],
      'not_repo',
    ),
    hint: pickString(record, 'hint', 'hint'),
    viewer: pickString(record, 'viewer', 'viewer'),
    repository: pickString(record, 'repository', 'repository'),
    repositoryUrl: pickString(record, 'repositoryUrl', 'repository_url'),
    defaultBranch: pickString(record, 'defaultBranch', 'default_branch'),
    currentBranch: pickString(record, 'currentBranch', 'current_branch'),
    current: current ? normalizePullRequestItem(current) : null,
    totalCount: pickNumber(record, 'totalCount', 'total_count'),
    items: asArray(record.items).map(normalizePullRequestItem),
    endCursor: pick<string | null>(record, 'endCursor', 'end_cursor', null),
    hasMore: pickBoolean(record, 'hasMore', 'has_more'),
  }
}

export function normalizePullRequestDetail(raw: unknown): PullRequestDetail {
  const record = asRecord(raw)
  return {
    number: pickNumber(record, 'number', 'number'),
    body: pickString(record, 'body', 'body'),
    checks: asArray(record.checks).map((item) => {
      const check = asRecord(item)
      return {
        name: pickString(check, 'name', 'name'),
        workflow: pickString(check, 'workflow', 'workflow'),
        status: oneOf(pickString(check, 'status', 'status'), ['success', 'failure', 'pending', 'skipped'], 'pending'),
        url: pickString(check, 'url', 'url'),
      }
    }),
    reviews: asArray(record.reviews).map((item) => {
      const review = asRecord(item)
      return { author: pickString(review, 'author', 'author'), state: pickString(review, 'state', 'state') }
    }),
    files: asArray(record.files).map((item) => {
      const file = asRecord(item)
      return {
        path: pickString(file, 'path', 'path'),
        additions: pickNumber(file, 'additions', 'additions'),
        deletions: pickNumber(file, 'deletions', 'deletions'),
      }
    }),
  }
}
