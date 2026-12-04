// 按工作目录共享 Git 快照、watcher 和兜底轮询；无消费者时释放缓存。
import { useCallback, useSyncExternalStore } from 'react'
import { dockApi } from './api'
import { gitStatusSignature } from './gitReviewModel'
import type { GitDiffStat, GitDiffStatFile, GitRepoState } from '../../api/dockContracts'
import { workspaceActivity } from './workspaceActivity'

type RefreshOptions = { silent?: boolean; force?: boolean }
type Subscription = 'inactive' | 'status' | 'stats'
type SnapshotOptions = { includeDiffStat?: boolean; active?: boolean }
type Snapshot = {
  state: GitRepoState | null
  diffStat: GitDiffStat | null
  statsCurrent: boolean
  loading: boolean
  error: string
}

const EMPTY: Snapshot = { state: null, diffStat: null, statsCurrent: false, loading: false, error: '' }
const EMPTY_FILES: readonly GitDiffStatFile[] = []
const stores = new Map<string, GitSnapshotStore>()

function sameStat(left: GitDiffStat | null, right: GitDiffStat | null): boolean {
  if (left === right) return true
  if (!left || !right) return false
  return left.filesChanged === right.filesChanged && left.additions === right.additions &&
    left.deletions === right.deletions && left.files.length === right.files.length &&
    left.files.every((file, index) => {
      const other = right.files[index]
      return file.path === other.path && file.additions === other.additions && file.deletions === other.deletions
    })
}

class GitSnapshotStore {
  private snapshot = EMPTY
  private signature = gitStatusSignature(null)
  private listeners = new Map<() => void, Subscription>()
  private unsubscribe: (() => void) | null = null
  private timer: ReturnType<typeof setInterval> | null = null
  private inFlight: Promise<void> | null = null
  private pending = false
  private force = false
  private epoch = 0
  private activityRevision = -1

  constructor(private workdir: string) {}

  getSnapshot = (): Snapshot => this.snapshot

  private publish(next: Snapshot, force = false) {
    const previous = this.snapshot
    const signature = next.state === previous.state ? this.signature : gitStatusSignature(next.state)
    const state = !force && signature === this.signature ? previous.state : next.state
    const diffStat = sameStat(previous.diffStat, next.diffStat) ? previous.diffStat : next.diffStat
    if (state === previous.state && diffStat === previous.diffStat && next.statsCurrent === previous.statsCurrent &&
      next.loading === previous.loading && next.error === previous.error) return
    this.signature = signature
    this.snapshot = { ...next, state, diffStat }
    for (const listener of this.listeners.keys()) listener()
  }

  private hasActiveConsumers() {
    return [...this.listeners.values()].some(subscription => subscription !== 'inactive')
  }

  private wantsDiff() {
    return [...this.listeners.values()].includes('stats')
  }

  subscribe(listener: () => void, subscription: Subscription): () => void {
    const hadDiff = this.wantsDiff()
    this.listeners.set(listener, subscription)
    if (subscription !== 'inactive' && !this.unsubscribe) {
      this.unsubscribe = workspaceActivity.subscribe(this.workdir, (event) => {
        const force = event.revision < this.activityRevision
        this.activityRevision = event.revision
        if (event.fs || event.git || event.truncated) void this.refresh({ silent: true, force })
      })
      if (!workspaceActivity.isAvailable()) {
        this.timer = setInterval(() => void this.refresh({ silent: true }), 10_000)
      }
      void this.refresh({ silent: this.snapshot.state !== null })
    } else if (!hadDiff && subscription === 'stats' && !this.snapshot.statsCurrent) {
      // 晚挂载的 diff 徽标需要补齐统计；同轮挂载则由下方微任务合并需求。
      void this.refresh({ silent: true })
    }
    return () => {
      this.listeners.delete(listener)
      // 同轮退订/重订复用请求。隐藏面板保留其工作目录快照，停掉监听和轮询。
      queueMicrotask(() => {
        if (this.hasActiveConsumers()) return
        this.unsubscribe?.()
        this.unsubscribe = null
        if (this.timer !== null) clearInterval(this.timer)
        this.timer = null
        this.pending = false
        this.force = false
        this.epoch += 1
        this.activityRevision = -1
        if (this.listeners.size) {
          this.publish({ ...this.snapshot, statsCurrent: false, loading: false })
        } else if (stores.get(this.workdir) === this) {
          stores.delete(this.workdir)
        }
      })
    }
  }

  refresh = (options?: RefreshOptions): Promise<void> => {
    if (!this.hasActiveConsumers()) return Promise.resolve()
    if (!options?.silent) this.publish({ ...this.snapshot, loading: true })
    this.pending = true
    this.force ||= options?.force ?? false
    if (this.inFlight) return this.inFlight
    // 延迟到微任务：同轮挂载两个消费者/批量文件事件只查询一次。
    this.inFlight = Promise.resolve().then(async () => {
      try {
        while (this.pending && this.hasActiveConsumers()) {
          this.pending = false
          const force = this.force
          this.force = false
          const epoch = this.epoch
          const includeDiffStat = this.wantsDiff()
          try {
            const next = await dockApi.gitSnapshot(this.workdir, includeDiffStat)
            if (epoch !== this.epoch || !this.hasActiveConsumers()) continue
            const wantsDiff = this.wantsDiff()
            this.publish({
              state: next.state,
              // The review keeps the last per-file counts when numstat fails.
              diffStat: next.state.status === 'ready'
                ? next.diffStat ?? this.snapshot.diffStat : null,
              statsCurrent: wantsDiff && next.diffStat !== null,
              loading: this.snapshot.loading,
              error: '',
            }, force)
            // 查询途中新增了 diff 消费者，补一次完整快照。
            if (!includeDiffStat && this.wantsDiff()) this.pending = true
          } catch (error) {
            if (epoch !== this.epoch || !this.hasActiveConsumers()) continue
            this.publish({ ...this.snapshot, error: error instanceof Error ? error.message : String(error) })
          }
          // 查询途中再有事件则跑一轮尾随刷新，不并发，也不丢掉最后一次改动。
        }
      } finally {
        this.inFlight = null
        this.publish({ ...this.snapshot, loading: false })
      }
    })
    return this.inFlight
  }

  applyMutationState = (state: GitRepoState) => {
    if (!this.listeners.size) return
    this.epoch += 1
    this.publish({
      ...this.snapshot,
      state,
      diffStat: state.status === 'ready' ? this.snapshot.diffStat : null,
      statsCurrent: false,
    })
    void this.refresh({ silent: true })
  }
}

export function useGitSnapshot(workdir: string, { includeDiffStat = false, active = true }: SnapshotOptions = {}) {
  const subscription: Subscription = active ? (includeDiffStat ? 'stats' : 'status') : 'inactive'
  // 仅在 React 提交订阅时创建缓存；放弃的并发 render 不留下仓库条目。
  const subscribe = useCallback(
    (listener: () => void) => {
      if (!workdir) return () => {}
      let store = stores.get(workdir)
      if (!store) {
        store = new GitSnapshotStore(workdir)
        stores.set(workdir, store)
      }
      return store.subscribe(listener, subscription)
    },
    [workdir, subscription],
  )
  const getSnapshot = useCallback(() => stores.get(workdir)?.getSnapshot() ?? EMPTY, [workdir])
  const refresh = useCallback(
    (options?: RefreshOptions) => stores.get(workdir)?.refresh(options) ?? Promise.resolve(),
    [workdir],
  )
  const applyMutationState = useCallback((next: GitRepoState) => {
    stores.get(workdir)?.applyMutationState(next)
  }, [workdir])
  const snapshot = useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
  return {
    state: snapshot.state,
    diffStat: snapshot.statsCurrent ? snapshot.diffStat : null,
    diffFiles: snapshot.diffStat?.files ?? EMPTY_FILES,
    error: snapshot.error,
    loading: snapshot.loading,
    refresh,
    applyMutationState,
  }
}
