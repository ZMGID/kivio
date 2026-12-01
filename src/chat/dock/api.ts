// Right Dock API 调用封装。模式镜像 src/chat/api.ts：
// Tauri 运行时走 invoke，纯浏览器（npm run dev:ui）返回空树 / not_repo mock，保证预览不炸。
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { api } from '../../api/tauri'
import { isTauriRuntime } from '../utils'
import {
  normalizeDockFsListResult,
  normalizeDockFsSearchResult,
  normalizeGitBranchesResult,
  normalizeGitDiffResult,
  normalizeGitDiffStat,
  normalizeGitLogResult,
  normalizeGitMutationResult,
  normalizeGitRepoState,
  normalizeLinkedPullRequests,
  normalizePullRequestDetail,
  normalizePullRequestList,
  type DockFsEntryKind,
  type DockFsListResult,
  type DockFsMutationResult,
  type DockFsOpenResult,
  type DockFsSearchResult,
  type GitBranchesResult,
  type GitDiffResult,
  type GitDiffStat,
  type GitLogResult,
  type GitMutationResult,
  type GitRepoState,
  type GitSnapshot,
  type LinkedPullRequest,
  type PullRequestDetail,
  type PullRequestList,
  type PullRequestStateFilter,
} from '../../api/dockContracts'

const MOCK_NOT_REPO: GitRepoState = {
  repoRoot: '',
  head: '',
  upstream: null,
  ahead: 0,
  behind: 0,
  stashCount: 0,
  entries: [],
  status: 'not_repo',
  error: null,
}

const MOCK_EMPTY_DIFF: GitDiffResult = {
  baseRef: '',
  headRef: '',
  mode: 'working_tree',
  files: [],
  patch: '',
  stat: '',
  truncated: false,
  binaryFiles: [],
}

const MOCK_MUTATION: GitMutationResult = {
  ok: false,
  state: MOCK_NOT_REPO,
  stdout: '',
  stderr: '',
  message: 'Dock requires the desktop app',
}

// A full object ID identifies immutable content. Symbolic refs and worktree diffs always go to Git.
const commitDiffs = new Map<string, Promise<GitDiffResult>>()
const MAX_COMMIT_DIFFS = 24
const MAX_DIFF_CHARS = 384 * 1024

export const dockApi = {
  async projectIcon(workdir: string): Promise<string | null> {
    if (!isTauriRuntime()) return null
    return invoke<string | null>('dock_project_icon', { workdir })
  },

  /** 解析当前会话/项目的有效工作目录。 */
  async resolveCwd(conversationId: string | null | undefined, projectId?: string | null): Promise<string> {
    if (!isTauriRuntime()) return ''
    return invoke<string>('dock_resolve_cwd', {
      conversationId: conversationId ?? null,
      projectId: projectId ?? null,
    })
  },

  async fsList(
    workdir: string,
    path = '',
    maxResults = 1000,
    showHidden = false,
  ): Promise<DockFsListResult> {
    if (!isTauriRuntime()) return { entries: [], hasMore: false }
    const raw = await invoke('dock_fs_list', { workdir, path, maxResults, showHidden })
    return normalizeDockFsListResult(raw)
  },

  async fsSearch(
    workdir: string,
    query: string,
    maxResults = 200,
    showHidden = false,
  ): Promise<DockFsSearchResult> {
    if (!isTauriRuntime()) return { entries: [], truncated: false }
    const raw = await invoke('dock_fs_search', { workdir, query, maxResults, showHidden })
    return normalizeDockFsSearchResult(raw)
  },

  async fsCreate(workdir: string, path: string, kind: DockFsEntryKind): Promise<DockFsMutationResult> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<DockFsMutationResult>('dock_fs_create', { workdir, path, kind })
  },

  /** 读取文本文件内容（查看器；后端限 1MiB、拒绝二进制）。 */
  async fsRead(workdir: string, path: string): Promise<{ path: string; content: string; size: number }> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<{ path: string; content: string; size: number }>('dock_fs_read', { workdir, path })
  },

  /** 覆写已存在的文本文件（查看器编辑保存）。 */
  async fsWrite(workdir: string, path: string, content: string): Promise<DockFsMutationResult> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<DockFsMutationResult>('dock_fs_write', { workdir, path, content })
  },

  async fsRename(workdir: string, fromPath: string, toPath: string): Promise<DockFsMutationResult> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<DockFsMutationResult>('dock_fs_rename', { workdir, fromPath, toPath })
  },

  /** 拖拽移动：条目移入另一目录（toDir 空串 = 根），文件名不变。 */
  async fsMove(workdir: string, fromPath: string, toDir: string): Promise<{ path: string; kind: string }> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<{ path: string; kind: string }>('dock_fs_move', { workdir, fromPath, toDir })
  },

  async fsDelete(workdir: string, path: string): Promise<DockFsMutationResult> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<DockFsMutationResult>('dock_fs_delete', { workdir, path })
  },

  async fsOpenPath(workdir: string, path: string, mode: 'open' | 'reveal'): Promise<DockFsOpenResult> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    return invoke<DockFsOpenResult>('dock_fs_open_path', { workdir, path, mode })
  },

  /** PATH 或常规安装目录中可用的编辑器 id（vscode / cursor / zed / windsurf）。 */
  async availableEditors(): Promise<string[]> {
    if (!isTauriRuntime()) return []
    return invoke<string[]>('dock_available_editors')
  },

  async openInEditor(workdir: string, editor: string): Promise<void> {
    if (!isTauriRuntime()) throw new Error('Dock requires the desktop app')
    await invoke('dock_open_in_editor', { workdir, editor })
  },

  /** 整体替换监听目标集。 */
  async workspaceWatchSet(workdirs: string[]): Promise<void> {
    if (!isTauriRuntime()) return
    await invoke('dock_workspace_watch_set', { workdirs })
  },

  // ---- 终端面板（PTY 会话）----

  async terminalCreate(workdir: string, cols: number, rows: number): Promise<{ sessionId: string }> {
    if (!isTauriRuntime()) throw new Error('Terminal requires the desktop app')
    return invoke<{ sessionId: string }>('dock_terminal_create', { workdir, cols, rows })
  },

  async terminalWrite(sessionId: string, data: string): Promise<void> {
    if (!isTauriRuntime()) return
    await invoke('dock_terminal_write', { sessionId, data })
  },

  async terminalResize(sessionId: string, cols: number, rows: number): Promise<void> {
    if (!isTauriRuntime()) return
    await invoke('dock_terminal_resize', { sessionId, cols, rows })
  },

  async terminalClose(sessionId: string): Promise<void> {
    if (!isTauriRuntime()) return
    await invoke('dock_terminal_close', { sessionId })
  },

  async gitStatus(workdir: string): Promise<GitRepoState> {
    if (!isTauriRuntime()) return MOCK_NOT_REPO
    const raw = await invoke('dock_git_status', { workdir })
    return normalizeGitRepoState(raw)
  },

  async gitSnapshot(workdir: string, includeDiffStat = false): Promise<GitSnapshot> {
    if (!isTauriRuntime()) return { state: MOCK_NOT_REPO, diffStat: null }
    return api.dockGitSnapshot(workdir, includeDiffStat)
  },

  async gitDiff(
    workdir: string,
    mode: 'branch' | 'working_tree' = 'working_tree',
    path?: string,
  ): Promise<GitDiffResult> {
    if (!isTauriRuntime()) return MOCK_EMPTY_DIFF
    const raw = await invoke('dock_git_diff', { workdir, mode, path: path ?? null })
    return normalizeGitDiffResult(raw)
  },

  async gitLog(workdir: string, limit = 50, skip = 0, allBranches = true): Promise<GitLogResult> {
    if (!isTauriRuntime()) return { commits: [], hasMore: false }
    const raw = await invoke('dock_git_log', { workdir, limit, skip, allBranches })
    return normalizeGitLogResult(raw)
  },

  async gitCommitDiff(workdir: string, commit: string, path?: string): Promise<GitDiffResult> {
    if (!isTauriRuntime()) return MOCK_EMPTY_DIFF
    const read = () => invoke('dock_git_commit_diff', { workdir, commit, path: path ?? null }).then(normalizeGitDiffResult)
    if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(commit)) return read()

    const key = JSON.stringify([workdir, commit, path])
    const hit = commitDiffs.get(key)
    if (hit) {
      commitDiffs.delete(key)
      commitDiffs.set(key, hit)
      return hit
    }
    const request = read().then(diff => {
      // Include the file list and stats, which can be large even when the patch was truncated.
      if (commitDiffs.get(key) === request && (diff.patch.length > MAX_DIFF_CHARS || JSON.stringify(diff).length > MAX_DIFF_CHARS)) {
        commitDiffs.delete(key)
      }
      return diff
    }, error => {
      if (commitDiffs.get(key) === request) commitDiffs.delete(key)
      throw error
    })
    if (commitDiffs.size >= MAX_COMMIT_DIFFS) commitDiffs.delete(commitDiffs.keys().next().value!)
    commitDiffs.set(key, request)
    return request
  },

  async gitBranches(workdir: string): Promise<GitBranchesResult> {
    if (!isTauriRuntime()) return { branches: [], remotes: [], remoteBranches: [], defaultBranch: '' }
    const raw = await invoke('dock_git_branches', { workdir })
    return normalizeGitBranchesResult(raw)
  },

  async gitDiffStat(workdir: string): Promise<GitDiffStat> {
    if (!isTauriRuntime()) return { filesChanged: 0, additions: 0, deletions: 0, files: [] }
    const raw = await invoke('dock_git_diff_stat', { workdir })
    return normalizeGitDiffStat(raw)
  },

  // ---- 变更类（均返回 { ok, state, stdout, stderr, message }）----

  async gitStage(workdir: string, path: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_stage', { workdir, path }))
  },

  async gitStageAll(workdir: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_stage_all', { workdir }))
  },

  async gitUnstage(workdir: string, path: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_unstage', { workdir, path }))
  },

  async gitUnstageAll(workdir: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_unstage_all', { workdir }))
  },

  async gitDiscard(workdir: string, path: string, oldPath?: string | null): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_discard', { workdir, path, oldPath: oldPath ?? null }))
  },

  async gitDiscardAll(workdir: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_discard_all', { workdir }))
  },

  async gitCommit(workdir: string, message: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_commit', { workdir, message }))
  },

  async gitPush(workdir: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_push', { workdir }))
  },

  async gitPull(workdir: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_pull', { workdir }))
  },

  /** GitHub CLI 是否已安装并登录；ready 时 account 为登录账号。 */
  async gitPublishReadiness(workdir: string): Promise<{ ready: boolean; account: string; hint: string }> {
    if (!isTauriRuntime()) return { ready: false, account: '', hint: '' }
    return invoke('dock_git_publish_readiness', { workdir })
  },

  /** 用 gh 新建远程仓库、设为 origin 并推送当前分支。 */
  async gitPublish(workdir: string, repository: string, isPrivate: boolean): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_publish', { workdir, repository, private: isPrivate }))
  },

  async gitSwitchBranch(workdir: string, branch: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_switch_branch', { workdir, branch }))
  },

  async gitCreateBranch(workdir: string, branch: string, startPoint?: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_create_branch', { workdir, branch, startPoint: startPoint ?? null }))
  },

  async gitInit(workdir: string, branch?: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_init', { workdir, branch: branch ?? null }))
  },

  async gitAddToGitignore(workdir: string, path: string): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_git_add_to_gitignore', { workdir, path }))
  },

  // ---- 拉取请求（GitHub CLI）----

  /** 一页 PR；不带 after 时同时返回当前分支的 PR。gh 不可用等情况通过 status 表达，不抛错。 */
  async pullRequests(workdir: string, state: PullRequestStateFilter, after?: string | null): Promise<PullRequestList> {
    if (!isTauriRuntime()) return normalizePullRequestList({ status: 'not_repo' })
    return normalizePullRequestList(await invoke('dock_pr_list', { workdir, state, after: after ?? null }))
  },

  async linkedPullRequests(conversationId: string): Promise<LinkedPullRequest[]> {
    if (!isTauriRuntime()) return []
    return normalizeLinkedPullRequests(await invoke('dock_pr_links', { conversationId }))
  },

  async onLinkedPullRequestsChanged(handler: (conversationId: string) => void): Promise<() => void> {
    if (!isTauriRuntime()) return () => {}
    return listen<unknown>('dock-pr-links-changed', ({ payload }) => {
      if (typeof payload === 'string') handler(payload)
    })
  },

  async pullRequestDetail(workdir: string, number: number, conversationId?: string): Promise<PullRequestDetail> {
    if (!isTauriRuntime()) throw new Error('Pull requests require the desktop app')
    return normalizePullRequestDetail(await invoke('dock_pr_detail', { workdir, number, conversationId }))
  },

  async pullRequestCheckout(workdir: string, number: number): Promise<GitMutationResult> {
    if (!isTauriRuntime()) return MOCK_MUTATION
    return normalizeGitMutationResult(await invoke('dock_pr_checkout', { workdir, number }))
  },

  /** 为当前分支创建 PR；远端缺分支或有未推送提交时后端先推送。返回新 PR 链接。 */
  async pullRequestCreate(
    workdir: string,
    input: { title: string; body: string; base: string; draft: boolean },
  ): Promise<{ url: string }> {
    if (!isTauriRuntime()) throw new Error('Pull requests require the desktop app')
    return invoke<{ url: string }>('dock_pr_create', { workdir, ...input })
  },
}
