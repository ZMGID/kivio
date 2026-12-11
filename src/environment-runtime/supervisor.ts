import type { ReportedDirectEndpoint } from '../api/environmentContracts'
import type { ConnectionDriver, EnvironmentConnectionLease, RoutePreflight } from './driver'
import {
  ConnectionTransientError,
  isConnectionAttemptError,
  NO_REFUSED_ROUTES,
  type ConnectionAttemptError,
  type ConnectionCatalogEntry,
  type ConnectionRoute,
  type NetworkStatus,
  type PreparedConnection,
  type SupervisorConnectionState,
} from './model'
import {
  connectionRouteId,
  connectionRouteKind,
  connectionRoutes,
  entryWithLabel,
  entryWithRoutes,
  usableRoutes,
  type ConnectionRouteKind,
} from './routes'
import type { EnvironmentRpcSession } from './session'

export const RETRY_BASE_DELAY_MS = 1_000
export const RETRY_MAX_DELAY_MS = 300_000
export const APPROVAL_PENDING_RETRY_DELAY_MS = 4_000
export const APPROVAL_PENDING_FAST_RETRIES = 150
export const BACKOFF_RESET_AFTER_MS = 30_000

export const BETTER_ROUTE_CHECK_INTERVAL_MS = 60_000
export const SILENT_ROUTE_BACKOFF_MAX_MS = 1_800_000
export const BETTER_ROUTE_COOLDOWN_MS = 300_000

// Mobile / Foreground Resume 3-Way Race constants
export const RESUME_REPLACEMENT_AFTER_MS = 150
export const RESUME_HOST_CHECK_EVERY_MS = 300
export const RESUME_HOST_CHECKS = 3
export const RESUME_HOST_CHECK_LIMIT_MS = 1_000
export const SILENT_SOCKET_CHECK_AFTER_MS = 500
export const REMOTE_SILENT_SOCKET_AFTER_MS = 2_500
export const QUICK_CONNECTION_PROBE_TIMEOUT_MS = 3_000
export const LONG_RESUME_PROBE_TIMEOUT_MS = 1_500
export const CONNECTION_PROBE_TIMEOUT_MS = 15_000

export type WakeupReason =
  | 'application-active'
  | 'application-active-probe'
  | 'application-active-long'
  | 'network-changed'
  | 'credentials-changed'

export interface EnvironmentSupervisorOptions {
  readonly entry: ConnectionCatalogEntry
  readonly driver: ConnectionDriver
  readonly initiallyDesired?: boolean
  readonly initialNetwork?: NetworkStatus
  readonly hasOtherAvailableEnvironments?: () => boolean
  readonly onLearnRoutes?: (input: {
    readonly activeRoute: ConnectionRoute
    readonly reported: ReadonlyArray<ReportedDirectEndpoint>
  }) => Promise<ConnectionCatalogEntry | null>
  readonly onFollowLabel?: (label: string) => Promise<ConnectionCatalogEntry | null>
  readonly now?: () => number
  readonly random?: () => number
  readonly betterRouteCheckIntervalMs?: number
  readonly resumeReplacementAfterMs?: number
  readonly resumeHostCheckEveryMs?: number
  readonly silentSocketCheckAfterMs?: number
}

interface SilentRouteBackoff {
  readonly failures: number
  readonly untilMs: number
}

function computeRetryDelayMs(failureCount: number, rand: number): number {
  const ceiling = Math.min(RETRY_MAX_DELAY_MS, RETRY_BASE_DELAY_MS * 2 ** (failureCount + 1))
  return Math.round(ceiling / 2 + (ceiling / 2) * rand)
}

function mergeRefusedRouteIds(
  known: ReadonlyArray<string>,
  refused: ReadonlyArray<string>,
  keep: (routeId: string) => boolean,
): ReadonlyArray<string> {
  const next = [...new Set([...known, ...refused])].filter(keep)
  return next.length === known.length && next.every((id, i) => id === known[i]) ? known : next
}

function sameState(a: SupervisorConnectionState, b: SupervisorConnectionState): boolean {
  return (
    a.desired === b.desired &&
    a.network === b.network &&
    a.phase === b.phase &&
    a.stage === b.stage &&
    a.attempt === b.attempt &&
    a.generation === b.generation &&
    a.lastFailure === b.lastFailure &&
    a.retryAt === b.retryAt &&
    a.activeRouteId === b.activeRouteId &&
    a.refusedRouteIds === b.refusedRouteIds &&
    a.confirmedResumes === b.confirmedResumes &&
    a.quietOffline === b.quietOffline
  )
}

function answersQuickly(kind: ConnectionRouteKind | undefined): boolean {
  return kind === 'loopback' || kind === 'lan'
}

export class EnvironmentSupervisor {
  private currentEntry: ConnectionCatalogEntry
  private readonly driver: ConnectionDriver
  private readonly options: EnvironmentSupervisorOptions
  private readonly now: () => number
  private readonly random: () => number

  private desired: boolean
  private network: NetworkStatus
  private generation = 0
  private confirmedResumes = 0
  private failureCount = 0
  private approvalFastRetries = 0
  private disposed = false

  private currentState: SupervisorConnectionState
  private currentSession: EnvironmentRpcSession | null = null
  private currentOpeningSession: EnvironmentRpcSession | null = null
  private currentPrepared: PreparedConnection | null = null
  private activeLease: (EnvironmentConnectionLease & { activeRoute?: ConnectionRoute }) | null = null

  private preferredRouteId: string | null = null
  private refusedRouteIds: ReadonlyArray<string> = NO_REFUSED_ROUTES
  private readonly routeCooldowns = new Map<string, number>()
  private silentRoutesGeneration = 0
  private readonly silentRoutes = new Map<string, SilentRouteBackoff>()

  private attemptAbort: AbortController | null = null
  private backoffTimer: ReturnType<typeof setTimeout> | null = null
  private betterRouteTimer: ReturnType<typeof setInterval> | null = null
  private betterRouteChecking = false
  private resumeInFlight: Promise<void> | null = null

  private readonly stateListeners = new Set<(state: SupervisorConnectionState) => void>()
  private readonly sessionListeners = new Set<(session: EnvironmentRpcSession | null) => void>()
  private readonly openingSessionListeners = new Set<(session: EnvironmentRpcSession | null) => void>()
  private readonly preparedListeners = new Set<(prepared: PreparedConnection | null) => void>()

  constructor(options: EnvironmentSupervisorOptions) {
    this.options = options
    this.currentEntry = options.entry
    this.driver = options.driver
    this.now = options.now ?? (() => Date.now())
    this.random = options.random ?? (() => Math.random())
    this.desired =
      options.initiallyDesired ??
      (options.entry.enabled && options.entry.unsupportedReason === undefined)
    this.network = this.effectiveNetwork(options.initialNetwork ?? 'online')

    this.currentState = !this.desired
      ? {
          desired: false,
          network: this.network,
          phase: 'available',
          stage: null,
          attempt: 0,
          generation: 0,
          lastFailure: null,
          retryAt: null,
          activeRouteId: null,
          refusedRouteIds: NO_REFUSED_ROUTES,
        }
      : this.network === 'offline'
        ? {
            desired: true,
            network: this.network,
            phase: 'offline',
            stage: null,
            attempt: 0,
            generation: 0,
            lastFailure: null,
            retryAt: null,
            activeRouteId: null,
            refusedRouteIds: NO_REFUSED_ROUTES,
          }
        : {
            desired: true,
            network: this.network,
            phase: 'connecting',
            stage: 'preparing',
            attempt: 1,
            generation: 0,
            lastFailure: null,
            retryAt: null,
            activeRouteId: null,
            refusedRouteIds: NO_REFUSED_ROUTES,
          }

    if (this.desired && this.network !== 'offline') {
      queueMicrotask(() => {
        if (!this.disposed && this.desired) {
          void this.startConnectAttempt()
        }
      })
    }
  }

  private effectiveNetwork(net: NetworkStatus): NetworkStatus {
    return net === 'offline' && this.currentEntry.target.kind === 'PrimaryLocal' ? 'unknown' : net
  }

  private isQuietOfflineCandidate(): boolean {
    const alwaysOn =
      this.currentEntry.alwaysOn ?? this.currentPrepared?.descriptor?.alwaysOn
    return (
      alwaysOn === false &&
      (this.options.hasOtherAvailableEnvironments?.() ?? false)
    )
  }

  getEntry(): ConnectionCatalogEntry {
    return this.currentEntry
  }

  getState(): SupervisorConnectionState {
    return this.currentState
  }

  getSession(): EnvironmentRpcSession | null {
    return this.currentSession
  }

  getOpeningSession(): EnvironmentRpcSession | null {
    return this.currentOpeningSession
  }

  getPrepared(): PreparedConnection | null {
    return this.currentPrepared
  }

  subscribeState(listener: (state: SupervisorConnectionState) => void): () => void {
    this.stateListeners.add(listener)
    return () => {
      this.stateListeners.delete(listener)
    }
  }

  subscribeSession(listener: (session: EnvironmentRpcSession | null) => void): () => void {
    this.sessionListeners.add(listener)
    return () => {
      this.sessionListeners.delete(listener)
    }
  }

  subscribeOpeningSession(listener: (session: EnvironmentRpcSession | null) => void): () => void {
    this.openingSessionListeners.add(listener)
    return () => {
      this.openingSessionListeners.delete(listener)
    }
  }

  subscribePrepared(listener: (prepared: PreparedConnection | null) => void): () => void {
    this.preparedListeners.add(listener)
    return () => {
      this.preparedListeners.delete(listener)
    }
  }

  private publishState(next: SupervisorConnectionState): void {
    const withResumes =
      this.confirmedResumes > 0 ? { ...next, confirmedResumes: this.confirmedResumes } : next
    if (sameState(this.currentState, withResumes)) return
    this.currentState = withResumes
    for (const listener of this.stateListeners) listener(withResumes)
  }

  private publishSession(next: EnvironmentRpcSession | null): void {
    if (this.currentSession === next) return
    this.currentSession = next
    for (const listener of this.sessionListeners) listener(next)
  }

  private publishOpeningSession(next: EnvironmentRpcSession | null): void {
    if (this.currentOpeningSession === next) return
    this.currentOpeningSession = next
    for (const listener of this.openingSessionListeners) listener(next)
  }

  private publishPrepared(next: PreparedConnection | null): void {
    if (this.currentPrepared === next) return
    this.currentPrepared = next
    for (const listener of this.preparedListeners) listener(next)
  }

  updateEntry(nextEntry: ConnectionCatalogEntry): void {
    if (this.disposed) return
    this.currentEntry = nextEntry
    if (!nextEntry.enabled && this.desired) {
      this.disconnect()
    } else if (nextEntry.enabled && !this.desired && nextEntry.unsupportedReason === undefined) {
      this.connect()
    }
  }

  connect(): void {
    if (this.disposed) return
    this.desired = true
    if (this.activeLease || this.attemptAbort) return
    this.failureCount = 0
    this.approvalFastRetries = 0
    this.clearTimers()
    if (this.network === 'offline') {
      this.publishState({
        desired: true,
        network: this.network,
        phase: 'offline',
        stage: null,
        attempt: 0,
        generation: this.generation,
        lastFailure: null,
        retryAt: null,
        activeRouteId: null,
        refusedRouteIds: NO_REFUSED_ROUTES,
      })
      return
    }
    void this.startConnectAttempt()
  }

  disconnect(): void {
    if (this.disposed) return
    this.desired = false
    this.clearTimers()
    this.attemptAbort?.abort()
    this.attemptAbort = null
    this.teardownActiveLease()
    this.publishState({
      desired: false,
      network: this.network,
      phase: 'available',
      stage: null,
      attempt: 0,
      generation: this.generation,
      lastFailure: null,
      retryAt: null,
      activeRouteId: null,
      refusedRouteIds: NO_REFUSED_ROUTES,
    })
  }

  retryNow(): void {
    if (this.disposed) return
    this.desired = true
    this.failureCount = 0
    this.approvalFastRetries = 0
    this.forgetSilentRoutes()
    if (this.activeLease) {
      void this.wakeup('application-active-probe')
      return
    }
    this.clearTimers()
    this.attemptAbort?.abort()
    this.attemptAbort = null
    void this.startConnectAttempt()
  }

  setNetworkStatus(status: NetworkStatus): void {
    if (this.disposed) return
    const next = this.effectiveNetwork(status)
    const prev = this.network
    this.network = next
    if (next !== 'offline' && prev !== next) {
      this.forgetSilentRoutes()
    }
    if (!this.desired) {
      this.publishState({ ...this.currentState, network: next })
      return
    }
    if (this.activeLease) {
      this.publishState({ ...this.currentState, network: next })
      if (next !== 'offline') {
        void this.checkBetterRoutes()
        void this.wakeup('network-changed')
      }
      return
    }
    if (next === 'offline') {
      this.clearTimers()
      this.attemptAbort?.abort()
      this.attemptAbort = null
      this.publishState({
        desired: true,
        network: next,
        phase: 'offline',
        stage: null,
        attempt: this.currentState.attempt,
        generation: this.generation,
        lastFailure: this.currentState.lastFailure,
        retryAt: null,
        activeRouteId: null,
        refusedRouteIds: this.refusedRouteIds,
      })
      return
    }
    if (prev === 'offline') {
      this.failureCount = 0
      this.clearTimers()
      void this.startConnectAttempt()
    }
  }

  /**
   * Handles foreground / mobile resume and credential change signals.
   * On mobile resume (`application-active-probe` / `application-active-long`),
   * executes the zero-flicker **3-Way Resume Race**:
   *   1. `0ms`: live socket `probe` (screen retains live content, zero loading spinner)
   *   2. `150ms`: staggered `3 x 300ms` HTTP `checkHost` pool-flush + silent background replacement dial
   *   3. `500ms`: `inboundFrames` vs fresh HTTP `checkHost` silent-socket detector
   *   -> Live socket wins: cancel replacement & increment `confirmedResumes` (zero resubscribe!)
   *   -> Replacement wins: atomic zero-flicker session handover!
   */
  async wakeup(reason: WakeupReason): Promise<void> {
    if (this.disposed || !this.desired) return

    if (reason === 'credentials-changed') {
      const usesRelay = this.activeLease?.prepared.target.kind === 'KivioLink'
      if (usesRelay || !this.activeLease) {
        this.teardownActiveLease()
        this.clearTimers()
        this.attemptAbort?.abort()
        this.attemptAbort = null
        void this.startConnectAttempt()
      }
      return
    }

    if (!this.activeLease) {
      if (this.currentState.phase === 'backoff' || this.currentState.phase === 'blocked') {
        this.failureCount = 0
        this.clearTimers()
        void this.startConnectAttempt()
      }
      return
    }

    if (this.resumeInFlight) return this.resumeInFlight
    const promise = this.runThreeWayResumeRace(this.activeLease, reason).finally(() => {
      if (this.resumeInFlight === promise) {
        this.resumeInFlight = null
      }
    })
    this.resumeInFlight = promise
    return promise
  }

  private async runThreeWayResumeRace(
    lease: EnvironmentConnectionLease & { activeRoute?: ConnectionRoute },
    reason: WakeupReason,
  ): Promise<void> {
    const mobileResume =
      reason === 'application-active-probe' || reason === 'application-active-long'
    const longResume = reason === 'application-active-long'
    const routeKind = lease.activeRoute ? connectionRouteKind(lease.activeRoute) : undefined
    const probeTimeoutMs = longResume
      ? LONG_RESUME_PROBE_TIMEOUT_MS
      : answersQuickly(routeKind)
        ? QUICK_CONNECTION_PROBE_TIMEOUT_MS
        : CONNECTION_PROBE_TIMEOUT_MS

    const replacementAfterMs =
      this.options.resumeReplacementAfterMs ?? RESUME_REPLACEMENT_AFTER_MS
    const hostCheckEveryMs = this.options.resumeHostCheckEveryMs ?? RESUME_HOST_CHECK_EVERY_MS
    const silentAfterMs = this.options.silentSocketCheckAfterMs ?? SILENT_SOCKET_CHECK_AFTER_MS

    const raceAbort = new AbortController()
    let replacementLease: EnvironmentConnectionLease | null = null
    let settled = false

    const cleanupReplacement = () => {
      if (replacementLease) {
        const toClean = replacementLease
        replacementLease = null
        toClean.cleanup()
      }
    }

    type RaceWinner =
      | { kind: 'probe_ok' }
      | { kind: 'probe_failed' }
      | { kind: 'socket_silent' }
      | { kind: 'replacement_ready'; lease: EnvironmentConnectionLease }
      | { kind: 'timeout' }

    // Arm 1 (0ms): Immediate live socket probe
    const armProbe = lease.session
      .probe(raceAbort.signal)
      .then((): RaceWinner => ({ kind: 'probe_ok' }))
      .catch((): RaceWinner => ({ kind: 'probe_failed' }))

    // Arm 2 (150ms on mobileResume): Staggered 3x300ms HTTP pool-flush + silent background replacement dial
    const armReplacement = new Promise<RaceWinner>((resolve) => {
      if (!mobileResume) return
      const startTimer = setTimeout(() => {
        if (raceAbort.signal.aborted) return
        void (async () => {
          // Staggered 3 x 300ms HTTP checks to flush dead Keep-Alive sockets in OS pool
          await this.flushHttpConnectionPool(lease.prepared, hostCheckEveryMs, raceAbort.signal)
          if (raceAbort.signal.aborted) return
          try {
            const connected = await this.driver.connect(
              this.buildAttemptEntry(),
              () => {
                // Silent progress: keep existing live session on screen with zero flicker!
              },
              raceAbort.signal,
            )
            if (raceAbort.signal.aborted) {
              connected.cleanup()
              return
            }
            replacementLease = connected
            resolve({ kind: 'replacement_ready', lease: connected })
          } catch {
            // Replacement failure decides nothing; probe/timeout decides.
          }
        })()
      }, replacementAfterMs)
      raceAbort.signal.addEventListener('abort', () => clearTimeout(startTimer), { once: true })
    })

    // Arm 3 (500ms): inboundFrames vs fresh HTTP checkHost silent-socket detector
    const armSilentDetector = new Promise<RaceWinner>((resolve) => {
      if (reason === 'application-active') return
      const checkTimer = setTimeout(() => {
        if (raceAbort.signal.aborted) return
        void (async () => {
          const startedMs = this.now()
          const framesBefore = lease.session.getInboundFrames()
          const hostCheck = await this.driver.checkHost(lease.prepared, raceAbort.signal)
          if (raceAbort.signal.aborted || hostCheck !== 'answered') return
          if (!answersQuickly(routeKind) && !longResume) {
            const remaining = REMOTE_SILENT_SOCKET_AFTER_MS - (this.now() - startedMs)
            if (remaining > 0) {
              await new Promise<void>((r) => {
                const t = setTimeout(r, remaining)
                raceAbort.signal.addEventListener('abort', () => clearTimeout(t), { once: true })
              })
            }
          }
          if (raceAbort.signal.aborted) return
          if (lease.session.getInboundFrames() === framesBefore) {
            resolve({ kind: 'socket_silent' })
          }
        })()
      }, silentAfterMs)
      raceAbort.signal.addEventListener('abort', () => clearTimeout(checkTimer), { once: true })
    })

    const armTimeout = new Promise<RaceWinner>((resolve) => {
      const timer = setTimeout(() => resolve({ kind: 'timeout' }), probeTimeoutMs)
      raceAbort.signal.addEventListener('abort', () => clearTimeout(timer), { once: true })
    })

    try {
      const winner = await Promise.race([armProbe, armReplacement, armSilentDetector, armTimeout])
      settled = true
      raceAbort.abort()

      if (this.disposed || this.activeLease !== lease) {
        cleanupReplacement()
        return
      }

      if (winner.kind === 'probe_ok') {
        cleanupReplacement()
        if (mobileResume) {
          this.confirmedResumes += 1
          this.publishState({
            ...this.currentState,
            confirmedResumes: this.confirmedResumes,
          })
        }
        return
      }

      if (winner.kind === 'replacement_ready') {
        // Seamless zero-flicker replacement handover!
        const nextLease = winner.lease
        replacementLease = null
        const oldLease = this.activeLease
        this.activeLease = null
        oldLease?.cleanup()
        this.installConnectedLease(nextLease, 1)
        return
      }

      // `socket_silent`, `probe_failed`, or `timeout`: tear down dead socket and reconnect
      cleanupReplacement()
      this.teardownActiveLease()
      this.failureCount = 0
      void this.startConnectAttempt()
    } finally {
      if (!settled) raceAbort.abort()
    }
  }

  private async flushHttpConnectionPool(
    prepared: PreparedConnection,
    everyMs: number,
    signal: AbortSignal,
  ): Promise<void> {
    await new Promise<void>((resolve) => {
      let finished = false
      let completedCount = 0
      const timers: Array<ReturnType<typeof setTimeout>> = []
      const finish = () => {
        if (finished) return
        finished = true
        for (const t of timers) clearTimeout(t)
        resolve()
      }
      const limitTimer = setTimeout(finish, RESUME_HOST_CHECK_LIMIT_MS)
      timers.push(limitTimer)
      signal.addEventListener('abort', finish, { once: true })

      for (let turn = 0; turn < RESUME_HOST_CHECKS; turn += 1) {
        const t = setTimeout(() => {
          if (finished || signal.aborted) return
          void this.driver.checkHost(prepared, signal).then((res) => {
            completedCount += 1
            if (res === 'answered' || completedCount >= RESUME_HOST_CHECKS) {
              finish()
            }
          })
        }, turn * everyMs)
        timers.push(t)
      }
    })
  }

  private buildAttemptEntry(): ConnectionCatalogEntry {
    const preferred = this.preferredRouteId
    this.preferredRouteId = null
    if (!preferred) return this.currentEntry
    const routes = connectionRoutes(this.currentEntry)
    const matched = routes.find((r) => connectionRouteId(r.target) === preferred)
    if (!matched) return this.currentEntry
    return entryWithRoutes(this.currentEntry, [
      matched,
      ...routes.filter((r) => r !== matched),
    ])
  }

  private async startConnectAttempt(): Promise<void> {
    if (this.disposed || !this.desired || this.network === 'offline') return
    if (this.attemptAbort) return

    const switchingToRouteId = this.preferredRouteId
    const attemptNumber = this.failureCount + 1
    const nextGen = this.generation + 1
    const abort = new AbortController()
    this.attemptAbort = abort

    this.publishState({
      desired: true,
      network: this.network,
      phase: 'connecting',
      stage: 'preparing',
      attempt: attemptNumber,
      generation: nextGen,
      lastFailure: this.currentState.lastFailure,
      retryAt: null,
      activeRouteId: null,
      refusedRouteIds: this.refusedRouteIds,
      quietOffline: this.isQuietOfflineCandidate(),
    })

    try {
      const entryForAttempt = this.buildAttemptEntry()
      const lease = await this.driver.connect(
        entryForAttempt,
        (progress) => {
          if (abort.signal.aborted || this.disposed) return
          if ('prepared' in progress) {
            this.publishPrepared(progress.prepared)
            this.publishOpeningSession(
              progress.stage === 'synchronizing' ? (progress.session ?? null) : null,
            )
          } else {
            this.publishOpeningSession(null)
          }
          this.publishState({
            desired: true,
            network: this.network,
            phase: 'connecting',
            stage: progress.stage,
            attempt: attemptNumber,
            generation: nextGen,
            lastFailure: this.currentState.lastFailure,
            retryAt: null,
            activeRouteId:
              'prepared' in progress ? connectionRouteId(progress.prepared.target) : null,
            refusedRouteIds: this.refusedRouteIds,
            quietOffline: this.isQuietOfflineCandidate(),
          })
        },
        abort.signal,
      )

      if (abort.signal.aborted || this.disposed || !this.desired) {
        lease.cleanup()
        return
      }
      this.attemptAbort = null

      if (switchingToRouteId) {
        const landedId = connectionRouteId(lease.prepared.target)
        if (landedId !== switchingToRouteId) {
          this.routeCooldowns.set(switchingToRouteId, this.now() + BETTER_ROUTE_COOLDOWN_MS)
        }
      }

      this.installConnectedLease(lease, attemptNumber)
    } catch (rawErr) {
      if (abort.signal.aborted || this.disposed || !this.desired) {
        if (this.attemptAbort === abort) this.attemptAbort = null
        return
      }
      this.attemptAbort = null
      this.publishOpeningSession(null)

      if (switchingToRouteId) {
        this.routeCooldowns.set(switchingToRouteId, this.now() + BETTER_ROUTE_COOLDOWN_MS)
      }

      const error: ConnectionAttemptError = isConnectionAttemptError(rawErr)
        ? rawErr
        : new ConnectionTransientError({
            reason: 'transport',
            detail: rawErr instanceof Error ? rawErr.message : String(rawErr),
          })

      if (error._tag === 'ConnectionBlockedError') {
        this.publishState({
          desired: true,
          network: this.network,
          phase: 'blocked',
          stage: null,
          attempt: attemptNumber,
          generation: nextGen,
          lastFailure: error,
          retryAt: null,
          activeRouteId: null,
          refusedRouteIds: this.refusedRouteIds,
          quietOffline: this.isQuietOfflineCandidate(),
        })
        return
      }

      this.failureCount += 1
      let delayMs: number
      if (
        error.reason === 'approval-pending' &&
        this.approvalFastRetries < APPROVAL_PENDING_FAST_RETRIES
      ) {
        this.approvalFastRetries += 1
        delayMs = APPROVAL_PENDING_RETRY_DELAY_MS
      } else {
        delayMs = computeRetryDelayMs(this.failureCount, this.random())
      }

      const retryAt = this.now() + delayMs
      this.publishState({
        desired: true,
        network: this.network,
        phase: 'backoff',
        stage: null,
        attempt: attemptNumber,
        generation: nextGen,
        lastFailure: error,
        retryAt,
        activeRouteId: null,
        refusedRouteIds: this.refusedRouteIds,
        quietOffline: this.isQuietOfflineCandidate(),
      })

      this.backoffTimer = setTimeout(() => {
        this.backoffTimer = null
        void this.startConnectAttempt()
      }, delayMs)
    }
  }

  private installConnectedLease(lease: EnvironmentConnectionLease, attemptNumber: number): void {
    const nextGen = ++this.generation
    const connectedAtMs = this.now()
    const routes = connectionRoutes(this.currentEntry)
    const activeRouteId = connectionRouteId(lease.prepared.target)
    const activeRoute = routes.find((r) => connectionRouteId(r.target) === activeRouteId)

    const enrichedLease = { ...lease, activeRoute }
    this.activeLease = enrichedLease
    this.approvalFastRetries = 0

    this.refusedRouteIds = mergeRefusedRouteIds(
      this.refusedRouteIds,
      lease.refusedRouteIds,
      (id) => id !== activeRouteId && routes.some((r) => connectionRouteId(r.target) === id),
    )

    this.publishPrepared(lease.prepared)
    this.publishSession(lease.session)
    this.publishOpeningSession(null)

    this.publishState({
      desired: true,
      network: this.network,
      phase: 'connected',
      stage: null,
      attempt: attemptNumber,
      generation: nextGen,
      lastFailure: null,
      retryAt: null,
      activeRouteId,
      refusedRouteIds: this.refusedRouteIds,
    })

    // Learn reported directEndpoints from descriptor + live WS events
    if (lease.prepared.descriptor?.directEndpoints?.length && activeRoute) {
      void this.handleReportedEndpoints(activeRoute, lease.prepared.descriptor.directEndpoints)
    }
    const unsubEndpoints = lease.session.onEndpointsReported((endpoints) => {
      if (this.activeLease === enrichedLease && activeRoute) {
        void this.handleReportedEndpoints(activeRoute, endpoints)
      }
    })

    // Follow server label changes
    if (
      lease.prepared.descriptor?.label &&
      lease.prepared.descriptor.label !== this.currentEntry.target.label
    ) {
      void this.handleServerLabel(lease.prepared.descriptor.label)
    }

    // Start 60s background preflight loop to hot-switch back to LAN/Tailscale when available!
    const intervalMs = this.options.betterRouteCheckIntervalMs ?? BETTER_ROUTE_CHECK_INTERVAL_MS
    if (this.betterRouteTimer !== null) clearInterval(this.betterRouteTimer)
    this.betterRouteTimer = setInterval(() => {
      if (this.activeLease === enrichedLease) {
        void this.checkBetterRoutes()
      }
    }, intervalMs)

    void lease.session.closed.then((closeErr) => {
      unsubEndpoints()
      if (this.disposed || this.activeLease !== enrichedLease) return
      const stable = this.now() - connectedAtMs >= BACKOFF_RESET_AFTER_MS
      if (stable) this.failureCount = 0
      this.teardownActiveLease()
      if (!this.desired) return

      if (closeErr._tag === 'ConnectionBlockedError') {
        this.publishState({
          desired: true,
          network: this.network,
          phase: 'blocked',
          stage: null,
          attempt: this.failureCount + 1,
          generation: this.generation,
          lastFailure: closeErr,
          retryAt: null,
          activeRouteId: null,
          refusedRouteIds: this.refusedRouteIds,
          quietOffline: this.isQuietOfflineCandidate(),
        })
        return
      }
      void this.startConnectAttempt()
    })
  }

  private async handleReportedEndpoints(
    activeRoute: ConnectionRoute,
    reported: ReadonlyArray<ReportedDirectEndpoint>,
  ): Promise<void> {
    if (!this.options.onLearnRoutes) return
    const updated = await this.options
      .onLearnRoutes({ activeRoute, reported })
      .catch(() => null)
    if (updated && !this.disposed) {
      this.currentEntry = updated
      void this.checkBetterRoutes()
    }
  }

  private async handleServerLabel(label: string): Promise<void> {
    if (!this.options.onFollowLabel) return
    const updated = await this.options.onFollowLabel(label).catch(() => null)
    if (updated && !this.disposed) {
      this.currentEntry = entryWithLabel(this.currentEntry, label)
    }
  }

  /**
   * Checks higher-priority routes when currently connected on a fallback route (route index > 0).
   * - Silent routes back off exponentially (`60s * 2^failures` up to 30m).
   * - If a better route preflights `'ready'`, seamlessly hot-switches to it!
   */
  async checkBetterRoutes(): Promise<void> {
    if (this.disposed || !this.activeLease || this.betterRouteChecking) return
    const lease = this.activeLease
    const routes = connectionRoutes(this.currentEntry)
    const activeId = connectionRouteId(lease.prepared.target)
    const currentIndex = routes.findIndex((r) => connectionRouteId(r.target) === activeId)
    if (currentIndex <= 0) return

    this.betterRouteChecking = true
    const silentGen = this.silentRoutesGeneration
    const now = this.now()

    try {
      const candidates = routes.slice(0, currentIndex).filter((route) => {
        const id = connectionRouteId(route.target)
        const cooldownUntil = this.routeCooldowns.get(id) ?? 0
        const silentUntil = this.silentRoutes.get(id)?.untilMs ?? 0
        return cooldownUntil <= now && silentUntil <= now && usableRoutes(this.currentEntry).some((u) => connectionRouteId(u.target) === id)
      })
      if (candidates.length === 0) return

      const results: RoutePreflight[] = await Promise.all(
        candidates.map((route) => this.driver.preflight(this.currentEntry, route)),
      )

      if (this.silentRoutesGeneration === silentGen) {
        const baseInterval =
          this.options.betterRouteCheckIntervalMs ?? BETTER_ROUTE_CHECK_INTERVAL_MS
        for (const [idx, route] of candidates.entries()) {
          const id = connectionRouteId(route.target)
          if (results[idx] !== 'silent') {
            this.silentRoutes.delete(id)
          } else {
            const failures = (this.silentRoutes.get(id)?.failures ?? 0) + 1
            const delay = Math.min(SILENT_ROUTE_BACKOFF_MAX_MS, baseInterval * 2 ** failures)
            this.silentRoutes.set(id, { failures, untilMs: this.now() + delay })
          }
        }
      }

      if (this.disposed || this.activeLease !== lease) return

      const newlyRefused = candidates
        .filter((_r, idx) => results[idx] === 'refused')
        .map((r) => connectionRouteId(r.target))
      if (newlyRefused.length > 0) {
        this.refusedRouteIds = mergeRefusedRouteIds(
          this.refusedRouteIds,
          newlyRefused,
          () => true,
        )
        if (this.currentState.phase === 'connected') {
          this.publishState({ ...this.currentState, refusedRouteIds: this.refusedRouteIds })
        }
      }

      const readyIndex = results.indexOf('ready')
      if (readyIndex === -1) return

      const betterRouteId = connectionRouteId(candidates[readyIndex]!.target)
      await this.hotSwitchToBetterRoute(lease, betterRouteId)
    } finally {
      this.betterRouteChecking = false
    }
  }

  private async hotSwitchToBetterRoute(
    currentLease: EnvironmentConnectionLease,
    betterRouteId: string,
  ): Promise<void> {
    this.preferredRouteId = betterRouteId
    const entryForUpgrade = this.buildAttemptEntry()
    try {
      // Dial the better route silently BEFORE closing the active fallback lease so there is zero UI drop!
      const upgradedLease = await this.driver.connect(entryForUpgrade, () => {})
      if (this.disposed || !this.desired || this.activeLease !== currentLease) {
        upgradedLease.cleanup()
        return
      }
      const landedId = connectionRouteId(upgradedLease.prepared.target)
      if (landedId !== betterRouteId) {
        this.routeCooldowns.set(betterRouteId, this.now() + BETTER_ROUTE_COOLDOWN_MS)
      }
      const previous = this.activeLease
      this.activeLease = null
      previous?.cleanup()
      this.installConnectedLease(upgradedLease, 1)
    } catch {
      // Flaky better route: cool down for 5 minutes and keep existing working connection untouched!
      this.routeCooldowns.set(betterRouteId, this.now() + BETTER_ROUTE_COOLDOWN_MS)
    }
  }

  private forgetSilentRoutes(): void {
    this.silentRoutesGeneration += 1
    this.silentRoutes.clear()
  }

  private teardownActiveLease(): void {
    if (this.betterRouteTimer !== null) {
      clearInterval(this.betterRouteTimer)
      this.betterRouteTimer = null
    }
    const lease = this.activeLease
    this.activeLease = null
    lease?.cleanup()
    this.publishSession(null)
    this.publishOpeningSession(null)
    this.publishPrepared(null)
  }

  private clearTimers(): void {
    if (this.backoffTimer !== null) {
      clearTimeout(this.backoffTimer)
      this.backoffTimer = null
    }
    if (this.betterRouteTimer !== null) {
      clearInterval(this.betterRouteTimer)
      this.betterRouteTimer = null
    }
  }

  dispose(): void {
    if (this.disposed) return
    this.disposed = true
    this.clearTimers()
    this.attemptAbort?.abort()
    this.attemptAbort = null
    this.teardownActiveLease()
    this.stateListeners.clear()
    this.sessionListeners.clear()
    this.openingSessionListeners.clear()
    this.preparedListeners.clear()
  }
}
