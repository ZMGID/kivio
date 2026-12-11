import type { EnvironmentId } from './model'
import type { ShellRepositoryIdentity } from './shellReducer'

export type ProjectGroupingMode = 'repository' | 'repository-subpath' | 'separate'

export interface GroupableEnvironmentProject {
  readonly id: string
  readonly environmentId: EnvironmentId
  readonly title: string
  readonly workspaceRoot: string
  readonly color?: string | null
  readonly hasCustomTitle?: boolean
  readonly repositoryIdentity?: ShellRepositoryIdentity | null
  readonly pinnedAt?: string | number | null
  readonly archivedAt?: string | number | null
}

/**
 * Normalizes SSH (`git@github.com:org/repo.git`), `ssh://`, and HTTPS Git remote URLs
 * into a canonical lowercase `host/path` key for cross-machine repository clustering.
 */
export function canonicalizeGitRemoteUrl(rawUrl: string): string | null {
  const trimmed = rawUrl.trim()
  if (!trimmed) return null

  // SCP-like SSH syntax: [user@]host:owner/repo(.git)
  const scpMatch = /^(?:[^@/\s]+@)?([^:/\s]+):(.+)$/.exec(trimmed)
  if (scpMatch && !trimmed.includes('://')) {
    const host = scpMatch[1]!.toLowerCase()
    const path = scpMatch[2]!.replace(/^\/+/, '').replace(/\/+$/, '').replace(/\.git$/i, '')
    return path ? `${host}/${path.toLowerCase()}` : null
  }

  try {
    const parsed = new URL(trimmed)
    const host = parsed.hostname.toLowerCase()
    const path = parsed.pathname.replace(/^\/+/, '').replace(/\/+$/, '').replace(/\.git$/i, '')
    if (!host || !path) return null
    return `${host}/${path.toLowerCase()}`
  } catch {
    return null
  }
}

/**
 * Prefers `upstream` (represented by `identity.origin?.canonicalKey` when forked, or explicit
 * `upstream` remote) over `origin` (`identity.canonicalKey`).
 */
export function repositoryGroupingKeyOf(identity: ShellRepositoryIdentity): string {
  const raw = identity.origin?.canonicalKey ?? identity.canonicalKey
  return canonicalizeGitRemoteUrl(raw) ?? raw.trim().toLowerCase()
}

export function normalizeProjectPath(rawPath: string): string {
  const trimmed = rawPath.trim()
  if (!trimmed) return ''
  const useBackslash = /^[a-zA-Z]:\\/.test(trimmed) || trimmed.startsWith('\\\\')
  if (useBackslash) {
    const cleaned = trimmed.replace(/\//g, '\\').replace(/\\+$/, '')
    return /^[a-zA-Z]:$/.test(cleaned) ? `${cleaned}\\` : cleaned.toLowerCase()
  }
  const cleaned = trimmed.replace(/\/+$/, '')
  return cleaned || '/'
}

export function deriveRepositoryRelativePath(
  project: Pick<GroupableEnvironmentProject, 'workspaceRoot' | 'repositoryIdentity'>,
): string | null {
  const rootPath = project.repositoryIdentity?.rootPath?.trim()
  if (!rootPath) return null
  const normProject = normalizeProjectPath(project.workspaceRoot)
  const normRoot = normalizeProjectPath(rootPath)
  if (!normProject || !normRoot) return null
  if (normProject === normRoot) return ''
  const sep = normRoot.includes('\\') ? '\\' : '/'
  const prefix = normRoot.endsWith(sep) ? normRoot : `${normRoot}${sep}`
  if (!normProject.startsWith(prefix)) return null
  const rel = normProject.slice(prefix.length)
  return sep === '\\' ? rel.replace(/\\/g, '/') : rel
}

export function deriveLogicalProjectKey(
  project: GroupableEnvironmentProject,
  mode: ProjectGroupingMode = 'repository-subpath',
): string {
  const physicalKey = `${project.environmentId}:${normalizeProjectPath(project.workspaceRoot)}`
  if (mode === 'separate' || !project.repositoryIdentity) {
    return physicalKey
  }
  const canonical = repositoryGroupingKeyOf(project.repositoryIdentity)
  if (!canonical || canonical.includes('\0')) return physicalKey
  if (mode === 'repository') return canonical
  const rel = deriveRepositoryRelativePath(project)
  if (!rel) return canonical
  return `${canonical}::${rel}`
}

export interface LogicalProjectGroup<
  TProject extends GroupableEnvironmentProject = GroupableEnvironmentProject,
> {
  readonly key: string
  readonly label: string
  readonly representative: TProject
  readonly members: ReadonlyArray<TProject>
  readonly environmentIds: ReadonlyArray<EnvironmentId>
  readonly isMultiEnvironment: boolean
}

export function buildCrossMachineProjectGroups<TProject extends GroupableEnvironmentProject>(
  projects: ReadonlyArray<TProject>,
  options?: {
    readonly mode?: ProjectGroupingMode
    readonly preferredEnvironmentId?: EnvironmentId | null
  },
): ReadonlyArray<LogicalProjectGroup<TProject>> {
  const mode = options?.mode ?? 'repository-subpath'
  const byKey = new Map<string, TProject[]>()

  for (const project of projects) {
    if (project.archivedAt != null) continue
    const key = deriveLogicalProjectKey(project, mode)
    const bucket = byKey.get(key)
    if (bucket) bucket.push(project)
    else byKey.set(key, [project])
  }

  const preferredEnv = options?.preferredEnvironmentId ?? null
  return Array.from(byKey.entries(), ([key, members]) => {
    const preferredMember = preferredEnv
      ? members.find((m) => m.environmentId === preferredEnv)
      : undefined
    const rootMember = members.find((m) => deriveRepositoryRelativePath(m) === '')
    const representative = preferredMember ?? rootMember ?? members[0]!
    const envIds = Array.from(new Set(members.map((m) => m.environmentId)))
    const repoDisplayName =
      representative.repositoryIdentity?.origin?.displayName ??
      representative.repositoryIdentity?.displayName ??
      representative.repositoryIdentity?.name
    const label =
      members.length > 1 && !representative.hasCustomTitle && repoDisplayName
        ? repoDisplayName
        : representative.title
    return {
      key,
      label,
      representative,
      members,
      environmentIds: envIds,
      isMultiEnvironment: envIds.length > 1,
    }
  })
}
