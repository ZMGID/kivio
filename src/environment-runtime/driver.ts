import {
  desktopSshEnvironmentApi,
  type DesktopSshEnvironmentTarget,
} from '../api/environmentContracts'
import {
  fetchEnvironmentDescriptor,
  type EnvironmentAuthorizationService,
} from './authorization'
import { joinBaseUrlPath } from './hostClassification'
import {
  ConnectionBlockedError,
  ConnectionTransientError,
  isConnectionAttemptError,
  isHostCredentialRefusal,
  type ConnectionAttemptError,
  type ConnectionAttemptStage,
  type ConnectionCatalogEntry,
  type ConnectionRoute,
  type PreparedConnection,
} from './model'
import {
  connectionRouteId,
  connectionRoutes,
  credentialConnectionId,
  routeHttpBaseUrl,
  routeKeepsItsHost,
  sendsTokenInClear,
  usableRoutes,
} from './routes'
import {
  openEnvironmentRpcSession,
  type EnvironmentRpcSession,
  type WebSocketFactory,
} from './session'

export const ROUTE_CHECK_TIMEOUT_MS = 2_500
export const ROUTE_CHECK_HEAD_START_MS = 500

export type RouteCheck = 'answered' | 'silent' | 'unchecked'
export type RoutePreflight = 'ready' | 'refused' | 'unprepared' | 'silent' | 'unchecked'
export type RouteOrder = 'responsive' | 'saved'

export type ConnectionDriverProgress =
  | { readonly stage: 'preparing' }
  | {
      readonly stage: Exclude<ConnectionAttemptStage, 'preparing'>
      readonly prepared: PreparedConnection
      readonly session?: EnvironmentRpcSession
    }

export interface RouteConnection {
  readonly prepared: PreparedConnection
  readonly session: EnvironmentRpcSession
  readonly cleanup: () => void
}

export interface EnvironmentConnectionLease extends RouteConnection {
  readonly refusedRouteIds: ReadonlyArray<string>
}

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return Promise.resolve()
  return new Promise((resolve) => {
    const onAbort = () => {
      clearTimeout(timer)
      resolve()
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

type RouteAttemptResult =
  | { readonly ok: true; readonly value: RouteConnection }
  | { readonly ok: false; readonly failure: ConnectionAttemptError }

/**
 * Races all usable routes for an environment:
 * - Fires zero-credential `checkRoute` probes concurrently on all routes.
 * - In `'responsive'` mode (default), gives preferred direct routes a shared **500ms head-start window**:
 *   if a direct LAN/Tailscale route answers within 500ms, it connects immediately; if silent at 500ms,
 *   the driver immediately advances to lower-priority routes (such as `Kivio Link`) instead of waiting
 *   out the full 2.5s LAN timeout when away from home!
 */
export async function connectOverRoutes(input: {
  readonly entry: ConnectionCatalogEntry
  readonly checkRoute: (route: ConnectionRoute, signal: AbortSignal) => Promise<RouteCheck>
  readonly connectRoute: (route: ConnectionRoute, signal: AbortSignal) => Promise<RouteConnection>
  readonly routeOrder?: RouteOrder
  readonly headStartMs?: number
  readonly signal?: AbortSignal
}): Promise<EnvironmentConnectionLease> {
  const routes = usableRoutes(input.entry)
  const routeOrder = input.routeOrder ?? 'responsive'
  const headStartMs = input.headStartMs ?? ROUTE_CHECK_HEAD_START_MS

  if (routes.length === 0) {
    throw new ConnectionBlockedError({
      reason: 'configuration',
      detail: `${input.entry.target.label} has no usable route that satisfies transport security.`,
      hop: 'device',
    })
  }

  let transient: ConnectionAttemptError | undefined
  let firstTransient: ConnectionAttemptError | undefined
  let blocked: ConnectionAttemptError | undefined
  let relayRefused: ConnectionAttemptError | undefined
  const refusedRouteIds: string[] = []

  const attempt = async (route: ConnectionRoute): Promise<RouteAttemptResult> => {
    if (input.signal?.aborted) {
      return {
        ok: false,
        failure: new ConnectionTransientError({
          reason: 'transport',
          detail: 'Connection attempt interrupted.',
        }),
      }
    }
    try {
      const connected = await input.connectRoute(route, input.signal ?? new AbortController().signal)
      return { ok: true, value: connected }
    } catch (rawErr) {
      const failure: ConnectionAttemptError = isConnectionAttemptError(rawErr)
        ? rawErr
        : new ConnectionTransientError({
            reason: 'transport',
            detail: rawErr instanceof Error ? rawErr.message : String(rawErr),
          })
      if (failure._tag === 'ConnectionTransientError') {
        transient ??= failure
        firstTransient ??= failure
      } else if (failure.hop === 'relay' || failure.hop === 'tunnel') {
        relayRefused ??= failure
      } else {
        blocked ??= failure
      }
      if (isHostCredentialRefusal(failure)) {
        refusedRouteIds.push(connectionRouteId(route.target))
      }
      return { ok: false, failure }
    }
  }

  if (routes.length === 1) {
    const single = await attempt(routes[0]!)
    if (!single.ok) throw single.failure
    return { ...single.value, refusedRouteIds }
  }

  const checkAbort = new AbortController()
  const onParentAbort = () => checkAbort.abort()
  input.signal?.addEventListener('abort', onParentAbort, { once: true })

  try {
    const checks = routes.map((route) =>
      input.checkRoute(route, checkAbort.signal).catch((): RouteCheck => 'silent'),
    )
    const headStartPromise =
      routeOrder === 'responsive'
        ? sleep(headStartMs, checkAbort.signal).then((): RouteCheck => 'silent')
        : null

    const silent: Array<{ readonly route: ConnectionRoute; readonly index: number }> = []
    const stillSilent: Array<{ readonly route: ConnectionRoute; readonly index: number }> = []

    for (const [index, route] of routes.entries()) {
      const check =
        headStartPromise === null
          ? await checks[index]!
          : await Promise.race([checks[index]!, headStartPromise])
      if (check === 'silent') {
        const bucket = headStartPromise === null ? stillSilent : silent
        bucket.push({ route, index })
        continue
      }
      const res = await attempt(route)
      if (res.ok) return { ...res.value, refusedRouteIds }
      if (res.failure.reason === 'unsupported') throw res.failure
    }

    while (silent.length > 0) {
      const winner = await Promise.race(
        silent.map((candidate, position) =>
          checks[candidate.index]!.then((check) => ({ candidate, position, check })),
        ),
      )
      silent.splice(winner.position, 1)
      if (winner.check === 'silent') {
        stillSilent.push(winner.candidate)
        continue
      }
      const res = await attempt(winner.candidate.route)
      if (res.ok) return { ...res.value, refusedRouteIds }
      if (res.failure.reason === 'unsupported') throw res.failure
    }

    stillSilent.sort((a, b) => a.index - b.index)
    for (const { route } of stillSilent) {
      if (transient !== undefined) break
      const res = await attempt(route)
      if (res.ok) return { ...res.value, refusedRouteIds }
      if (res.failure.reason === 'unsupported') throw res.failure
      if ((blocked ?? relayRefused) !== undefined) transient = undefined
    }

    throw (
      transient ??
      blocked ??
      firstTransient ??
      relayRefused ??
      new ConnectionTransientError({
        reason: 'endpoint-unavailable',
        detail: `${input.entry.target.label} did not answer on any saved route.`,
      })
    )
  } finally {
    checkAbort.abort()
    input.signal?.removeEventListener('abort', onParentAbort)
  }
}

export async function preflightRoute(
  check: () => Promise<RouteCheck>,
  prepare: () => Promise<unknown>,
): Promise<RoutePreflight> {
  const checked = await check()
  if (checked !== 'answered') return checked
  try {
    await prepare()
    return 'ready'
  } catch (err) {
    return isConnectionAttemptError(err) && isHostCredentialRefusal(err)
      ? 'refused'
      : 'unprepared'
  }
}

export interface ConnectionDriver {
  connect(
    entry: ConnectionCatalogEntry,
    reportProgress: (progress: ConnectionDriverProgress) => void,
    signal?: AbortSignal,
  ): Promise<EnvironmentConnectionLease>
  preflight(
    entry: ConnectionCatalogEntry,
    route: ConnectionRoute,
    signal?: AbortSignal,
  ): Promise<RoutePreflight>
  checkHost(prepared: PreparedConnection, signal?: AbortSignal): Promise<RouteCheck>
}

export interface CreateConnectionDriverOptions {
  readonly auth: EnvironmentAuthorizationService
  readonly getPrimaryBearerToken?: () => string | null
  readonly connectSsh?: (target: DesktopSshEnvironmentTarget) => Promise<{
    httpBaseUrl: string
    wsBaseUrl: string
    bearerToken?: string
  }>
  readonly fetchImpl?: typeof fetch
  readonly createWebSocket?: WebSocketFactory
  readonly routeOrder?: RouteOrder
  readonly headStartMs?: number
  readonly checkTimeoutMs?: number
  readonly pingIntervalMs?: number
  readonly pingTimeoutMs?: number
}

export function createConnectionDriver(options: CreateConnectionDriverOptions): ConnectionDriver {
  const { auth } = options
  const fetchFn = options.fetchImpl ?? ((input, init) => fetch(input, init))
  const checkTimeoutMs = options.checkTimeoutMs ?? ROUTE_CHECK_TIMEOUT_MS

  const checkDescriptor = async (
    httpBaseUrl: string,
    environmentId: string,
    keepsItsHost: boolean,
    signal?: AbortSignal,
  ): Promise<RouteCheck> => {
    try {
      const descriptor = await fetchEnvironmentDescriptor({
        httpBaseUrl,
        timeoutMs: checkTimeoutMs,
        fetchImpl: fetchFn,
        signal,
      })
      auth.rememberCheckedDescriptor(httpBaseUrl, descriptor, keepsItsHost)
      return descriptor.environmentId === environmentId ? 'answered' : 'silent'
    } catch {
      auth.rememberCheckedDescriptor(httpBaseUrl, null, keepsItsHost)
      return 'silent'
    }
  }

  const checkRoute = async (
    entry: ConnectionCatalogEntry,
    route: ConnectionRoute,
    signal?: AbortSignal,
  ): Promise<RouteCheck> => {
    const httpBaseUrl = routeHttpBaseUrl(route)
    if (httpBaseUrl === null) return 'unchecked'
    return checkDescriptor(
      httpBaseUrl,
      entry.target.environmentId,
      routeKeepsItsHost(route),
      signal,
    )
  }

  const prepareRoute = async (
    route: ConnectionRoute,
    signal?: AbortSignal,
  ): Promise<PreparedConnection> => {
    switch (route.target.kind) {
      case 'PrimaryLocal': {
        const bearerToken = options.getPrimaryBearerToken?.() ?? null
        if (bearerToken) {
          const authorized = await auth.authorizeBearer({
            expectedEnvironmentId: route.target.environmentId,
            httpBaseUrl: route.target.httpBaseUrl,
            wsBaseUrl: route.target.wsBaseUrl,
            bearerToken,
            signal,
          })
          return { ...authorized, target: route.target }
        }
        // Same-origin or embedded desktop loopback connection
        const descriptor = await auth
          .verifyDirectEndpoint({
            expectedEnvironmentId: route.target.environmentId,
            httpBaseUrl: route.target.httpBaseUrl,
            signal,
          })
          .catch(() => undefined)
        const ticketUrl = joinBaseUrlPath(route.target.httpBaseUrl, '/api/v1/auth/ws-ticket')
        const res = await fetchFn(ticketUrl, {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'X-Remote-Client': '1' },
          signal,
        })
        if (!res.ok) {
          throw new ConnectionBlockedError({
            reason: 'authentication',
            detail: 'Local session requires authentication.',
            httpStatus: res.status,
            hop: 'server',
            via: 'direct',
          })
        }
        const data = (await res.json()) as { ticket?: string }
        const wsUrl = new URL(joinBaseUrlPath(route.target.wsBaseUrl, '/ws/v1'))
        wsUrl.searchParams.set('ticket', data.ticket ?? '')
        wsUrl.searchParams.set('ackWindow', '16')
        return {
          environmentId: route.target.environmentId,
          label: descriptor?.label ?? route.target.label,
          httpBaseUrl: route.target.httpBaseUrl,
          socketUrl: wsUrl.toString(),
          httpAuthorization: { kind: 'SameOriginCookie' },
          target: route.target,
          descriptor,
        }
      }

      case 'KivioLink': {
        const authorized = await auth.authorizeKivioLinkDpop({
          expectedEnvironmentId: route.target.environmentId,
          signal,
        })
        return { ...authorized, target: route.target }
      }

      case 'Direct': {
        if (!route.profile || route.profile.kind !== 'DirectProfile') {
          throw new ConnectionBlockedError({
            reason: 'configuration',
            detail: `Missing profile for direct route ${route.target.connectionId}.`,
            hop: 'device',
            via: 'direct',
          })
        }
        if (route.profile.authorization === 'kivio-link') {
          const authorized = await auth.authorizeKivioLinkDpop({
            expectedEnvironmentId: route.target.environmentId,
            directEndpoint: {
              httpBaseUrl: route.profile.httpBaseUrl,
              wsBaseUrl: route.profile.wsBaseUrl,
            },
            signal,
          })
          return { ...authorized, target: route.target }
        }
        const credentialId = credentialConnectionId(route.target.connectionId)
        const authorized = await auth.authorizeDirectDpop({
          expectedEnvironmentId: route.target.environmentId,
          connectionId: credentialId,
          httpBaseUrl: route.profile.httpBaseUrl,
          wsBaseUrl: route.profile.wsBaseUrl,
          signal,
        })
        return { ...authorized, target: route.target }
      }

      case 'Ssh': {
        if (!route.profile || route.profile.kind !== 'SshProfile') {
          throw new ConnectionBlockedError({
            reason: 'configuration',
            detail: `Missing SSH target profile for ${route.target.connectionId}.`,
            hop: 'device',
            via: 'direct',
          })
        }
        const sshConnect = options.connectSsh ?? desktopSshEnvironmentApi.connect
        const lease = await sshConnect(route.profile.target)
        if (lease.bearerToken) {
          const authorized = await auth.authorizeBearer({
            expectedEnvironmentId: route.target.environmentId,
            httpBaseUrl: lease.httpBaseUrl,
            wsBaseUrl: lease.wsBaseUrl,
            bearerToken: lease.bearerToken,
            signal,
          })
          return { ...authorized, target: route.target }
        }
        const authorized = await auth.authorizeDirectDpop({
          expectedEnvironmentId: route.target.environmentId,
          connectionId: route.target.connectionId,
          httpBaseUrl: lease.httpBaseUrl,
          wsBaseUrl: lease.wsBaseUrl,
          signal,
        })
        return { ...authorized, target: route.target }
      }
    }
  }

  return {
    async connect(entry, reportProgress, signal) {
      reportProgress({ stage: 'preparing' })
      return connectOverRoutes({
        entry,
        routeOrder: options.routeOrder,
        headStartMs: options.headStartMs,
        signal,
        checkRoute: (route, checkSig) => checkRoute(entry, route, checkSig),
        connectRoute: async (route, routeSignal) => {
          reportProgress({ stage: 'preparing' })
          const prepared = await prepareRoute(route, routeSignal)
          reportProgress({ stage: 'opening', prepared })

          const renewalAbort = new AbortController()
          const session = openEnvironmentRpcSession({
            prepared,
            auth,
            createWebSocket: options.createWebSocket,
            fetchImpl: fetchFn,
            pingIntervalMs: options.pingIntervalMs,
            pingTimeoutMs: options.pingTimeoutMs,
          })

          try {
            reportProgress({ stage: 'synchronizing', prepared, session })
            await session.ready
            if (prepared.httpAuthorization.kind === 'Dpop') {
              auth.startPreExpiryRenewalLoop({
                environmentId: prepared.environmentId,
                initialExpiresAtEpochMs: prepared.httpAuthorization.expiresAtEpochMs,
                directConnection: prepared.httpAuthorization.directConnection,
                onRenewed: (nextAuth) => session.updateHttpAuthorization(nextAuth),
                signal: renewalAbort.signal,
              })
            }
            return {
              prepared,
              session,
              cleanup: () => {
                renewalAbort.abort()
                session.close()
              },
            }
          } catch (err) {
            renewalAbort.abort()
            session.close()
            throw err
          }
        },
      })
    },

    async preflight(entry, route, signal) {
      if (sendsTokenInClear(connectionRoutes(entry), route)) {
        return 'silent'
      }
      return preflightRoute(
        () => checkRoute(entry, route, signal),
        () => prepareRoute(route, signal),
      )
    },

    async checkHost(prepared, signal) {
      return checkDescriptor(
        prepared.httpBaseUrl,
        prepared.environmentId,
        prepared.httpBaseUrl.startsWith('https:'),
        signal,
      )
    },
  }
}
