import { useEffect, useState } from 'react'
import { ErrorNotice } from '../../components/AppNotice'
import { Button } from '../../components/Button'
import { useT } from '../../components/i18n'
import { chatApi } from '../api'
import type { RunInteractionSnapshot } from '../runInteractionInbox'
import type { ChatProject } from '../types'
import { WorkspaceBoard } from './WorkspaceBoard'
import { buildBoardWorkspaces, type BoardWorkspace } from './workspaceBoardModel'

export function WorkspaceBoardPanel({ refreshKey, activeConversationIds, waitingConversations, onOpenConversation, onNewProjectChat }: {
  refreshKey: number
  activeConversationIds: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  onOpenConversation: (id: string) => void
  onNewProjectChat: (project: ChatProject) => void
}) {
  const t = useT()
  const [workspaces, setWorkspaces] = useState<BoardWorkspace[] | null>(null)
  const [error, setError] = useState('')
  const [retry, setRetry] = useState(0)
  const reload = () => setRetry(value => value + 1)

  useEffect(() => {
    let disposed = false
    setError('')
    // Read indexed summaries in one snapshot so worktrees with older chats stay visible.
    void Promise.all([chatApi.getProjects(), chatApi.getConversations(0, Number.MAX_SAFE_INTEGER)])
      .then(([projects, conversations]) => {
        if (!disposed) setWorkspaces(buildBoardWorkspaces({ projects, conversations }))
      })
      .catch(err => { if (!disposed) setError(String(err)) })
    return () => { disposed = true }
  }, [refreshKey, retry])

  return <>
    <ErrorNotice
      message={error ? `${t.chatWorkspaceBoardLoadFailed}\n${error}` : null}
      actionLabel={workspaces !== null ? t.chatRetry : undefined}
      onAction={reload}
    />
    {workspaces === null && error ? <div className="kv-workspace-empty">
      <div>{t.chatWorkspaceBoardLoadFailed}</div>
      <Button onClick={reload}>{t.chatRetry}</Button>
    </div> : <WorkspaceBoard
      workspaces={workspaces ?? []}
      activeConversationIds={activeConversationIds}
      waitingConversations={waitingConversations}
      loading={workspaces === null}
      onOpenConversation={onOpenConversation}
      onNewProjectChat={onNewProjectChat}
    />}
  </>
}
