export interface ShellRepositoryOrigin {
  readonly canonicalKey: string
  readonly remoteUrl?: string | null
  readonly displayName?: string | null
}

export interface ShellRepositoryIdentity {
  readonly canonicalKey: string
  readonly rootPath?: string | null
  readonly displayName?: string | null
  readonly name?: string | null
  readonly owner?: string | null
  readonly remoteName?: string | null
  readonly remoteUrl?: string | null
  readonly origin?: ShellRepositoryOrigin | null
}

export interface ShellProjectRow {
  readonly id: string
  readonly name: string
  readonly title?: string
  readonly hasCustomTitle?: boolean
  readonly workspaceRoot: string
  readonly color?: string | null
  readonly repositoryIdentity?: ShellRepositoryIdentity | null
  readonly isScratch?: boolean
  readonly pinnedAt?: string | number | null
  readonly archivedAt?: string | number | null
  readonly createdAt?: string | number
  readonly updatedAt?: string | number
}

export interface ShellSetRow {
  readonly id: string
  readonly name: string
  readonly color?: string | null
  readonly defaultAssistantId?: string | null
  readonly updatedAt?: string | number
}

export interface ShellBotRow {
  readonly id: string
  readonly slug?: string
  readonly name: string
  readonly avatar?: string | null
  readonly color?: string | null
  readonly paused?: boolean
  readonly homeConversationId?: string | null
  readonly needsYouCount?: number
  readonly runningCount?: number
  readonly updatedAt?: string | number
}

export interface ShellThreadLineage {
  readonly rootThreadId: string
  readonly parentThreadId: string | null
  readonly relationshipToParent?: 'subagent' | 'delegation' | 'fork' | string | null
}

export interface ShellThreadRow {
  readonly id: string
  readonly projectId?: string | null
  readonly setId?: string | null
  readonly botId?: string | null
  readonly title: string
  readonly preview?: string
  readonly status?: 'idle' | 'running' | 'preparing' | 'settled' | 'completed' | 'failed' | string
  readonly providerId?: string
  readonly model?: string
  readonly pinned?: boolean
  readonly pinnedAt?: string | number | null
  readonly unread?: boolean
  readonly archived?: boolean
  readonly archivedAt?: string | number | null
  readonly settledAt?: string | number | null
  readonly createdAt: string | number
  readonly updatedAt: string | number
  readonly lineage?: ShellThreadLineage | null
  readonly subagentState?: 'running' | 'idle' | 'parked' | 'aborted' | null
}

export type ShellThreadPatch = Partial<Omit<ShellThreadRow, 'id'>>

export interface ShellOlderSettledSummary {
  readonly before?: string | number | null
  readonly asOfSequence?: number
  readonly counts: Readonly<Record<string, number>>
}

export interface ShellSnapshot {
  readonly snapshotSequence: number
  readonly schemaVersion?: number
  readonly projects: ReadonlyArray<ShellProjectRow>
  readonly sets: ReadonlyArray<ShellSetRow>
  readonly bots: ReadonlyArray<ShellBotRow>
  readonly threads: ReadonlyArray<ShellThreadRow>
  readonly archivedThreads: ReadonlyArray<ShellThreadRow>
  readonly olderSettled?: ShellOlderSettledSummary
}

export type ShellDirtyAggregateChange =
  | { readonly entity: 'project'; readonly id: string; readonly row: ShellProjectRow | null }
  | { readonly entity: 'set'; readonly id: string; readonly row: ShellSetRow | null }
  | { readonly entity: 'bot'; readonly id: string; readonly row: ShellBotRow | null }
  | {
      readonly entity: 'thread'
      readonly id: string
      readonly location?: 'active' | 'archived'
      readonly row: ShellThreadRow | null
    }

export type ShellStreamDeltaEvent =
  | { readonly kind: 'cursor'; readonly sequence: number }
  | { readonly kind: 'project.updated'; readonly sequence: number; readonly project: ShellProjectRow }
  | { readonly kind: 'project.removed'; readonly sequence: number; readonly projectId: string }
  | { readonly kind: 'set.updated'; readonly sequence: number; readonly set: ShellSetRow }
  | { readonly kind: 'set.removed'; readonly sequence: number; readonly setId: string }
  | { readonly kind: 'bot.updated'; readonly sequence: number; readonly bot: ShellBotRow }
  | { readonly kind: 'bot.removed'; readonly sequence: number; readonly botId: string }
  | {
      readonly kind: 'thread.updated'
      readonly sequence: number
      readonly location: 'active' | 'archived'
      readonly thread: ShellThreadRow
    }
  | {
      readonly kind: 'thread.patched'
      readonly sequence: number
      readonly location: 'active' | 'archived'
      readonly threadId: string
      readonly patch: ShellThreadPatch
    }
  | { readonly kind: 'thread.removed'; readonly sequence: number; readonly threadId: string }
  | {
      /** Tier 2 (`ShellChangeLog` <= 50 dirty aggregate rows) catch-up batch. */
      readonly kind: 'changes'
      readonly sequence: number
      readonly changes: ReadonlyArray<ShellDirtyAggregateChange>
    }

export type ShellStreamItem =
  | ShellStreamDeltaEvent
  | {
      readonly kind: 'snapshot'
      readonly snapshot: ShellSnapshot
      readonly resolvedRepositoryIdentityRoots?: ReadonlyArray<string>
    }
  | { readonly kind: 'synchronized'; readonly throughSequence?: number }
  | { readonly kind: 'snapshot-required' }

export function sameShallowJson(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true
  if (typeof left !== typeof right || left === null || right === null) return false
  if (typeof left !== 'object') return false
  if (Array.isArray(left) !== Array.isArray(right)) return false
  if (Array.isArray(left) && Array.isArray(right)) {
    if (left.length !== right.length) return false
    return left.every((item, idx) => sameShallowJson(item, right[idx]))
  }
  const leftObj = left as Record<string, unknown>
  const rightObj = right as Record<string, unknown>
  const leftKeys = Object.keys(leftObj)
  const rightKeys = Object.keys(rightObj)
  if (leftKeys.length !== rightKeys.length) return false
  return leftKeys.every(
    (key) =>
      Object.prototype.hasOwnProperty.call(rightObj, key) &&
      sameShallowJson(leftObj[key], rightObj[key]),
  )
}

function retainProjectRepositoryIdentity(
  previous: ShellProjectRow | undefined,
  next: ShellProjectRow,
): ShellProjectRow {
  if (
    next.repositoryIdentity == null &&
    previous?.repositoryIdentity != null &&
    previous.workspaceRoot === next.workspaceRoot
  ) {
    return { ...next, repositoryIdentity: previous.repositoryIdentity }
  }
  return next
}

export function mergeShellSnapshotProjects(
  previous: ShellSnapshot | null | undefined,
  next: ShellSnapshot,
  options?: { readonly resolvedRepositoryIdentityRoots: ReadonlyArray<string> },
): ShellSnapshot {
  if (!previous) return next

  if (options !== undefined) {
    const resolvedSet = new Set(options.resolvedRepositoryIdentityRoots)
    const nextById = new Map(next.projects.map((p) => [p.id, p] as const))
    const projects = previous.projects.map((project) => {
      const candidate = nextById.get(project.id)
      if (!candidate || candidate.workspaceRoot !== project.workspaceRoot) return project
      if (resolvedSet.has(project.workspaceRoot)) {
        return sameShallowJson(project.repositoryIdentity, candidate.repositoryIdentity)
          ? project
          : { ...project, repositoryIdentity: candidate.repositoryIdentity }
      }
      if (project.repositoryIdentity == null && candidate.repositoryIdentity != null) {
        return { ...project, repositoryIdentity: candidate.repositoryIdentity }
      }
      return project
    })
    return projects.every((p, idx) => p === previous.projects[idx])
      ? previous
      : { ...previous, projects }
  }

  const prevById = new Map(previous.projects.map((p) => [p.id, p] as const))
  const projects = next.projects.map((project) => {
    const prior = prevById.get(project.id)
    const merged = retainProjectRepositoryIdentity(prior, project)
    return prior !== undefined && sameShallowJson(prior, merged) ? prior : merged
  })
  const unchanged =
    projects.length === previous.projects.length &&
    projects.every((p, idx) => p === previous.projects[idx])
  return unchanged ? { ...next, projects: previous.projects } : { ...next, projects }
}

export function reuseUnchangedThreadShells(
  previous: ShellSnapshot | null,
  next: ShellSnapshot,
): ShellSnapshot {
  if (!previous || previous.threads.length === 0) return next
  const prevById = new Map(previous.threads.map((t) => [t.id, t] as const))
  let reusedAny = false
  const threads = next.threads.map((thread) => {
    const prior = prevById.get(thread.id)
    if (prior && sameShallowJson(prior, thread)) {
      if (prior !== thread) reusedAny = true
      return prior
    }
    return thread
  })
  return reusedAny ? { ...next, threads } : next
}

export function applyShellThreadPatch(
  existing: ShellThreadRow,
  patch: ShellThreadPatch,
): ShellThreadRow {
  let mutated: Record<string, unknown> | undefined
  for (const [key, value] of Object.entries(patch)) {
    if (value === undefined) continue
    mutated ??= { ...existing }
    mutated[key] = value
  }
  if (!mutated) return existing
  const candidate = mutated as unknown as ShellThreadRow
  return sameShallowJson(existing, candidate) ? existing : candidate
}

function batchCollection<T extends { readonly id: string }>(rows: ReadonlyArray<T>) {
  let byId: Map<string, T> | undefined
  let changed = false
  const ensure = () => {
    if (!byId) {
      byId = new Map()
      for (const row of rows) byId.set(row.id, row)
    }
    return byId
  }
  return {
    get: (id: string) => ensure().get(id),
    set: (row: T) => {
      const existing = ensure().get(row.id)
      if (existing && sameShallowJson(existing, row)) return
      ensure().set(row.id, row)
      changed = true
    },
    remove: (id: string) => {
      if (ensure().delete(id)) changed = true
    },
    finish: (): ReadonlyArray<T> => (changed ? Array.from(ensure().values()) : rows),
  }
}

/**
 * Applies ordered Tier 1 (`events`) and Tier 2 (`changes` <= 50 dirty rows) items to a `ShellSnapshot`.
 * Reports `missingPatchTarget: true` if a `thread.patched` event targets a row absent locally,
 * signaling the controller to request a fresh Tier 3 `snapshot`.
 */
export function applyShellStreamEventsWithStatus(
  snapshot: ShellSnapshot,
  events: ReadonlyArray<ShellStreamDeltaEvent>,
): {
  readonly snapshot: ShellSnapshot
  readonly missingPatchTarget: boolean
} {
  const projects = batchCollection(snapshot.projects ?? [])
  const sets = batchCollection(snapshot.sets ?? [])
  const bots = batchCollection(snapshot.bots ?? [])
  const threads = batchCollection(snapshot.threads ?? [])
  const archivedThreads = batchCollection(snapshot.archivedThreads ?? [])

  let sequence = snapshot.snapshotSequence
  let missingPatchTarget = false

  for (const event of events) {
    if (event.sequence <= sequence) continue

    switch (event.kind) {
      case 'cursor':
        break
      case 'project.updated':
        projects.set(retainProjectRepositoryIdentity(projects.get(event.project.id), event.project))
        break
      case 'project.removed':
        projects.remove(event.projectId)
        break
      case 'set.updated':
        sets.set(event.set)
        break
      case 'set.removed':
        sets.remove(event.setId)
        break
      case 'bot.updated':
        bots.set(event.bot)
        break
      case 'bot.removed':
        bots.remove(event.botId)
        break
      case 'thread.updated': {
        const id = event.thread.id
        if (event.location === 'active') {
          threads.set(event.thread)
        } else {
          threads.remove(id)
        }
        archivedThreads.remove(id)
        break
      }
      case 'thread.patched': {
        const id = event.threadId
        if (event.location === 'active') {
          const prev = threads.get(id)
          if (!prev) {
            missingPatchTarget = true
            break
          }
          const patched = applyShellThreadPatch(prev, event.patch)
          if (patched !== prev) threads.set(patched)
        } else {
          threads.remove(id)
        }
        archivedThreads.remove(id)
        break
      }
      case 'thread.removed':
        threads.remove(event.threadId)
        archivedThreads.remove(event.threadId)
        break
      case 'changes': {
        for (const change of event.changes) {
          switch (change.entity) {
            case 'project':
              if (change.row === null) projects.remove(change.id)
              else projects.set(retainProjectRepositoryIdentity(projects.get(change.id), change.row))
              break
            case 'set':
              if (change.row === null) sets.remove(change.id)
              else sets.set(change.row)
              break
            case 'bot':
              if (change.row === null) bots.remove(change.id)
              else bots.set(change.row)
              break
            case 'thread':
              if (change.row === null || change.location === 'archived') {
                threads.remove(change.id)
                archivedThreads.remove(change.id)
              } else {
                threads.set(change.row)
                archivedThreads.remove(change.id)
              }
              break
          }
        }
        break
      }
    }

    if (missingPatchTarget) break
    sequence = event.sequence
  }

  if (sequence === snapshot.snapshotSequence) {
    return { snapshot, missingPatchTarget }
  }

  return {
    snapshot: {
      ...snapshot,
      snapshotSequence: sequence,
      projects: projects.finish(),
      sets: sets.finish(),
      bots: bots.finish(),
      threads: threads.finish(),
      archivedThreads: archivedThreads.finish(),
    },
    missingPatchTarget,
  }
}

/**
 * Partial-Snapshot Guard:
 * The server's trimmed `ShellSnapshot` deliberately omits:
 *   1. Idle/parked subagent threads (`omitIdleSubagents`: only active subagents + wakeup ancestors are pushed),
 *   2. Settled conversations older than the newest 25 per group (`omitOlderSettled`: summarized in `olderSettled.counts`).
 *
 * Therefore, a thread's absence from `snapshot.threads` does NOT mean it was deleted on the server!
 * Only an explicit `removedAt` sequence (from `thread.removed` / `changes` with `row: null`) OR
 * an authoritative direct/family read returning `'settled-missing'` proves deletion.
 */
export function isThreadConfirmedDeletedInShell(input: {
  readonly snapshot: ShellSnapshot | null
  readonly removedAt: ReadonlyMap<string, number>
  readonly threadId: string
  readonly omitIdleSubagents?: boolean
  readonly omitOlderSettled?: boolean
  readonly directReadStatus?: 'pending' | 'found' | 'settled-missing'
}): boolean {
  if (input.directReadStatus === 'settled-missing') return true
  if (input.directReadStatus === 'found') return false
  if (input.removedAt.has(input.threadId)) return true
  if (!input.snapshot) return false

  const present =
    (input.snapshot.threads ?? []).some((t) => t.id === input.threadId) ||
    (input.snapshot.archivedThreads ?? []).some((t) => t.id === input.threadId)
  if (present) return false

  const hasOlderSettledTrimming =
    input.omitOlderSettled !== false &&
    input.snapshot.olderSettled !== undefined &&
    Object.values(input.snapshot.olderSettled.counts).some((c) => c > 0)

  if (input.omitIdleSubagents !== false || hasOlderSettledTrimming) {
    // Partial snapshot cannot prove deletion without an explicit removal delta or direct read!
    return false
  }
  return true
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function normalizeShellOlderSettled(raw: unknown): ShellOlderSettledSummary | undefined {
  if (!isPlainRecord(raw)) return undefined
  const counts: Record<string, number> = {}
  if (Array.isArray(raw.counts)) {
    for (const entry of raw.counts) {
      if (!isPlainRecord(entry)) continue
      const key =
        typeof entry.groupKey === 'string'
          ? entry.groupKey
          : typeof entry.group_key === 'string'
            ? entry.group_key
            : typeof entry.projectId === 'string'
              ? entry.projectId
              : 'unassigned'
      const count = typeof entry.count === 'number' ? entry.count : 0
      counts[key] = (counts[key] ?? 0) + count
    }
  } else if (isPlainRecord(raw.counts)) {
    for (const [key, val] of Object.entries(raw.counts)) {
      if (typeof val === 'number' && Number.isFinite(val)) {
        counts[key] = val
      }
    }
  }
  return {
    ...(typeof raw.before === 'string' || typeof raw.before === 'number' || raw.before === null
      ? { before: raw.before }
      : {}),
    ...(typeof raw.asOfSequence === 'number' ? { asOfSequence: raw.asOfSequence } : {}),
    counts,
  }
}

export function normalizeShellProjectRow(raw: unknown): ShellProjectRow {
  const rec = isPlainRecord(raw) ? raw : {}
  const id = typeof rec.id === 'string' ? rec.id : ''
  const name =
    typeof rec.name === 'string'
      ? rec.name
      : typeof rec.title === 'string'
        ? rec.title
        : id
  const workspaceRoot =
    typeof rec.workspaceRoot === 'string'
      ? rec.workspaceRoot
      : typeof rec.rootPath === 'string'
        ? rec.rootPath
        : typeof rec.root_path === 'string'
          ? rec.root_path
          : ''
  return {
    ...(rec as unknown as ShellProjectRow),
    id,
    name,
    workspaceRoot,
  }
}

export function normalizeShellThreadRow(raw: unknown): ShellThreadRow {
  const rec = isPlainRecord(raw) ? raw : {}
  const id =
    typeof rec.id === 'string'
      ? rec.id
      : typeof rec.conversationId === 'string'
        ? rec.conversationId
        : ''
  const pinned =
    typeof rec.pinned === 'boolean'
      ? rec.pinned
      : typeof rec.isPinned === 'boolean'
        ? rec.isPinned
        : undefined
  const status =
    typeof rec.status === 'string'
      ? rec.status
      : typeof rec.isRunning === 'boolean'
        ? rec.isRunning
          ? 'running'
          : 'idle'
        : undefined
  const parentId =
    typeof rec.parentConversationId === 'string'
      ? rec.parentConversationId
      : typeof rec.parentThreadId === 'string'
        ? rec.parentThreadId
        : null
  const isSubagent = rec.isSubagent === true
  const lineage: ShellThreadLineage | null | undefined = isPlainRecord(rec.lineage)
    ? (rec.lineage as unknown as ShellThreadLineage)
    : parentId || isSubagent
      ? {
          rootThreadId:
            typeof rec.rootConversationId === 'string'
              ? rec.rootConversationId
              : parentId ?? id,
          parentThreadId: parentId,
          relationshipToParent: isSubagent ? 'subagent' : 'delegation',
        }
      : undefined
  const createdAt =
    typeof rec.createdAt === 'number' || typeof rec.createdAt === 'string'
      ? rec.createdAt
      : typeof rec.updatedAt === 'number' || typeof rec.updatedAt === 'string'
        ? rec.updatedAt
        : 0
  const updatedAt =
    typeof rec.updatedAt === 'number' || typeof rec.updatedAt === 'string'
      ? rec.updatedAt
      : createdAt
  return {
    ...(rec as unknown as ShellThreadRow),
    id,
    title: typeof rec.title === 'string' ? rec.title : '',
    createdAt,
    updatedAt,
    ...(pinned !== undefined ? { pinned } : {}),
    ...(status !== undefined ? { status } : {}),
    ...(lineage !== undefined ? { lineage } : {}),
  }
}

export function normalizeShellSnapshot(raw: unknown): ShellSnapshot {
  const rec = isPlainRecord(raw) ? raw : {}
  const snapshotSequence =
    typeof rec.snapshotSequence === 'number'
      ? rec.snapshotSequence
      : typeof rec.sequence === 'number'
        ? rec.sequence
        : 0
  const rawProjects = Array.isArray(rec.projects) ? rec.projects : []
  const rawSets = Array.isArray(rec.sets) ? rec.sets : []
  const rawBots = Array.isArray(rec.bots) ? rec.bots : []
  const rawThreads = Array.isArray(rec.threads)
    ? rec.threads
    : Array.isArray(rec.conversations)
      ? rec.conversations
      : []
  const rawArchived = Array.isArray(rec.archivedThreads)
    ? rec.archivedThreads
    : Array.isArray(rec.archivedConversations)
      ? rec.archivedConversations
      : []
  const olderSettled = normalizeShellOlderSettled(rec.olderSettled)
  return {
    snapshotSequence,
    ...(typeof rec.schemaVersion === 'number' ? { schemaVersion: rec.schemaVersion } : {}),
    projects: rawProjects.map(normalizeShellProjectRow),
    sets: rawSets as ShellSetRow[],
    bots: rawBots as ShellBotRow[],
    threads: rawThreads.map(normalizeShellThreadRow),
    archivedThreads: rawArchived.map(normalizeShellThreadRow),
    ...(olderSettled !== undefined ? { olderSettled } : {}),
  }
}

export function normalizeShellResolvedChangeRow(raw: unknown): ShellDirtyAggregateChange | null {
  if (!isPlainRecord(raw)) return null
  if (
    (raw.entity === 'project' ||
      raw.entity === 'set' ||
      raw.entity === 'bot' ||
      raw.entity === 'thread') &&
    typeof raw.id === 'string'
  ) {
    if (raw.entity === 'thread' && isPlainRecord(raw.row)) {
      return {
        entity: 'thread',
        id: raw.id,
        location: raw.location === 'archived' ? 'archived' : 'active',
        row: normalizeShellThreadRow(raw.row),
      }
    }
    if (raw.entity === 'project' && isPlainRecord(raw.row)) {
      return { entity: 'project', id: raw.id, row: normalizeShellProjectRow(raw.row) }
    }
    return raw as unknown as ShellDirtyAggregateChange
  }

  const kind = typeof raw.aggregateKind === 'string' ? raw.aggregateKind : ''
  const id = typeof raw.aggregateId === 'string' ? raw.aggregateId : ''
  if (!id) return null
  const deleted = raw.deleted === true || raw.row === null || raw.row === undefined
  const rowRec = !deleted && isPlainRecord(raw.row) ? raw.row : null

  switch (kind) {
    case 'conversation':
    case 'thread': {
      const normalizedRow = rowRec ? normalizeShellThreadRow({ id, ...rowRec }) : null
      return {
        entity: 'thread',
        id,
        location: normalizedRow?.archived ? 'archived' : 'active',
        row: normalizedRow,
      }
    }
    case 'project':
      return {
        entity: 'project',
        id,
        row: rowRec ? normalizeShellProjectRow({ id, ...rowRec }) : null,
      }
    case 'set':
      return {
        entity: 'set',
        id,
        row: rowRec ? ({ id, ...rowRec } as unknown as ShellSetRow) : null,
      }
    case 'bot':
      return {
        entity: 'bot',
        id,
        row: rowRec ? ({ id, ...rowRec } as unknown as ShellBotRow) : null,
      }
    default:
      return null
  }
}

export function normalizeShellStoredEvent(raw: unknown): ShellStreamDeltaEvent | null {
  if (!isPlainRecord(raw)) return null
  if (typeof raw.kind === 'string' && typeof raw.sequence === 'number') {
    return raw as unknown as ShellStreamDeltaEvent
  }
  const sequence = typeof raw.sequence === 'number' ? raw.sequence : 0
  if (sequence <= 0) return null
  const aggregateKind = typeof raw.aggregateKind === 'string' ? raw.aggregateKind : ''
  const aggregateId = typeof raw.aggregateId === 'string' ? raw.aggregateId : ''
  const eventType = typeof raw.eventType === 'string' ? raw.eventType.toLowerCase() : ''
  const payload = raw.payload
  const payloadRec = isPlainRecord(payload) ? payload : null
  const rowRec =
    payloadRec && isPlainRecord(payloadRec.row)
      ? payloadRec.row
      : payloadRec
  const isDeleted =
    eventType.endsWith('deleted') ||
    eventType.endsWith('removed') ||
    eventType.includes('delete') ||
    eventType.includes('remove') ||
    payload === null ||
    payloadRec?.deleted === true

  switch (aggregateKind) {
    case 'conversation':
    case 'thread': {
      if (!aggregateId) return { kind: 'cursor', sequence }
      if (isDeleted) {
        return { kind: 'thread.removed', sequence, threadId: aggregateId }
      }
      const isUpsert = eventType === 'upserted' || eventType.endsWith('.upserted')
      const isFullThreadRow =
        rowRec !== null &&
        !eventType.includes('patch') &&
        typeof rowRec.title === 'string' &&
        (isUpsert || rowRec.createdAt !== undefined || rowRec.created_at !== undefined)
      if (!isFullThreadRow && rowRec) {
        const patchSource = normalizeShellThreadRow({ id: aggregateId, ...rowRec })
        const patch: ShellThreadPatch = {
          ...(typeof rowRec.title === 'string' ? { title: patchSource.title } : {}),
          ...(rowRec.status !== undefined || rowRec.isRunning !== undefined || rowRec.is_running !== undefined
            ? { status: patchSource.status }
            : {}),
          ...(rowRec.pinned !== undefined || rowRec.isPinned !== undefined || rowRec.is_pinned !== undefined
            ? { pinned: patchSource.pinned }
            : {}),
          ...(rowRec.unread !== undefined ? { unread: Boolean(rowRec.unread) } : {}),
          ...(rowRec.updatedAt !== undefined || rowRec.updated_at !== undefined
            ? { updatedAt: patchSource.updatedAt }
            : {}),
          ...(rowRec.preview !== undefined && typeof rowRec.preview === 'string'
            ? { preview: rowRec.preview }
            : {}),
        }
        if (Object.keys(patch).length === 0) {
          return { kind: 'cursor', sequence }
        }
        return {
          kind: 'thread.patched',
          sequence,
          location: rowRec.archived === true ? 'archived' : 'active',
          threadId: aggregateId,
          patch,
        }
      }
      if (rowRec) {
        const thread = normalizeShellThreadRow({ id: aggregateId, ...rowRec })
        return {
          kind: 'thread.updated',
          sequence,
          location: thread.archived ? 'archived' : 'active',
          thread,
        }
      }
      return { kind: 'cursor', sequence }
    }
    case 'project': {
      if (!aggregateId) return { kind: 'cursor', sequence }
      if (isDeleted) return { kind: 'project.removed', sequence, projectId: aggregateId }
      if (rowRec && (typeof rowRec.name === 'string' || typeof rowRec.title === 'string')) {
        return {
          kind: 'project.updated',
          sequence,
          project: normalizeShellProjectRow({ id: aggregateId, ...rowRec }),
        }
      }
      return { kind: 'cursor', sequence }
    }
    case 'set': {
      if (!aggregateId) return { kind: 'cursor', sequence }
      if (isDeleted) return { kind: 'set.removed', sequence, setId: aggregateId }
      if (rowRec && typeof rowRec.name === 'string') {
        return {
          kind: 'set.updated',
          sequence,
          set: { id: aggregateId, ...rowRec } as unknown as ShellSetRow,
        }
      }
      return { kind: 'cursor', sequence }
    }
    case 'bot': {
      if (!aggregateId) return { kind: 'cursor', sequence }
      if (isDeleted) return { kind: 'bot.removed', sequence, botId: aggregateId }
      if (rowRec && (isPlainRecord(rowRec.bot) || typeof rowRec.name === 'string')) {
        return {
          kind: 'bot.updated',
          sequence,
          bot: { id: aggregateId, ...rowRec } as unknown as ShellBotRow,
        }
      }
      return { kind: 'cursor', sequence }
    }
    default:
      return { kind: 'cursor', sequence }
  }
}
