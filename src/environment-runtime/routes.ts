import type {
  DesktopSshEnvironmentTarget,
  ReportedDirectEndpoint,
} from '../api/environmentContracts'
import {
  classifyDirectAddress,
  isLocalLoopbackHost,
  normalizeBaseUrl,
  toWebSocketBaseUrl,
} from './hostClassification'
import type {
  ConnectionCatalogEntry,
  ConnectionRoute,
  ConnectionTarget,
  DirectConnectionProfile,
  PreparedConnection,
} from './model'

export type ConnectionRouteKind =
  | 'loopback'
  | 'lan'
  | 'tailnet'
  | 'vpn'
  | 'public'
  | 'ssh'
  | 'kivio-link'

export const KIVIO_LINK_ROUTE_ID = 'kivio-link'

export const ROUTE_KIND_RANK: Readonly<Record<ConnectionRouteKind, number>> = {
  loopback: 0,
  lan: 1,
  tailnet: 2,
  vpn: 2,
  public: 3,
  ssh: 4,
  'kivio-link': 5,
}

export function connectionRouteId(target: ConnectionTarget): string {
  switch (target.kind) {
    case 'PrimaryLocal':
      return 'primary-local'
    case 'KivioLink':
      return KIVIO_LINK_ROUTE_ID
    case 'Direct':
    case 'Ssh':
      return target.connectionId
  }
}

export function connectionRoutes(entry: ConnectionCatalogEntry): ReadonlyArray<ConnectionRoute> {
  return [{ target: entry.target, profile: entry.profile }, ...(entry.alternateRoutes ?? [])]
}

export function entryWithRoutes(
  entry: ConnectionCatalogEntry,
  routes: ReadonlyArray<ConnectionRoute>,
): ConnectionCatalogEntry {
  const [first, ...rest] = routes
  if (first === undefined) {
    throw new Error('A saved environment needs at least one route.')
  }
  const base: Omit<ConnectionCatalogEntry, 'alternateRoutes'> = {
    target: first.target,
    profile: first.profile,
    enabled: entry.enabled,
    ...(entry.alwaysOn !== undefined ? { alwaysOn: entry.alwaysOn } : {}),
    ...(entry.unsupportedReason !== undefined
      ? { unsupportedReason: entry.unsupportedReason }
      : {}),
  }
  return {
    ...base,
    ...(rest.length > 0 ? { alternateRoutes: rest } : {}),
  }
}

export function routeEntry(
  entry: ConnectionCatalogEntry,
  route: ConnectionRoute,
): ConnectionCatalogEntry {
  return entryWithRoutes(entry, [route])
}

function targetWithLabel(target: ConnectionTarget, label: string): ConnectionTarget {
  return { ...target, label }
}

export function routesWithLabel(
  routes: ReadonlyArray<ConnectionRoute>,
  label: string,
): ReadonlyArray<ConnectionRoute> | null {
  if (routes.every(({ target }) => target.label === label)) return null
  return routes.map((route) => ({
    target: targetWithLabel(route.target, label),
    profile: route.profile ? { ...route.profile, label } : null,
  }))
}

export function entryWithLabel(
  entry: ConnectionCatalogEntry,
  label: string,
): ConnectionCatalogEntry {
  const updated = routesWithLabel(connectionRoutes(entry), label)
  return updated === null ? entry : entryWithRoutes(entry, updated)
}

export function routeHttpBaseUrl(route: ConnectionRoute): string | null {
  if (route.target.kind === 'PrimaryLocal') return route.target.httpBaseUrl
  if (route.profile?.kind === 'DirectProfile') return route.profile.httpBaseUrl
  return null
}

export function routeWsBaseUrl(route: ConnectionRoute): string | null {
  if (route.target.kind === 'PrimaryLocal') return route.target.wsBaseUrl
  if (route.profile?.kind === 'DirectProfile') return route.profile.wsBaseUrl
  return null
}

function routeHostname(route: ConnectionRoute): string | null {
  const httpBaseUrl = routeHttpBaseUrl(route)
  if (!httpBaseUrl) return null
  try {
    return new URL(httpBaseUrl).hostname
  } catch {
    return null
  }
}

export function connectionRouteKind(route: ConnectionRoute): ConnectionRouteKind {
  switch (route.target.kind) {
    case 'KivioLink':
      return 'kivio-link'
    case 'Ssh':
      return 'ssh'
    case 'PrimaryLocal':
    case 'Direct': {
      const hostname = routeHostname(route)
      if (!hostname) return 'public'
      return classifyDirectAddress(
        hostname,
        route.profile?.kind === 'DirectProfile' && route.profile.network === 'tailscale',
      )
    }
  }
}

/**
 * TLS proves who answers and loopback never moves to another machine.
 * Plain HTTP LAN addresses can belong to someone else after switching Wi-Fi,
 * so descriptor results from them are never cached across checks.
 */
export function routeKeepsItsHost(route: ConnectionRoute): boolean {
  if (routeHttpBaseUrl(route)?.startsWith('https:') === true) return true
  return connectionRouteKind(route) === 'loopback'
}

export function isDirectUploadConnection(
  connection: Pick<PreparedConnection, 'target' | 'httpBaseUrl'> | null,
  tailscalePeer = false,
): boolean {
  if (!connection) return false
  if (connection.target.kind !== 'PrimaryLocal' && connection.target.kind !== 'Direct') {
    return false
  }
  try {
    const kind = classifyDirectAddress(new URL(connection.httpBaseUrl).hostname, tailscalePeer)
    return kind === 'loopback' || kind === 'tailnet' || kind === 'vpn'
  } catch {
    return false
  }
}

export function insertRoute(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
  options: { readonly aheadOfSameKind?: boolean } = {},
): ReadonlyArray<ConnectionRoute> {
  const kind = connectionRouteKind(route)
  const rank = ROUTE_KIND_RANK[kind]
  const index = routes.findIndex((existing) => {
    const existingKind = connectionRouteKind(existing)
    return (
      ROUTE_KIND_RANK[existingKind] > rank ||
      (options.aheadOfSameKind === true && existingKind === kind)
    )
  })
  return index === -1
    ? [...routes, route]
    : [...routes.slice(0, index), route, ...routes.slice(index)]
}

export function upsertRoute(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
): ReadonlyArray<ConnectionRoute> {
  const id = connectionRouteId(route.target)
  return routes.some((existing) => connectionRouteId(existing.target) === id)
    ? routes.map((existing) => (connectionRouteId(existing.target) === id ? route : existing))
    : insertRoute(routes, route, { aheadOfSameKind: true })
}

export function sshTargetKey(target: DesktopSshEnvironmentTarget): string {
  return JSON.stringify([
    target.alias,
    target.hostname,
    target.username ?? '',
    target.port ?? 22,
  ])
}

function routeAddressKey(route: ConnectionRoute): string | null {
  if (route.target.kind === 'PrimaryLocal') {
    return `primary:${route.target.httpBaseUrl.replace(/\/+$/, '')}`
  }
  switch (route.profile?.kind) {
    case 'DirectProfile':
      return `direct:${route.profile.httpBaseUrl.replace(/\/+$/, '')}`
    case 'SshProfile':
      return `ssh:${sshTargetKey(route.profile.target)}`
    default:
      return null
  }
}

export function findRouteToSameAddress(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
): ConnectionRoute | undefined {
  const key = routeAddressKey(route)
  return key === null ? undefined : routes.find((existing) => routeAddressKey(existing) === key)
}

export function connectionRouteLabelText(route: ConnectionRoute, zh = false): string {
  switch (connectionRouteKind(route)) {
    case 'kivio-link':
      return 'Kivio Link'
    case 'loopback':
      return zh ? '本机' : 'This device'
    case 'lan':
      return zh ? '局域网 (LAN)' : 'LAN'
    case 'tailnet':
      return routeHttpBaseUrl(route)?.startsWith('https:') === true
        ? 'Tailscale HTTPS'
        : 'Tailscale'
    case 'vpn':
      return 'VPN'
    case 'ssh':
      return route.profile?.kind === 'SshProfile'
        ? `SSH ${route.profile.target.username ? `${route.profile.target.username}@` : ''}${route.profile.target.hostname}`
        : 'SSH'
    case 'public':
      return routeHostname(route) ?? (zh ? '公网直连' : 'Public link')
  }
}

export function connectionRouteAddress(route: ConnectionRoute): string | null {
  if (route.target.kind === 'Ssh') {
    return route.profile?.kind === 'SshProfile' ? route.profile.target.alias : null
  }
  return routeHttpBaseUrl(route)
}

export function learnedConnectionId(
  environmentId: string,
  normalizedUrl: string,
  sharedCredential?: string,
): string {
  const trimmed = normalizedUrl.replace(/\/+$/, '')
  return sharedCredential === undefined
    ? `learned:${environmentId}:${trimmed}`
    : `learned:${environmentId}:${trimmed}@${sharedCredential}`
}

export function credentialConnectionId(connectionId: string): string {
  const at = connectionId.indexOf('@')
  return connectionId.startsWith('learned:') && at !== -1
    ? connectionId.slice(at + 1)
    : connectionId
}

export function isLearnedRoute(route: ConnectionRoute): boolean {
  return route.profile?.kind === 'DirectProfile' && route.profile.learned === true
}

export function isRelayLearnedRoute(route: ConnectionRoute): boolean {
  return (
    route.profile?.kind === 'DirectProfile' &&
    route.profile.learned === true &&
    route.profile.authorization === 'kivio-link'
  )
}

export function signsInThroughKivioLink(route: ConnectionRoute | undefined): boolean {
  return (
    route !== undefined &&
    (route.target.kind === 'KivioLink' || isRelayLearnedRoute(route))
  )
}

export function isPairedOverKivioLink(route: ConnectionRoute): boolean {
  return route.profile?.kind === 'DirectProfile' && route.profile.pairedOver === 'kivio-link'
}

export function hasKivioLinkRoute(entry: ConnectionCatalogEntry): boolean {
  return connectionRoutes(entry).some((r) => r.target.kind === 'KivioLink')
}

export function hasSavedDirectRoute(entry: ConnectionCatalogEntry): boolean {
  return connectionRoutes(entry).some(
    (r) => !isLearnedRoute(r) && r.target.kind === 'Direct',
  )
}

function tokenAllowsPlainHttp(
  routes: ReadonlyArray<ConnectionRoute>,
  credentialId: string,
): boolean {
  const credentialRoute = routes.find((route) => connectionRouteId(route.target) === credentialId)
  if (!credentialRoute) return false
  const kind = connectionRouteKind(credentialRoute)
  return (
    routeHttpBaseUrl(credentialRoute)?.startsWith('http:') === true &&
    (kind === 'lan' || kind === 'public')
  )
}

/**
 * Anti-downgrade guard: prevents a credential paired over HTTPS, Loopback, or Tailscale
 * from ever being sent over a plain `http://` LAN/public learned route.
 */
export function sendsTokenInClear(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
  tailscale?: boolean,
): boolean {
  if (route.profile?.kind !== 'DirectProfile' || route.profile.authorization === 'kivio-link') {
    return false
  }
  if (
    (tailscale ?? route.profile.network === 'tailscale') ||
    !route.profile.httpBaseUrl.startsWith('http:')
  ) {
    return false
  }
  const routeId = connectionRouteId(route.target)
  const credentialId = credentialConnectionId(routeId)
  return credentialId !== routeId && !tokenAllowsPlainHttp(routes, credentialId)
}

export function usableRoutes(entry: ConnectionCatalogEntry): ReadonlyArray<ConnectionRoute> {
  const routes = connectionRoutes(entry)
  return routes.filter((route) => !sendsTokenInClear(routes, route))
}

function withNetwork(route: ConnectionRoute, tailscale: boolean): ConnectionRoute {
  if (route.profile?.kind !== 'DirectProfile') return route
  if ((route.profile.network === 'tailscale') === tailscale) return route
  const nextProfile: DirectConnectionProfile = {
    connectionId: route.profile.connectionId,
    kind: 'DirectProfile',
    environmentId: route.profile.environmentId,
    label: route.profile.label,
    httpBaseUrl: route.profile.httpBaseUrl,
    wsBaseUrl: route.profile.wsBaseUrl,
    ...(route.profile.learned ? { learned: true } : {}),
    ...(route.profile.authorization ? { authorization: route.profile.authorization } : {}),
    ...(tailscale ? { network: 'tailscale' } : {}),
    ...(route.profile.pairedOver ? { pairedOver: route.profile.pairedOver } : {}),
  }
  return { target: route.target, profile: nextProfile }
}

/**
 * Merges host-reported `directEndpoints` into an environment's route list:
 * - Rejects remote-reported `loopback` (`127.0.0.1` / `localhost` / `::1`)
 * - Rejects plain `http:` when `allowInsecure` is false (mixed content from HTTPS page)
 * - Enforces `sendsTokenInClear` anti-downgrade so HTTPS/Tailscale/loopback tokens never leak over plain HTTP!
 */
export function mergeLearnedRoutes(input: {
  readonly entry: ConnectionCatalogEntry
  readonly activeRoute: ConnectionRoute
  readonly reported: ReadonlyArray<ReportedDirectEndpoint>
  readonly allowInsecure: boolean
}): ReadonlyArray<ConnectionRoute> | null {
  const { entry } = input
  const active = input.activeRoute.target
  const saved = connectionRoutes(entry)
  if (active.kind !== 'KivioLink' && active.kind !== 'Direct') {
    return null
  }
  const authorization =
    active.kind === 'KivioLink' ||
    (input.activeRoute.profile?.kind === 'DirectProfile' &&
      input.activeRoute.profile.authorization === 'kivio-link')
      ? ('kivio-link' as const)
      : undefined
  const sharedCredential =
    authorization === undefined && active.kind === 'Direct'
      ? credentialConnectionId(active.connectionId)
      : undefined

  const trimSlash = (value: string) => value.replace(/\/+$/, '')
  const reportedMap = new Map<string, { url: URL; wsBaseUrl?: string }>()
  const tailscaleKeys = new Set<string>()

  for (const endpoint of input.reported) {
    let parsed: URL
    try {
      parsed = new URL(normalizeBaseUrl(endpoint.httpBaseUrl))
    } catch {
      continue
    }
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') continue
    if (parsed.protocol === 'http:' && !input.allowInsecure) continue
    // Never trust a remote-reported loopback address (names client itself, not host).
    if (isLocalLoopbackHost(parsed.hostname)) continue

    const key = trimSlash(parsed.toString())
    reportedMap.set(key, { url: parsed, wsBaseUrl: endpoint.wsBaseUrl })
    if (endpoint.kind === 'tailnet') {
      tailscaleKeys.add(key)
    }
  }

  const known = new Set(
    saved.flatMap((route) => {
      const url = routeHttpBaseUrl(route)
      return url === null || isLearnedRoute(route) ? [] : [trimSlash(url)]
    }),
  )

  const kept = saved.flatMap((route): ReadonlyArray<ConnectionRoute> => {
    const url = routeHttpBaseUrl(route)
    const key = url === null ? null : trimSlash(url)
    if (!isLearnedRoute(route)) {
      return [
        key === null || !reportedMap.has(key)
          ? route
          : withNetwork(route, tailscaleKeys.has(key)),
      ]
    }
    if (key === null || !reportedMap.has(key) || known.has(key)) return []
    if (sendsTokenInClear(saved, route, tailscaleKeys.has(key))) return []
    known.add(key)
    return [withNetwork(route, tailscaleKeys.has(key))]
  })

  let next: ReadonlyArray<ConnectionRoute> = kept
  for (const [key, item] of reportedMap) {
    if (known.has(key)) continue
    if (
      item.url.protocol === 'http:' &&
      sharedCredential !== undefined &&
      !tailscaleKeys.has(key) &&
      !tokenAllowsPlainHttp(saved, sharedCredential)
    ) {
      continue
    }
    const httpBaseUrl = item.url.toString()
    const wsBaseUrl = item.wsBaseUrl
      ? normalizeBaseUrl(item.wsBaseUrl)
      : toWebSocketBaseUrl(httpBaseUrl)
    const connectionId = learnedConnectionId(
      entry.target.environmentId,
      key,
      sharedCredential,
    )
    next = insertRoute(next, {
      target: {
        kind: 'Direct',
        environmentId: entry.target.environmentId,
        label: entry.target.label,
        connectionId,
      },
      profile: {
        kind: 'DirectProfile',
        connectionId,
        environmentId: entry.target.environmentId,
        label: entry.target.label,
        httpBaseUrl,
        wsBaseUrl,
        learned: true,
        ...(authorization ? { authorization } : {}),
        ...(tailscaleKeys.has(key) ? { network: 'tailscale' } : {}),
      },
    })
  }

  const signature = (routes: ReadonlyArray<ConnectionRoute>) =>
    routes
      .map(
        (route) =>
          `${connectionRouteId(route.target)} ${routeHttpBaseUrl(route) ?? ''} ${connectionRouteKind(route)}`,
      )
      .join('\n')

  return signature(saved) === signature(next) ? null : next
}

export function routesAfterRemoving(
  routes: ReadonlyArray<ConnectionRoute>,
  removedId: string,
): ReadonlyArray<ConnectionRoute> {
  const removed = routes.find((route) => connectionRouteId(route.target) === removedId)
  if (removed === undefined) return routes
  return routes.filter((route) => {
    if (route === removed) return false
    if (!isLearnedRoute(route)) return true
    if (isRelayLearnedRoute(route)) {
      return removed.target.kind !== 'KivioLink'
    }
    return credentialConnectionId(connectionRouteId(route.target)) !== removedId
  })
}

/**
 * Clean sign-out from Kivio Link: removes the KivioLink route, any route learned through it,
 * and any direct route paired with a `bindToSessionKey` code minted over Kivio Link.
 */
export function routesAfterSignOut(
  routes: ReadonlyArray<ConnectionRoute>,
): ReadonlyArray<ConnectionRoute> {
  return routes
    .filter((route) => route.target.kind === 'KivioLink' || isPairedOverKivioLink(route))
    .reduce(
      (remaining, route) => routesAfterRemoving(remaining, connectionRouteId(route.target)),
      routes,
    )
}

export function removedWithKivioLink(entry: ConnectionCatalogEntry): boolean {
  return routesAfterSignOut(connectionRoutes(entry)).length === 0
}

export function canRemoveRoute(
  routes: ReadonlyArray<ConnectionRoute>,
  route: ConnectionRoute,
): boolean {
  return (
    !isLearnedRoute(route) && routesAfterRemoving(routes, connectionRouteId(route.target)).length > 0
  )
}

export function pendingRouteOrder(
  pending: ReadonlyArray<string> | null,
  savedIds: ReadonlyArray<string>,
): ReadonlyArray<string> | null {
  if (pending === null || pending.length !== savedIds.length) return null
  const savedSet = new Set(savedIds)
  if (!pending.every((id) => savedSet.has(id))) return null
  return pending.some((id, index) => id !== savedIds[index]) ? pending : null
}
