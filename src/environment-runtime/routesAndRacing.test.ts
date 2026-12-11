import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  connectOverRoutes,
  type ConnectionDriver,
  type EnvironmentConnectionLease,
  type RouteCheck,
  type RoutePreflight,
} from './driver'
import type { ConnectionCatalogEntry, ConnectionRoute, PreparedConnection } from './model'
import {
  connectionRouteId,
  connectionRouteKind,
  connectionRoutes,
  entryWithRoutes,
  insertRoute,
  mergeLearnedRoutes,
  ROUTE_KIND_RANK,
  routesAfterSignOut,
  sendsTokenInClear,
  usableRoutes,
} from './routes'
import type { EnvironmentRpcSession } from './session'
import { EnvironmentSupervisor } from './supervisor'

function makeDirectRoute(
  envId: string,
  connectionId: string,
  httpBaseUrl: string,
  opts?: {
    network?: 'tailscale'
    learned?: boolean
    authorization?: 'kivio-link'
    pairedOver?: 'kivio-link'
  },
): ConnectionRoute {
  const wsBaseUrl = httpBaseUrl.replace(/^http/, 'ws')
  return {
    target: {
      kind: 'Direct',
      environmentId: envId,
      label: 'Studio',
      connectionId,
    },
    profile: {
      kind: 'DirectProfile',
      connectionId,
      environmentId: envId,
      label: 'Studio',
      httpBaseUrl,
      wsBaseUrl,
      ...opts,
    },
  }
}

function makeRelayRoute(envId: string): ConnectionRoute {
  return {
    target: {
      kind: 'KivioLink',
      environmentId: envId,
      label: 'Studio',
    },
    profile: null,
  }
}

function makeFakeSession(prepared: PreparedConnection): EnvironmentRpcSession {
  return {
    prepared,
    ready: Promise.resolve({ protocolVersion: 1, environmentId: prepared.environmentId }),
    closed: new Promise(() => {}),
    getInboundFrames: () => 5,
    isAwaitingReply: () => false,
    updateHttpAuthorization: vi.fn(),
    probe: vi.fn(async () => {}),
    sendFrame: vi.fn(),
    subscribeFrames: () => () => {},
    onEndpointsReported: () => () => {},
    invokeRpc: vi.fn(async () => ({}) as never),
    fetchAuthorized: vi.fn(async () => new Response('{}', { status: 200 })),
    close: vi.fn(),
  }
}

describe('Multi-Route Priority, Anti-Downgrade, 500ms Head-Start Racing & 60s Hot-Switching', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('ranks route priorities strictly: loopback > lan > tailnet/vpn > public > ssh > kivio-link', () => {
    const loopback = makeDirectRoute('env-1', 'c-loop', 'http://127.0.0.1:8787')
    const lan = makeDirectRoute('env-1', 'c-lan', 'http://192.168.1.40:8787')
    const tailnet = makeDirectRoute('env-1', 'c-ts', 'https://studio.tail123.ts.net', {
      network: 'tailscale',
    })
    const pub = makeDirectRoute('env-1', 'c-pub', 'https://kivio.example.com')
    const ssh: ConnectionRoute = {
      target: { kind: 'Ssh', environmentId: 'env-1', label: 'Studio', connectionId: 'c-ssh' },
      profile: {
        kind: 'SshProfile',
        connectionId: 'c-ssh',
        environmentId: 'env-1',
        label: 'Studio',
        target: { alias: 'studio', hostname: 'studio.internal' },
      },
    }
    const relay = makeRelayRoute('env-1')

    expect(ROUTE_KIND_RANK[connectionRouteKind(loopback)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(lan)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(lan)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(tailnet)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(tailnet)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(pub)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(pub)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(ssh)],
    )
    expect(ROUTE_KIND_RANK[connectionRouteKind(ssh)]).toBeLessThan(
      ROUTE_KIND_RANK[connectionRouteKind(relay)],
    )

    let ordered: ReadonlyArray<ConnectionRoute> = [relay]
    for (const candidate of [ssh, pub, tailnet, lan, loopback]) {
      ordered = insertRoute(ordered, candidate)
    }
    expect(ordered.map(connectionRouteKind)).toEqual([
      'loopback',
      'lan',
      'tailnet',
      'public',
      'ssh',
      'kivio-link',
    ])
  })

  it('rejects loopback in mergeLearnedRoutes and blocks HTTPS/Tailscale token downgrade to plain HTTP LAN', () => {
    const httpsPublic = makeDirectRoute('env-1', 'c-https', 'https://studio.example.com')
    const relay = makeRelayRoute('env-1')
    const baseEntry: ConnectionCatalogEntry = entryWithRoutes(
      { target: httpsPublic.target, profile: httpsPublic.profile, enabled: true },
      [httpsPublic, relay],
    )

    // Learned from HTTPS route: loopback MUST be ignored, and plain HTTP LAN MUST NOT share the HTTPS credential!
    const mergedFromHttps = mergeLearnedRoutes({
      entry: baseEntry,
      activeRoute: httpsPublic,
      allowInsecure: true,
      reported: [
        { httpBaseUrl: 'http://127.0.0.1:8787' },
        { httpBaseUrl: 'http://192.168.1.88:8787' },
        { httpBaseUrl: 'https://studio.tail99.ts.net' },
      ],
    })
    expect(mergedFromHttps).not.toBeNull()
    const kinds = mergedFromHttps!.map(connectionRouteKind)
    expect(kinds).not.toContain('loopback')
    expect(kinds).not.toContain('lan')
    expect(kinds).toContain('tailnet')

    // Direct verification of sendsTokenInClear on a forged learned plain-HTTP route referencing c-https
    const forgedHttpLan = makeDirectRoute(
      'env-1',
      'learned:env-1:http://192.168.1.88:8787@c-https',
      'http://192.168.1.88:8787',
      { learned: true },
    )
    const entryWithForged = entryWithRoutes(baseEntry, [forgedHttpLan, httpsPublic, relay])
    expect(sendsTokenInClear(connectionRoutes(entryWithForged), forgedHttpLan)).toBe(true)
    expect(usableRoutes(entryWithForged).map((r) => connectionRouteId(r.target))).toEqual([
      'c-https',
      'kivio-link',
    ])
  })

  it('cleans up kivio-link, relay-learned, and pairedOver kivio-link routes on sign-out while preserving manual direct routes', () => {
    const manualDirect = makeDirectRoute('env-1', 'c-manual', 'https://manual.example.com')
    const pairedOverRelay = makeDirectRoute('env-1', 'c-paired', 'http://192.168.1.50:8787', {
      pairedOver: 'kivio-link',
    })
    const relayLearned = makeDirectRoute('env-1', 'learned:env-1:http://192.168.1.51:8787', 'http://192.168.1.51:8787', {
      learned: true,
      authorization: 'kivio-link',
    })
    const relay = makeRelayRoute('env-1')

    const remaining = routesAfterSignOut([pairedOverRelay, relayLearned, manualDirect, relay])
    expect(remaining).toEqual([manualDirect])
  })

  it('connectOverRoutes gives direct routes a 500ms head-start and immediately advances to Kivio Link when LAN is silent', async () => {
    const lan = makeDirectRoute('env-1', 'c-lan', 'http://192.168.1.40:8787')
    const relay = makeRelayRoute('env-1')
    const entry: ConnectionCatalogEntry = entryWithRoutes(
      { target: lan.target, profile: lan.profile, enabled: true },
      [lan, relay],
    )

    const connectedOrder: string[] = []
    const connectPromise = connectOverRoutes({
      entry,
      headStartMs: 500,
      checkRoute: async (route) => {
        if (route.target.kind === 'KivioLink') return 'unchecked'
        // LAN is unreachable away from home (takes 2500ms to time out)
        await new Promise((resolve) => setTimeout(resolve, 2_500))
        return 'silent'
      },
      connectRoute: async (route) => {
        const id = connectionRouteId(route.target)
        connectedOrder.push(id)
        const prepared: PreparedConnection = {
          environmentId: 'env-1',
          label: 'Studio',
          target: route.target,
          httpBaseUrl: 'https://api.eastforceglobal.com/kivio-link/t/env-1',
          socketUrl: 'wss://api.eastforceglobal.com/kivio-link/t/env-1/ws/v1',
          httpAuthorization: { kind: 'Bearer', token: 'tok' },
        }
        return {
          prepared,
          session: makeFakeSession(prepared),
          cleanup: () => {},
        }
      },
    })

    // At 499ms, head-start is still waiting for LAN
    await vi.advanceTimersByTimeAsync(499)
    expect(connectedOrder).toEqual([])

    // At 500ms, head-start expires and immediately dials Kivio Link without waiting 2500ms!
    await vi.advanceTimersByTimeAsync(2)
    const lease = await connectPromise
    expect(connectedOrder).toEqual(['kivio-link'])
    expect(lease.prepared.target.kind).toBe('KivioLink')
  })

  it('EnvironmentSupervisor seamlessly hot-switches from Kivio Link up to LAN on the 60s background upgrade check', async () => {
    const lan = makeDirectRoute('env-1', 'c-lan', 'http://192.168.1.40:8787')
    const relay = makeRelayRoute('env-1')
    const entry: ConnectionCatalogEntry = entryWithRoutes(
      { target: lan.target, profile: lan.profile, enabled: true },
      [lan, relay],
    )

    let lanReachable = false
    let nowMs = 1_000_000

    const driver: ConnectionDriver = {
      connect: vi.fn(async (targetEntry, reportProgress): Promise<EnvironmentConnectionLease> => {
        const chosen =
          lanReachable && connectionRoutes(targetEntry)[0]?.target.kind === 'Direct'
            ? lan
            : relay
        const prepared: PreparedConnection = {
          environmentId: 'env-1',
          label: 'Studio',
          target: chosen.target,
          httpBaseUrl:
            chosen.target.kind === 'Direct'
              ? 'http://192.168.1.40:8787'
              : 'https://api.eastforceglobal.com/kivio-link/t/env-1',
          socketUrl: 'ws://192.168.1.40:8787/ws/v1',
          httpAuthorization: { kind: 'Bearer', token: 'tok' },
        }
        const session = makeFakeSession(prepared)
        reportProgress({ stage: 'opening', prepared, session })
        return {
          prepared,
          session,
          cleanup: vi.fn(),
          refusedRouteIds: [],
        }
      }),
      preflight: vi.fn(async (_entry, route): Promise<RoutePreflight> => {
        if (connectionRouteId(route.target) === 'c-lan') {
          return lanReachable ? 'ready' : 'silent'
        }
        return 'ready'
      }),
      checkHost: vi.fn(async (): Promise<RouteCheck> => 'answered'),
    }

    const supervisor = new EnvironmentSupervisor({
      entry,
      driver,
      now: () => nowMs,
      betterRouteCheckIntervalMs: 60_000,
    })

    await vi.advanceTimersByTimeAsync(10)
    expect(supervisor.getState().phase).toBe('connected')
    expect(supervisor.getState().activeRouteId).toBe('kivio-link')

    // Return home to Wi-Fi: LAN becomes reachable at the 60s background upgrade interval
    lanReachable = true
    nowMs += 60_000
    await vi.advanceTimersByTimeAsync(60_000)

    expect(supervisor.getState().phase).toBe('connected')
    expect(supervisor.getState().activeRouteId).toBe('c-lan')
    supervisor.dispose()
  })
})
