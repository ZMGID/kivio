import type { ChatProject, ConversationListItem } from '../types'

export interface BoardWorkspace {
  id: string
  project: ChatProject
  path: string
  branch: string | null
  conversations: readonly ConversationListItem[]
}

export function buildBoardWorkspaces({ projects, conversations }: {
  projects: readonly ChatProject[]
  conversations: readonly ConversationListItem[]
}): BoardWorkspace[] {
  const roots = new Map<string, BoardWorkspace & { conversations: ConversationListItem[] }>()
  const byProjectName = new Map<string, string>()
  const worktrees = new Map<string, BoardWorkspace & { conversations: ConversationListItem[] }>()

  for (const project of projects) {
    const path = (project.root_path ?? project.rootPath)?.trim()
    if (!path) continue
    byProjectName.set(project.name, project.id)
    roots.set(project.id, { id: JSON.stringify([project.id, path]), project, path, branch: null, conversations: [] })
  }

  for (const conversation of conversations) {
    if (conversation.archived || (conversation.set_id ?? conversation.setId) || (conversation.bot_id ?? conversation.botId)) continue
    const projectId = conversation.project_id ?? conversation.projectId ?? byProjectName.get(conversation.folder?.trim() ?? '')
    const root = projectId ? roots.get(projectId) : undefined
    if (!root) continue

    const worktree = conversation.worktree
    const path = worktree?.path.trim()
    if (!worktree || !path || path === root.path) {
      root.conversations.push(conversation)
      continue
    }

    const id = JSON.stringify([root.project.id, path])
    let workspace = worktrees.get(id)
    if (!workspace) {
      workspace = { id, project: root.project, path, branch: worktree.branch, conversations: [] }
      worktrees.set(id, workspace)
    }
    workspace.conversations.push(conversation)
  }

  const workspaces = [...roots.values(), ...worktrees.values()]
  for (const workspace of workspaces) workspace.conversations.sort((a, b) => b.updated_at - a.updated_at)
  return workspaces.sort((a, b) => (b.conversations[0]?.updated_at ?? 0) - (a.conversations[0]?.updated_at ?? 0))
}
