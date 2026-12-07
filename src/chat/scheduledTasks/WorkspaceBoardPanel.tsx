import { useCallback, useEffect, useRef, useState } from 'react'
import { api, isTauriRuntime } from '../../api/tauri'
import type {
  CreateBoardWorkspaceInput,
  CreateBoardWorkspaceResult,
  WorkspaceBoardConfigPatch,
  WorkspaceBoardEntry,
  WorkspaceBoardItemPatch,
  WorkspaceBoardSnapshot,
} from '../../api/workspaceBoardContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { notifyError, publishNotice } from '../../components/appNoticeStore'
import { Button } from '../../components/Button'
import { useT } from '../../components/i18n'
import { chatApi } from '../api'
import { dockApi } from '../dock/api'
import { useTauriEvent } from '../hooks/useTauriEvent'
import type { RunInteractionSnapshot } from '../runInteractionInbox'
import type { ChatProject } from '../types'
import { WorkspaceBoard } from './WorkspaceBoard'
import {
  buildBoardSnapshotFromCatalog,
  clampBoardColumnWidth,
  clearLegacyLocalStorageMigration,
  createDefaultBoardConfig,
  readFallbackBoardConfig,
  readFallbackBoardItems,
  readLegacyLocalStorageMigration,
  resolveWorkspaceStatusId,
  writeFallbackBoardConfig,
  writeFallbackBoardItems,
} from './workspaceBoardModel'

function isMissingWorkspaceBoardCommand(err: unknown): boolean {
  return /\bCommand\s+workspace_board_\w+\s+not\s+found\b/i.test(String(err))
}

function applyOptimisticConfigPatch(
  snapshot: WorkspaceBoardSnapshot,
  patch: WorkspaceBoardConfigPatch,
): WorkspaceBoardSnapshot {
  const prevStatuses = snapshot.config.statuses
  const nextStatuses = patch.statuses ?? prevStatuses
  const nextConfig = {
    ...snapshot.config,
    ...(patch.statuses ? { statuses: patch.statuses } : {}),
    ...(patch.columnWidth !== undefined ? { columnWidth: clampBoardColumnWidth(patch.columnWidth) } : {}),
    ...(patch.sortBy ? { sortBy: patch.sortBy } : {}),
    ...(patch.showArchived !== undefined ? { showArchived: patch.showArchived } : {}),
    ...(patch.hideEmptyWorkspaces !== undefined ? { hideEmptyWorkspaces: patch.hideEmptyWorkspaces } : {}),
  }

  if (!patch.statuses) {
    return { ...snapshot, config: nextConfig }
  }

  const nextIdSet = new Set(nextStatuses.map(item => item.id))
  const fallbackByRemoved = new Map<string, string>()
  prevStatuses.forEach((oldStatus, oldIdx) => {
    if (!nextIdSet.has(oldStatus.id)) {
      const fallback = nextStatuses[Math.min(oldIdx, Math.max(0, nextStatuses.length - 1))]?.id
      if (fallback) fallbackByRemoved.set(oldStatus.id, fallback)
    }
  })

  const workspaces = snapshot.workspaces.map(ws => {
    const migrated = fallbackByRemoved.get(ws.status)
    return {
      ...ws,
      status: resolveWorkspaceStatusId(migrated ?? ws.status, nextStatuses),
    }
  })

  return {
    ...snapshot,
    config: nextConfig,
    workspaces,
  }
}

function applyOptimisticItemPatches(
  snapshot: WorkspaceBoardSnapshot,
  updates: readonly WorkspaceBoardItemPatch[],
): WorkspaceBoardSnapshot {
  if (!updates.length) return snapshot
  const byId = new Map(updates.map(item => [item.id, item]))
  const nowSec = Math.floor(Date.now() / 1000)
  return {
    ...snapshot,
    workspaces: snapshot.workspaces.map(ws => {
      const patch = byId.get(ws.id)
      if (!patch) return ws
      return {
        ...ws,
        status: patch.status !== undefined
          ? resolveWorkspaceStatusId(patch.status, snapshot.config.statuses)
          : ws.status,
        pinned: patch.pinned !== undefined ? patch.pinned : ws.pinned,
        manualOrder: patch.manualOrder !== undefined ? patch.manualOrder : ws.manualOrder,
        displayName: patch.displayName !== undefined ? (patch.displayName.trim() || null) : ws.displayName,
        comment: patch.comment !== undefined ? (patch.comment.trim() || null) : ws.comment,
        archived: patch.archived !== undefined ? patch.archived : ws.archived,
        lastActivityAt: Math.max(ws.lastActivityAt, nowSec),
      }
    }),
  }
}

function withGitStatus(workspace: WorkspaceBoardEntry, git: WorkspaceBoardEntry): WorkspaceBoardEntry {
  return {
    ...workspace,
    isGitRepo: git.isGitRepo,
    branch: git.branch,
    headSha: git.headSha,
    detached: git.detached,
    existsOnDisk: git.existsOnDisk,
    changedFiles: git.changedFiles,
    conflictedFiles: git.conflictedFiles,
    ahead: git.ahead,
    behind: git.behind,
  }
}

function hasBackendBoardCandidate(): boolean {
  if (isTauriRuntime()) return true
  const fn = api.workspaceBoardSnapshot as unknown as { mock?: unknown } | undefined
  return Boolean(fn && typeof fn === 'function' && 'mock' in fn)
}

export function WorkspaceBoardPanel({
  refreshKey,
  activeConversationIds,
  waitingConversations,
  onOpenConversation,
  onNewProjectChat,
}: {
  refreshKey: number
  activeConversationIds: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  onOpenConversation: (id: string) => void
  onNewProjectChat: (project: ChatProject) => void
}) {
  const t = useT()
  const [snapshot, setSnapshot] = useState<WorkspaceBoardSnapshot | null>(null)
  const [availableEditors, setAvailableEditors] = useState<readonly string[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [retry, setRetry] = useState(0)
  const loadGenRef = useRef(0)
  const migratedRef = useRef(false)
  const backendUnsupportedRef = useRef(false)
  const fallbackConfigRef = useRef(readFallbackBoardConfig() ?? createDefaultBoardConfig())
  const fallbackItemsRef = useRef<Map<string, WorkspaceBoardItemPatch>>(readFallbackBoardItems())

  const reload = useCallback(() => setRetry(value => value + 1), [])

  const loadFallbackCatalogSnapshot = useCallback(async (gen: number) => {
    fallbackConfigRef.current = readFallbackBoardConfig() ?? fallbackConfigRef.current
    fallbackItemsRef.current = readFallbackBoardItems()
    const build = (
      projects: Awaited<ReturnType<typeof chatApi.getProjects>>,
      conversations: Awaited<ReturnType<typeof chatApi.getConversations>>,
    ) => buildBoardSnapshotFromCatalog({
      projects,
      conversations,
      config: fallbackConfigRef.current,
      itemOverrides: fallbackItemsRef.current,
    })
    const [projects, conversations] = await Promise.all([
      chatApi.getProjects().then(projects => {
        if (gen === loadGenRef.current) setSnapshot(current => current ?? build(projects, []))
        return projects
      }),
      chatApi.getConversations(0, Number.MAX_SAFE_INTEGER),
    ])
    if (gen !== loadGenRef.current) return
    const base = build(projects, conversations)
    setSnapshot(base)
    if (!isTauriRuntime()) return

    await Promise.allSettled(base.workspaces.map(async ({ id, path }) => {
      const state = await dockApi.gitStatus(path)
      if (state.status !== 'ready' || gen !== loadGenRef.current) return
      const detached = state.head === '(detached)' || !state.head
      const trackedChanged = state.entries.filter(entry => !entry.untracked).length
      const conflicted = state.entries.filter(entry => entry.conflicted).length
      setSnapshot(current => current && {
        ...current,
        workspaces: current.workspaces.map(ws => ws.id === id ? {
          ...ws,
          isGitRepo: true,
          branch: detached ? ws.branch : state.head,
          detached,
          changedFiles: trackedChanged,
          conflictedFiles: conflicted,
          ahead: state.ahead,
          behind: state.behind,
        } : ws),
      })
    }))
  }, [])

  const loadSnapshot = useCallback(async () => {
    const gen = ++loadGenRef.current
    setError('')
    setLoading(true)
    try {
      if (hasBackendBoardCandidate() && !backendUnsupportedRef.current) {
        try {
          if (!migratedRef.current) {
            const legacyConfig = readFallbackBoardConfig()
            const legacyPatches = readLegacyLocalStorageMigration()
            if (legacyConfig && typeof api.workspaceBoardUpdateConfig === 'function') {
              await api.workspaceBoardUpdateConfig(legacyConfig)
            }
            if (legacyPatches.length > 0 && typeof api.workspaceBoardUpdateItems === 'function') {
              await api.workspaceBoardUpdateItems(legacyPatches)
            }
            migratedRef.current = true
          }
          const { cachedGit = [], ...next } = await api.workspaceBoardSnapshot()
          clearLegacyLocalStorageMigration()
          if (gen !== loadGenRef.current) return
          const catalog = new Map(next.workspaces.map(ws => [ws.id, ws]))
          const cachedById = new Map(cachedGit.map(ws => [ws.id, ws]))
          // Restore Git details before scanning and keep already visible cards during refresh.
          setSnapshot(current => {
            const previousWorkspaces = current?.workspaces ?? []
            const retainedProjects = new Set(previousWorkspaces
              .filter(ws => ws.isRoot && catalog.has(ws.id))
              .map(ws => ws.projectId))
            const previous = new Map(previousWorkspaces
              .filter(ws => retainedProjects.has(ws.projectId))
              .map(ws => [ws.id, ws]))
            return {
              ...next,
              workspaces: [
                ...next.workspaces.map(ws => {
                  const prior = previous.get(ws.id) ?? cachedById.get(ws.id)
                  return prior ? { ...withGitStatus(ws, prior), existsOnDisk: ws.existsOnDisk } : ws
                }),
                ...cachedGit.filter(ws => !catalog.has(ws.id)),
                ...previousWorkspaces.filter(ws => retainedProjects.has(ws.projectId)
                  && !catalog.has(ws.id) && !cachedById.has(ws.id) && ws.conversations.length === 0),
              ],
            }
          })

          await Promise.allSettled(next.projects.map(async project => {
            const discovered = await api.workspaceBoardProjectGit(project.id)
            if (gen !== loadGenRef.current) return
            const root = discovered.find(ws => ws.isRoot)
            if (root && !catalog.has(root.id)) return
            const byId = new Map(discovered.map(ws => [ws.id, ws]))
            setSnapshot(current => current && {
              ...current,
              workspaces: [
                ...current.workspaces.flatMap(ws => {
                  if (ws.projectId !== project.id) return [ws]
                  const base = catalog.get(ws.id)
                  return base ? [withGitStatus(ws, byId.get(ws.id) ?? base)] : []
                }),
                ...discovered.filter(ws => !catalog.has(ws.id)),
              ],
            })
          }))
          return
        } catch (err) {
          if (!isMissingWorkspaceBoardCommand(err)) throw err
          // 热重载场景：前端已加载新版本而宿主二进制尚未重启编译，无缝降级到既有项目/对话/Git 命令。
          backendUnsupportedRef.current = true
        }
      }

      await loadFallbackCatalogSnapshot(gen)
    } catch (err) {
      if (gen === loadGenRef.current) setError(String(err))
    } finally {
      if (gen === loadGenRef.current) setLoading(false)
    }
  }, [loadFallbackCatalogSnapshot])

  useEffect(() => {
    void loadSnapshot()
    return () => { loadGenRef.current += 1 }
  }, [loadSnapshot, refreshKey, retry])

  useTauriEvent(api.onWorkspaceBoardChanged, () => {
    void loadSnapshot()
  }, [loadSnapshot])

  useEffect(() => {
    let cancelled = false
    void dockApi.availableEditors()
      .then(list => { if (!cancelled) setAvailableEditors(list) })
      .catch(() => {})
    return () => { cancelled = true }
  }, [])

  const persistFallbackConfig = useCallback((next: WorkspaceBoardSnapshot) => {
    fallbackConfigRef.current = next.config
    writeFallbackBoardConfig(next.config)
  }, [])

  const persistFallbackItems = useCallback((updates: readonly WorkspaceBoardItemPatch[]) => {
    for (const patch of updates) {
      const existing = fallbackItemsRef.current.get(patch.id) ?? { id: patch.id }
      fallbackItemsRef.current.set(patch.id, { ...existing, ...patch })
    }
    writeFallbackBoardItems(fallbackItemsRef.current)
  }, [])

  const handleUpdateConfig = useCallback(async (patch: WorkspaceBoardConfigPatch) => {
    let previous: WorkspaceBoardSnapshot | null = null
    let optimisticNext: WorkspaceBoardSnapshot | null = null
    setSnapshot(current => {
      previous = current
      optimisticNext = current ? applyOptimisticConfigPatch(current, patch) : current
      return optimisticNext
    })
    if (!hasBackendBoardCandidate() || backendUnsupportedRef.current) {
      if (optimisticNext) persistFallbackConfig(optimisticNext)
      return
    }
    try {
      const updatedConfig = await api.workspaceBoardUpdateConfig(patch)
      setSnapshot(current => current ? { ...current, config: updatedConfig } : current)
    } catch (err) {
      if (isMissingWorkspaceBoardCommand(err)) {
        backendUnsupportedRef.current = true
        if (optimisticNext) persistFallbackConfig(optimisticNext)
        return
      }
      if (previous) setSnapshot(previous)
      notifyError(`${t.chatWorkspaceBoardSaveFailed}\n${String(err)}`)
    }
  }, [persistFallbackConfig, t.chatWorkspaceBoardSaveFailed])

  const handleUpdateItems = useCallback(async (updates: WorkspaceBoardItemPatch[]) => {
    if (!updates.length) return
    let previous: WorkspaceBoardSnapshot | null = null
    setSnapshot(current => {
      previous = current
      return current ? applyOptimisticItemPatches(current, updates) : current
    })
    if (!hasBackendBoardCandidate() || backendUnsupportedRef.current) {
      persistFallbackItems(updates)
      return
    }
    try {
      await api.workspaceBoardUpdateItems(updates)
    } catch (err) {
      if (isMissingWorkspaceBoardCommand(err)) {
        backendUnsupportedRef.current = true
        persistFallbackItems(updates)
        return
      }
      if (previous) setSnapshot(previous)
      notifyError(`${t.chatWorkspaceBoardSaveFailed}\n${String(err)}`)
    }
  }, [persistFallbackItems, t.chatWorkspaceBoardSaveFailed])

  const handleCreateWorkspace = useCallback(async (
    input: CreateBoardWorkspaceInput,
  ): Promise<CreateBoardWorkspaceResult | null> => {
    if (hasBackendBoardCandidate() && !backendUnsupportedRef.current) {
      try {
        const result = await api.workspaceBoardCreateWorkspace(input)
        void loadSnapshot()
        if (result.warnings?.length) {
          publishNotice({
            id: `workspace-created-${result.workspaceId}`,
            tone: 'warning',
            message: `${t.chatWorkspaceBoardCreatedWithWarnings}\n${result.path}\n${result.warnings.join('\n')}`,
          })
        }
        if (result.conversationId && input.openChat !== false) {
          onOpenConversation(result.conversationId)
        }
        return result
      } catch (err) {
        if (!isMissingWorkspaceBoardCommand(err)) {
          notifyError(String(err))
          return null
        }
        backendUnsupportedRef.current = true
      }
    }

    const project = snapshot?.projects.find(item => item.id === input.projectId)
    if (!project) return null

    if (input.mode === 'new_worktree' && isTauriRuntime()) {
      try {
        let conv = await chatApi.createConversation(undefined, undefined, project.name, project.id)
        conv = await chatApi.createConversationWorktree(conv.id, input.baseBranch)
        const wtPath = conv.worktree?.path ?? (project.root_path ?? project.rootPath ?? '')
        const wsId = JSON.stringify([project.id, wtPath])
        persistFallbackItems([{
          id: wsId,
          status: input.status,
          displayName: input.displayName,
        }])
        void loadSnapshot()
        if (input.openChat !== false) onOpenConversation(conv.id)
        return {
          workspaceId: wsId,
          path: wtPath,
          branch: conv.worktree?.branch ?? null,
          conversationId: conv.id,
        }
      } catch (err) {
        notifyError(String(err))
        return null
      }
    }

    if (input.openChat !== false) {
      onNewProjectChat(project as ChatProject)
    }
    return {
      workspaceId: JSON.stringify([project.id, project.root_path ?? project.rootPath ?? '']),
      path: project.root_path ?? project.rootPath ?? '',
    }
  }, [loadSnapshot, onNewProjectChat, onOpenConversation, persistFallbackItems, snapshot?.projects, t.chatWorkspaceBoardCreatedWithWarnings])

  const effectiveSnapshot = snapshot ?? {
    config: createDefaultBoardConfig(),
    projects: [],
    workspaces: [],
  }

  return <>
    <ErrorNotice
      message={error ? `${t.chatWorkspaceBoardLoadFailed}\n${error}` : null}
      actionLabel={snapshot !== null ? t.chatRetry : undefined}
      onAction={reload}
    />
    {snapshot === null && error ? <div className="kv-workspace-empty">
      <div>{t.chatWorkspaceBoardLoadFailed}</div>
      <Button onClick={reload}>{t.chatRetry}</Button>
    </div> : <WorkspaceBoard
      snapshot={effectiveSnapshot}
      availableEditors={availableEditors}
      activeConversationIds={activeConversationIds}
      waitingConversations={waitingConversations}
      loading={loading}
      onOpenConversation={onOpenConversation}
      onNewProjectChat={onNewProjectChat}
      onUpdateConfig={handleUpdateConfig}
      onUpdateItems={handleUpdateItems}
      onCreateWorkspace={handleCreateWorkspace}
    />}
  </>
}
