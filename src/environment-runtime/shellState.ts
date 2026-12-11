import type { ExecutionEnvironmentDescriptor } from '../api/environmentContracts'
import { observeServerTime } from './clock'
import type { EnvironmentId } from './model'
import { waitUntilScrollIdle } from './scrollIdle'
import type { EnvironmentRpcSession } from './session'
import {
  applyShellStreamEventsWithStatus,
  mergeShellSnapshotProjects,
  normalizeShellResolvedChangeRow,
  normalizeShellSnapshot,
  normalizeShellStoredEvent,
  normalizeShellThreadRow,
  reuseUnchangedThreadShells,
  type ShellDirtyAggregateChange,
  type ShellSnapshot,
  type ShellStreamDeltaEvent,
  type ShellStreamItem,
} from './shellReducer'
import type { EnvironmentSupervisor } from './supervisor'

export const CACHE_RESUME_MAX_AGE_MS = 12 * 60 * 60 * 1000
export const SHELL_SYNC_WATCHDOG_TIMEOUT_MS = 30_000

export type EnvironmentShellStatus = 'empty' | 'cached' | 'synchronizing' | 'live'

export interface ShellCacheOrigin {
  readonly serverVersion: string
  readonly databaseMigration: string | number | null
  readonly omitIdleSubagents: boolean
  readonly omitOlderSettled: boolean
  readonly snapshotAt: number
}

export type ShellOriginIdentity = Omit<ShellCacheOrigin, 'snapshotAt'>

export interface ShellCommandHistory {
  readonly rewind?: {
    readonly generation: number
    readonly session: EnvironmentRpcSession | undefined
    readonly bootstrap: boolean
  }
  readonly synchronizedSession?: EnvironmentRpcSession
}

export interface ShellCommandDispatch {
  readonly session: EnvironmentRpcSession
  readonly history: ShellCommandHistory | undefined
}

export function shellCommandHistoryInvalidated(
  dispatched: ShellCommandDispatch | undefined,
  current: ShellCommandHistory | undefined,
): boolean {
  if (dispatched === undefined || current === undefined) return false
  const { session, history } = dispatched
  const rewind = current.rewind
  return (
    (rewind !== undefined &&
      rewind !== history?.rewind &&
      (!rewind.bootstrap || (rewind.session !== undefined && rewind.session !== session))) ||
    (current.synchronizedSession !== undefined &&
      current.synchronizedSession !== history?.synchronizedSession &&
      current.synchronizedSession !== session)
  )
}

export interface EnvironmentShellState {
  readonly snapshot: ShellSnapshot | null
  readonly status: EnvironmentShellStatus
  readonly error: string | null
  readonly generation: number
  readonly commandHistory?: ShellCommandHistory
  readonly removedAt: ReadonlyMap<string, number>
}

export const EMPTY_REMOVED_AT: ReadonlyMap<string, number> = new Map()

export const EMPTY_SHELL_STATE: EnvironmentShellState = Object.freeze({
  snapshot: null,
  status: 'empty',
  error: null,
  generation: 0,
  removedAt: EMPTY_REMOVED_AT,
})

export function deriveShellIdentity(
  descriptor: Pick<
    ExecutionEnvironmentDescriptor,
    'serverVersion' | 'dbMigration' | 'databaseMigration' | 'capabilities'
  > | undefined,
): ShellOriginIdentity | null {
  if (!descriptor) return null
  const omitIdleSubagents = descriptor.capabilities?.shellThreadFamilies !== false
  const omitOlderSettled =
    descriptor.capabilities?.shellOlderSettled !== false && omitIdleSubagents
  return {
    serverVersion: descriptor.serverVersion,
    databaseMigration: descriptor.dbMigration ?? descriptor.databaseMigration ?? null,
    omitIdleSubagents,
    omitOlderSettled,
  }
}

export function sameShellIdentity(left: ShellOriginIdentity, right: ShellOriginIdentity): boolean {
  return (
    left.serverVersion === right.serverVersion &&
    left.databaseMigration === right.databaseMigration &&
    left.omitIdleSubagents === right.omitIdleSubagents &&
    left.omitOlderSettled === right.omitOlderSettled
  )
}

export function canResumeShellFromCache(
  origin: ShellCacheOrigin | undefined,
  identity: ShellOriginIdentity | null,
  nowMs: number,
): boolean {
  if (!origin || !identity) return false
  const age = nowMs - origin.snapshotAt
  return sameShellIdentity(origin, identity) && age >= 0 && age < CACHE_RESUME_MAX_AGE_MS
}

export interface ShellCacheStorage {
  load(environmentId: EnvironmentId): Promise<{
    snapshot: ShellSnapshot
    origin?: ShellCacheOrigin
  } | null>
  save(
    environmentId: EnvironmentId,
    snapshot: ShellSnapshot,
    origin?: ShellCacheOrigin,
  ): Promise<void>
}

export function createBrowserShellCacheStorage(prefix = 'kivio:shell-cache:'): ShellCacheStorage {
  return {
    async load(environmentId) {
      try {
        if (typeof localStorage === 'undefined') return null
        const raw = localStorage.getItem(`${prefix}${environmentId}`)
        if (!raw) return null
        const parsed = JSON.parse(raw) as {
          environmentId?: string
          snapshot?: ShellSnapshot
          origin?: ShellCacheOrigin
        }
        if (parsed.environmentId !== environmentId || !parsed.snapshot) return null
        return { snapshot: parsed.snapshot, origin: parsed.origin }
      } catch {
        return null
      }
    },
    async save(environmentId, snapshot, origin) {
      await waitUntilScrollIdle()
      const encoded = JSON.stringify({
        schemaVersion: 1,
        environmentId,
        snapshot,
        ...(origin ? { origin } : {}),
      })
      await waitUntilScrollIdle()
      try {
        if (typeof localStorage !== 'undefined') {
          localStorage.setItem(`${prefix}${environmentId}`, encoded)
        }
      } catch {
        // Ignore storage quota errors
      }
    },
  }
}

let globalShellGeneration = 0

function toTimestampMs(raw: string | number | undefined): number | null {
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw
  if (typeof raw === 'string') {
    const parsed = Date.parse(raw)
    if (Number.isFinite(parsed)) return parsed
  }
  return null
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/**
 * Per-environment 3-Tier `ShellStream` synchronizer:
 * - Pipelines `subscribe_shell` immediately on `supervisor.openingSession`, buffering all items
 *   in memory until `session.ready` verifies `hello.environmentId === expectedEnvironmentId`!
 * - Supports 3-tier resume (`events` <= 1000 & <= 8 MiB -> `changes` <= 50 dirty rows -> `snapshot`)
 *   via both WebSocket `subscribe_shell` and HTTP `GET /api/v1/shell?resumeFrom=<seq>`.
 * - Defers cache persistence until `waitUntilScrollIdle()` so list scrolling never stutters.
 */
export class EnvironmentShellController {
  readonly environmentId: EnvironmentId
  private readonly supervisor: EnvironmentSupervisor
  private readonly cache: ShellCacheStorage
  private readonly now: () => number

  private state: EnvironmentShellState = EMPTY_SHELL_STATE
  private origin: ShellCacheOrigin | undefined
  private activeSession: EnvironmentRpcSession | null = null
  private verifiedSession: EnvironmentRpcSession | null = null
  private bufferedOpeningItems: ShellStreamItem[] = []
  private awaitingSynchronized = false
  private receivedAuthoritativeSnapshot = false
  private lastConfirmedResumes = 0
  private attemptId = 0
  private watchdogTimer: ReturnType<typeof setTimeout> | null = null
  private unsubSessionFrame: (() => void) | null = null
  private unsubSupervisor: Array<() => void> = []
  private disposed = false

  private persistInFlight = false
  private pendingPersist: { snapshot: ShellSnapshot; origin?: ShellCacheOrigin } | null = null
  private readonly listeners = new Set<(state: EnvironmentShellState) => void>()

  constructor(options: {
    readonly environmentId: EnvironmentId
    readonly supervisor: EnvironmentSupervisor
    readonly cache?: ShellCacheStorage
    readonly now?: () => number
  }) {
    this.environmentId = options.environmentId
    this.supervisor = options.supervisor
    this.cache = options.cache ?? createBrowserShellCacheStorage()
    this.now = options.now ?? (() => Date.now())
  }

  async init(): Promise<void> {
    const cached = await this.cache.load(this.environmentId)
    if (this.disposed) return
    if (cached) {
      this.origin = cached.origin
      this.publish({
        ...this.state,
        snapshot: cached.snapshot,
        status: 'cached',
      })
    }

    this.unsubSupervisor.push(
      this.supervisor.subscribeOpeningSession((opening) => {
        if (opening) this.attachPipelinedSession(opening, false)
      }),
      this.supervisor.subscribeSession((live) => {
        if (live) {
          this.attachPipelinedSession(live, true)
        } else if (!this.supervisor.getOpeningSession()) {
          this.handleDisconnected()
        }
      }),
      this.supervisor.subscribeState((supState) => {
        if (
          supState.confirmedResumes !== undefined &&
          supState.confirmedResumes > this.lastConfirmedResumes
        ) {
          // Confirmed 3-way resume on the live TCP socket: zero missed frames, zero resubscribe!
          this.lastConfirmedResumes = supState.confirmedResumes
        }
      }),
    )

    const currentOpening = this.supervisor.getOpeningSession()
    const currentLive = this.supervisor.getSession()
    if (currentLive) {
      this.attachPipelinedSession(currentLive, true)
    } else if (currentOpening) {
      this.attachPipelinedSession(currentOpening, false)
    }
  }

  getState = (): EnvironmentShellState => this.state

  subscribe = (listener: (state: EnvironmentShellState) => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  captureCommandDispatch(): ShellCommandDispatch | undefined {
    const session = this.supervisor.getSession()
    if (!session) return undefined
    return { session, history: this.state.commandHistory }
  }

  private publish(next: EnvironmentShellState): void {
    if (next === this.state) return
    const snapshotChanged = next.snapshot !== this.state.snapshot
    this.state = next
    for (const listener of this.listeners) listener(next)
    if (snapshotChanged && next.snapshot) {
      this.enqueuePersist(next.snapshot, this.origin)
    }
  }

  private enqueuePersist(snapshot: ShellSnapshot, origin?: ShellCacheOrigin): void {
    this.pendingPersist = { snapshot, origin }
    if (this.persistInFlight) return
    this.persistInFlight = true
    void (async () => {
      try {
        while (this.pendingPersist && !this.disposed) {
          const item = this.pendingPersist
          this.pendingPersist = null
          await this.cache.save(this.environmentId, item.snapshot, item.origin)
        }
      } finally {
        this.persistInFlight = false
      }
    })()
  }

  private handleDisconnected(): void {
    this.attemptId += 1
    this.clearWatchdog()
    this.unsubSessionFrame?.()
    this.unsubSessionFrame = null
    this.activeSession = null
    this.verifiedSession = null
    this.bufferedOpeningItems = []
    this.awaitingSynchronized = false

    const fallbackStatus: EnvironmentShellStatus = this.state.snapshot ? 'cached' : 'empty'
    if (this.state.status !== fallbackStatus) {
      this.publish({ ...this.state, status: fallbackStatus })
    }
  }

  private attachPipelinedSession(session: EnvironmentRpcSession, alreadyReady: boolean): void {
    if (this.disposed) return

    // If this exact session was already pipelined during `openingSession`, promote verification!
    if (this.activeSession === session) {
      if (alreadyReady && this.verifiedSession !== session) {
        this.promoteVerifiedSession(session)
      }
      return
    }

    this.unsubSessionFrame?.()
    this.clearWatchdog()
    this.activeSession = session
    this.verifiedSession = alreadyReady ? session : null
    this.bufferedOpeningItems = []
    this.receivedAuthoritativeSnapshot = false
    this.awaitingSynchronized = true
    const currentAttempt = ++this.attemptId

    this.publish({
      ...this.state,
      status: 'synchronizing',
      error: null,
    })

    const identity = deriveShellIdentity(session.prepared.descriptor)
    const resumeSequence =
      this.state.snapshot && canResumeShellFromCache(this.origin, identity, this.now())
        ? this.state.snapshot.snapshotSequence
        : undefined

    this.unsubSessionFrame = session.subscribeFrames((frame) => {
      if (this.activeSession !== session || this.attemptId !== currentAttempt) return
      const items = this.extractShellStreamItems(frame)
      if (items.length === 0) return

      // Buffer openingSession items until `session.ready` validates `environmentId`!
      if (this.verifiedSession !== session) {
        this.bufferedOpeningItems.push(...items)
        return
      }
      this.applyItems(items, identity, session, resumeSequence !== undefined)
    })

    // Pipeline `subscribe_shell` immediately over the socket without waiting for `hello` RTT!
    session.sendFrame({
      type: 'subscribe_shell',
      ...(resumeSequence !== undefined
        ? { resumeFrom: resumeSequence, afterSequence: resumeSequence }
        : {}),
    })

    if (alreadyReady) {
      this.armWatchdog(session, currentAttempt)
    } else {
      void session.ready.then(
        (hello) => {
          if (this.disposed || this.activeSession !== session || this.attemptId !== currentAttempt) {
            return
          }
          if (hello.environmentId && hello.environmentId !== this.environmentId) {
            // Wrong environment answered: discard buffered items without touching state or cache!
            this.bufferedOpeningItems = []
            this.handleDisconnected()
            return
          }
          this.promoteVerifiedSession(session, resumeSequence !== undefined)
        },
        () => {
          if (this.activeSession === session && this.attemptId === currentAttempt) {
            this.bufferedOpeningItems = []
          }
        },
      )
    }
  }

  private promoteVerifiedSession(session: EnvironmentRpcSession, allowThroughSequence = false): void {
    if (this.verifiedSession === session) return
    this.verifiedSession = session
    const identity = deriveShellIdentity(session.prepared.descriptor)
    const buffered = this.bufferedOpeningItems
    this.bufferedOpeningItems = []
    if (buffered.length > 0) {
      this.applyItems(buffered, identity, session, allowThroughSequence)
    }
    if (this.awaitingSynchronized) {
      this.armWatchdog(session, this.attemptId)
    }
  }

  private extractShellStreamItems(frame: Record<string, unknown>): ShellStreamItem[] {
    if (frame.type === 'shell_stream' && isRecord(frame.item) && typeof frame.item.kind === 'string') {
      const item = frame.item
      if (item.kind === 'snapshot' && isRecord(item.snapshot)) {
        return [
          {
            kind: 'snapshot',
            snapshot: normalizeShellSnapshot(item.snapshot),
            ...(Array.isArray(item.resolvedRepositoryIdentityRoots)
              ? {
                  resolvedRepositoryIdentityRoots:
                    item.resolvedRepositoryIdentityRoots as string[],
                }
              : {}),
          },
        ]
      }
      return [item as unknown as ShellStreamItem]
    }

    if (frame.type === 'shell_snapshot') {
      const snapSource = isRecord(frame.snapshot) ? frame.snapshot : frame
      const snapshot = normalizeShellSnapshot(snapSource)
      const items: ShellStreamItem[] = [{ kind: 'snapshot', snapshot }]
      if (frame.synchronized !== false) {
        const throughSequence =
          typeof frame.throughSequence === 'number'
            ? frame.throughSequence
            : typeof frame.sequence === 'number'
              ? frame.sequence
              : snapshot.snapshotSequence
        items.push({ kind: 'synchronized', throughSequence })
      }
      return items
    }

    if (frame.type === 'shell_events') {
      const rawEvents = Array.isArray(frame.events)
        ? frame.events
        : Array.isArray(frame.items)
          ? frame.items
          : []
      const deltas = rawEvents
        .map(normalizeShellStoredEvent)
        .filter((ev): ev is ShellStreamDeltaEvent => ev !== null)
      const maxEventSeq = deltas.reduce((acc, d) => Math.max(acc, d.sequence), 0)
      const throughSequence =
        typeof frame.throughSequence === 'number'
          ? frame.throughSequence
          : typeof frame.sequence === 'number'
            ? frame.sequence
            : maxEventSeq > 0
              ? maxEventSeq
              : undefined
      const items: ShellStreamItem[] = [...deltas]
      if (frame.synchronized !== false) {
        items.push({ kind: 'synchronized', throughSequence })
      }
      return items
    }

    if (frame.type === 'shell_changes') {
      const rawRows = Array.isArray(frame.rows)
        ? frame.rows
        : Array.isArray(frame.changes)
          ? frame.changes
          : []
      const changes = rawRows
        .map(normalizeShellResolvedChangeRow)
        .filter((row): row is ShellDirtyAggregateChange => row !== null)
      const maxRowSeq = rawRows.reduce<number>((acc, r) => {
        if (isRecord(r) && typeof r.sequence === 'number') return Math.max(acc, r.sequence)
        return acc
      }, 0)
      const sequence =
        typeof frame.throughSequence === 'number'
          ? frame.throughSequence
          : typeof frame.sequence === 'number'
            ? frame.sequence
            : maxRowSeq
      const items: ShellStreamItem[] = []
      if (sequence > 0 || changes.length > 0) {
        items.push({ kind: 'changes', sequence: Math.max(1, sequence), changes })
      }
      if (frame.synchronized !== false) {
        items.push({
          kind: 'synchronized',
          throughSequence: sequence > 0 ? sequence : undefined,
        })
      }
      return items
    }

    if (frame.type === 'shell_event') {
      const normalized = normalizeShellStoredEvent(isRecord(frame.event) ? frame.event : frame)
      return normalized ? [normalized] : []
    }

    if (frame.type === 'shell_ancestor_backfill') {
      const ancestors = Array.isArray(frame.ancestors) ? frame.ancestors : []
      const baseSeq =
        typeof frame.sequence === 'number'
          ? frame.sequence
          : (this.state.snapshot?.snapshotSequence ?? 0) + 1
      return ancestors.filter(isRecord).map((anc, idx) => {
        const thread = normalizeShellThreadRow(anc)
        return {
          kind: 'thread.updated',
          sequence: baseSeq + idx,
          location: thread.archived ? 'archived' : 'active',
          thread,
        }
      })
    }

    return []
  }

  /**
   * HTTP 3-tier fallback/bootstrap loader (`GET /api/v1/shell?resumeFrom=<seq>`):
   * Handles Tier 1 (`mode: "events"`), Tier 2 (`mode: "changes"` <= 50 dirty rows),
   * and Tier 3 (`mode: "snapshot"`).
   */
  async syncViaHttp(session?: EnvironmentRpcSession): Promise<void> {
    const targetSession = session ?? this.supervisor.getSession()
    if (!targetSession) return
    const identity = deriveShellIdentity(targetSession.prepared.descriptor)
    const resumeFrom =
      this.state.snapshot && canResumeShellFromCache(this.origin, identity, this.now())
        ? this.state.snapshot.snapshotSequence
        : undefined
    const query = resumeFrom !== undefined ? `?resumeFrom=${resumeFrom}` : ''
    const res = await targetSession.fetchAuthorized(`/api/v1/shell${query}`)
    if (!res.ok) {
      throw new Error(`Shell HTTP sync failed (${res.status})`)
    }
    const body = (await res.json()) as {
      mode: 'events' | 'changes' | 'snapshot'
      sequence?: number
      throughSequence?: number
      items?: unknown[]
      events?: unknown[]
      changes?: unknown[]
      rows?: unknown[]
      snapshot?: unknown
      environmentId?: string
      serverVersion?: string
      dbMigration?: string | number | null
    }
    if (body.environmentId && body.environmentId !== this.environmentId) {
      throw new Error(`Mismatched shell environmentId ${body.environmentId}`)
    }

    const effectiveIdentity: ShellOriginIdentity | null =
      body.serverVersion !== undefined
        ? {
            serverVersion: body.serverVersion,
            databaseMigration: body.dbMigration ?? null,
            omitIdleSubagents: identity?.omitIdleSubagents ?? true,
            omitOlderSettled: identity?.omitOlderSettled ?? true,
          }
        : identity

    const streamItems: ShellStreamItem[] = []
    if (body.mode === 'snapshot' && body.snapshot) {
      const snapshot = normalizeShellSnapshot(body.snapshot)
      const throughSeq = body.throughSequence ?? body.sequence ?? snapshot.snapshotSequence
      streamItems.push({ kind: 'snapshot', snapshot })
      streamItems.push({
        kind: 'synchronized',
        throughSequence: throughSeq,
      })
    } else if (body.mode === 'changes') {
      const rawRows = Array.isArray(body.changes)
        ? body.changes
        : Array.isArray(body.rows)
          ? body.rows
          : []
      const changes = rawRows
        .map(normalizeShellResolvedChangeRow)
        .filter((r): r is ShellDirtyAggregateChange => r !== null)
      const maxRowSeq = rawRows.reduce<number>((acc, r) => {
        if (isRecord(r) && typeof r.sequence === 'number') return Math.max(acc, r.sequence)
        return acc
      }, 0)
      const throughSeq = body.throughSequence ?? body.sequence ?? maxRowSeq
      streamItems.push({
        kind: 'changes',
        sequence: Math.max(1, throughSeq),
        changes,
      })
      streamItems.push({
        kind: 'synchronized',
        throughSequence: throughSeq,
      })
    } else if (body.mode === 'events') {
      const rawEvents = Array.isArray(body.items)
        ? body.items
        : Array.isArray(body.events)
          ? body.events
          : []
      const deltas = rawEvents
        .map((ev) =>
          isRecord(ev) && typeof ev.kind === 'string'
            ? (ev as unknown as ShellStreamItem)
            : normalizeShellStoredEvent(ev),
        )
        .filter((ev): ev is ShellStreamItem => ev !== null)
      const maxEventSeq = deltas.reduce<number>((acc, d) => {
        return 'sequence' in d && typeof d.sequence === 'number'
          ? Math.max(acc, d.sequence)
          : acc
      }, 0)
      const throughSeq = body.throughSequence ?? body.sequence ?? maxEventSeq
      streamItems.push(...deltas)
      streamItems.push({
        kind: 'synchronized',
        throughSequence: throughSeq,
      })
    }

    if (streamItems.length > 0) {
      this.applyItems(streamItems, effectiveIdentity, targetSession, resumeFrom !== undefined)
    }
  }

  /** Public entry point for feeding items directly in state reducer / pipelining tests. */
  applyItems(
    items: ReadonlyArray<ShellStreamItem>,
    identity: ShellOriginIdentity | null,
    session?: EnvironmentRpcSession,
    allowThroughSequence = false,
  ): void {
    const initial = this.state
    let next = initial
    let waiting = this.awaitingSynchronized
    let snapshotRequired = false
    let deltas: ShellStreamDeltaEvent[] = []
    const receivedAtMs = this.now()

    const flushDeltas = () => {
      if (deltas.length > 0 && next.snapshot) {
        const applied = applyShellStreamEventsWithStatus(next.snapshot, deltas)
        if (applied.missingPatchTarget) {
          snapshotRequired = true
          deltas = []
          return
        }
        let seq = next.snapshot.snapshotSequence
        const appliedSeq = applied.snapshot.snapshotSequence
        let removedAt: Map<string, number> | undefined

        for (const delta of deltas) {
          if (delta.sequence <= seq || delta.sequence > appliedSeq) continue
          if (delta.kind === 'thread.removed') {
            removedAt ??= new Map(next.removedAt)
            removedAt.set(delta.threadId, delta.sequence)
          } else if (delta.kind === 'changes') {
            for (const ch of delta.changes) {
              if (ch.entity === 'thread' && ch.row === null) {
                removedAt ??= new Map(next.removedAt)
                removedAt.set(ch.id, delta.sequence)
              }
            }
          } else if (delta.kind === 'thread.updated' && !waiting) {
            const ts = toTimestampMs(delta.thread.updatedAt)
            if (ts !== null) observeServerTime(this.environmentId, ts, receivedAtMs)
          } else if (delta.kind === 'thread.patched' && !waiting) {
            const ts = toTimestampMs(delta.patch.updatedAt)
            if (ts !== null) observeServerTime(this.environmentId, ts, receivedAtMs)
          }
          seq = delta.sequence
        }

        next = {
          ...next,
          snapshot: applied.snapshot,
          removedAt: removedAt ?? next.removedAt,
          status: waiting ? 'synchronizing' : 'live',
          error: null,
        }
      }
      deltas = []
    }

    for (const item of items) {
      if (item.kind === 'snapshot-required') {
        snapshotRequired = true
        deltas = []
        break
      }
      if (item.kind !== 'snapshot' && item.kind !== 'synchronized') {
        deltas.push(item)
        continue
      }
      flushDeltas()
      if (snapshotRequired) break

      if (item.kind === 'synchronized') {
        if (!next.snapshot) {
          snapshotRequired = true
          break
        }
        const wasWaiting = waiting
        waiting = false
        const curSnap = next.snapshot
        const advancedSnap =
          wasWaiting &&
          allowThroughSequence &&
          !this.receivedAuthoritativeSnapshot &&
          item.throughSequence !== undefined &&
          item.throughSequence > curSnap.snapshotSequence
            ? { ...curSnap, snapshotSequence: item.throughSequence }
            : curSnap

        next = {
          ...next,
          snapshot: advancedSnap,
          status: 'live',
          error: null,
          generation: next.generation === 0 ? ++globalShellGeneration : next.generation,
          ...(session && session !== next.commandHistory?.synchronizedSession
            ? { commandHistory: { ...next.commandHistory, synchronizedSession: session } }
            : {}),
        }
        continue
      }

      // `item.kind === 'snapshot'`
      const authoritative = item.resolvedRepositoryIdentityRoots === undefined
      const reused = authoritative
        ? reuseUnchangedThreadShells(next.snapshot, item.snapshot)
        : item.snapshot
      const merged = mergeShellSnapshotProjects(
        next.snapshot,
        reused,
        item.resolvedRepositoryIdentityRoots
          ? { resolvedRepositoryIdentityRoots: item.resolvedRepositoryIdentityRoots }
          : undefined,
      )
      if (authoritative) {
        this.receivedAuthoritativeSnapshot = true
        this.origin = identity ? { ...identity, snapshotAt: receivedAtMs } : undefined
      }
      const nextGen = authoritative ? ++globalShellGeneration : next.generation
      const bootstrap = waiting && session !== next.commandHistory?.synchronizedSession
      const prevSeq = next.snapshot?.snapshotSequence
      const rewound =
        authoritative &&
        prevSeq !== undefined &&
        (merged.snapshotSequence < prevSeq ||
          (bootstrap && merged.snapshotSequence === prevSeq))

      next = {
        ...next,
        ...(rewound
          ? {
              commandHistory: {
                ...next.commandHistory,
                rewind: { generation: nextGen, session, bootstrap },
              },
            }
          : {}),
        snapshot: merged,
        status: waiting ? 'synchronizing' : 'live',
        error: null,
        generation: nextGen,
        removedAt: authoritative ? EMPTY_REMOVED_AT : next.removedAt,
      }
    }

    flushDeltas()
    this.awaitingSynchronized = waiting
    if (!waiting) {
      this.clearWatchdog()
    }

    if (snapshotRequired) {
      this.origin = undefined
      if (session && this.activeSession === session) {
        // Request full Tier 3 snapshot without `afterSequence`
        this.awaitingSynchronized = true
        session.sendFrame({ type: 'subscribe_shell' })
      }
      return
    }

    const prevAckedSeq = initial.snapshot?.snapshotSequence ?? 0
    const nextSeq = next.snapshot?.snapshotSequence ?? 0
    if (session && this.verifiedSession === session && nextSeq > prevAckedSeq) {
      session.sendFrame({
        type: 'shell_ack',
        _tag: 'ShellAck',
        sequence: nextSeq,
      })
    }

    this.publish(next)
  }

  private armWatchdog(session: EnvironmentRpcSession, attemptId: number): void {
    this.clearWatchdog()
    this.watchdogTimer = setTimeout(() => {
      if (
        this.disposed ||
        !this.awaitingSynchronized ||
        this.activeSession !== session ||
        this.attemptId !== attemptId
      ) {
        return
      }
      // Fallback to HTTP `/api/v1/shell` if WS `subscribe_shell` stalled
      void this.syncViaHttp(session).catch((err) => {
        if (this.activeSession === session && this.attemptId === attemptId) {
          this.awaitingSynchronized = false
          this.publish({
            ...this.state,
            status: this.state.snapshot ? 'cached' : 'empty',
            error: err instanceof Error ? err.message : 'Could not synchronize environment shell.',
          })
        }
      })
    }, SHELL_SYNC_WATCHDOG_TIMEOUT_MS)
  }

  private clearWatchdog(): void {
    if (this.watchdogTimer !== null) {
      clearTimeout(this.watchdogTimer)
      this.watchdogTimer = null
    }
  }

  dispose(): void {
    if (this.disposed) return
    this.disposed = true
    this.clearWatchdog()
    this.unsubSessionFrame?.()
    this.unsubSessionFrame = null
    for (const unsub of this.unsubSupervisor) unsub()
    this.unsubSupervisor = []
    this.listeners.clear()
  }
}
