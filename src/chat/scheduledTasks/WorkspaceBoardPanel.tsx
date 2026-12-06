import { useCallback, useEffect, useRef, useState } from 'react'
import { api, isTauriRuntime } from '../../api/tauri'
import type {
  CreateBoardWorkspaceInput,
  CreateBoardWorkspaceResult,
  WorkspaceBoardConfigPatch,
  WorkspaceBoardItemPatch,
  WorkspaceBoardSnapshot,
} from '../../api/workspaceBoardContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { notifyError } from '../../components/appNoticeStore'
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
  readLegacyLocalStorageMigration,
  resolveWorkspaceStatusId,
} from './workspaceBoardModel'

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

function canUseBackendBoardApi(): boolean {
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
  const [error, setError] = useState('')
  const [retry, setRetry] = useState(0)
  const loadGenRef = useRef(0)
  const migratedRef = useRef(false)
  const fallbackConfigRef = useRef(createDefaultBoardConfig())
  const fallbackItemsRef = useRef<Map<string, WorkspaceBoardItemPatch>>(new Map())

  const reload = useCallback(() => setRetry(value => value + 1), [])

  const loadSnapshot = useCallback(async () => {
    const gen = ++loadGenRef.current
    setError('')
    try {
      if (canUseBackendBoardApi()) {
        if (!migratedRef.current) {
          migratedRef.current = true
          const legacyPatches = readLegacyLocalStorageMigration()
          if (legacyPatches.length > 0 && typeof api.workspaceBoardUpdateItems === 'function') {
            await api.workspaceBoardUpdateItems(legacyPatches)
            clearLegacyLocalStorageMigration()
          }
        }
        const next = await api.workspaceBoardSnapshot()
        if (gen === loadGenRef.current) setSnapshot(next)
        return
      }

      if (!migratedRef.current) {
        migratedRef.current = true
        for (const patch of readLegacyLocalStorageMigration()) {
          fallbackItemsRef.current.set(patch.id, { ...fallbackItemsRef.current.get(patch.id), ...patch })
        }
      }
      const [projects, conversations] = await Promise.all([
        chatApi.getProjects(),
        chatApi.getConversations(0, Number.MAX_SAFE_INTEGER),
      ])
      if (gen !== loadGenRef.current) return
      setSnapshot(buildBoardSnapshotFromCatalog({
        projects,
        conversations,
        config: fallbackConfigRef.current,
        itemOverrides: fallbackItemsRef.current,
      }))
    } catch (err) {
      if (gen === loadGenRef.current) setError(String(err))
    }
  }, [])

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

  const handleUpdateConfig = useCallback(async (patch: WorkspaceBoardConfigPatch) => {
    let previous: WorkspaceBoardSnapshot | null = null
    setSnapshot(current => {
      previous = current
      return current ? applyOptimisticConfigPatch(current, patch) : current
    })
    if (!canUseBackendBoardApi()) {
      if (previous) {
        fallbackConfigRef.current = applyOptimisticConfigPatch(previous, patch).config
      }
      return
    }
    try {
      const updatedConfig = await api.workspaceBoardUpdateConfig(patch)
      setSnapshot(current => current ? { ...current, config: updatedConfig } : current)
    } catch (err) {
      if (previous) setSnapshot(previous)
      notifyError(`${t.chatWorkspaceBoardSaveFailed}\n${String(err)}`)
    }
  }, [t.chatWorkspaceBoardSaveFailed])

  const handleUpdateItems = useCallback(async (updates: WorkspaceBoardItemPatch[]) => {
    if (!updates.length) return
    let previous: WorkspaceBoardSnapshot | null = null
    setSnapshot(current => {
      previous = current
      return current ? applyOptimisticItemPatches(current, updates) : current
    })
    if (!canUseBackendBoardApi()) {
      for (const patch of updates) {
        const existing = fallbackItemsRef.current.get(patch.id) ?? { id: patch.id }
        fallbackItemsRef.current.set(patch.id, { ...existing, ...patch })
      }
      return
    }
    try {
      await api.workspaceBoardUpdateItems(updates)
    } catch (err) {
      if (previous) setSnapshot(previous)
      notifyError(`${t.chatWorkspaceBoardSaveFailed}\n${String(err)}`)
    }
  }, [t.chatWorkspaceBoardSaveFailed])

  const handleCreateWorkspace = useCallback(async (
    input: CreateBoardWorkspaceInput,
  ): Promise<CreateBoardWorkspaceResult | null> => {
    if (!canUseBackendBoardApi()) {
      const project = snapshot?.projects.find(item => item.id === input.projectId)
      if (project && input.openChat !== false) {
        onNewProjectChat(project as ChatProject)
      }
      return null
    }
    try {
      const result = await api.workspaceBoardCreateWorkspace(input)
      await loadSnapshot()
      if (result.conversationId && input.openChat !== false) {
        onOpenConversation(result.conversationId)
      }
      return result
    } catch (err) {
      notifyError(String(err))
      return null
    }
  }, [loadSnapshot, onNewProjectChat, onOpenConversation, snapshot?.projects])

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
      loading={snapshot === null}
      onOpenConversation={onOpenConversation}
      onNewProjectChat={onNewProjectChat}
      onUpdateConfig={handleUpdateConfig}
      onUpdateItems={handleUpdateItems}
      onCreateWorkspace={handleCreateWorkspace}
    />}
  </>
}
