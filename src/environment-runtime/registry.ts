import {
  clientPrivateStoreRead,
  clientPrivateStoreWrite,
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  desktopSshEnvironmentApi,
  fetchHostResourcesViaRpc,
  getPrimaryLocalBootstrap,
  kivioLinkCloudApi,
  safeIsTauriRuntime,
  type DesktopSshEnvironmentTarget,
  type HostResourcesSnapshot,
  type KivioLinkCloudEnvironment,
  type KivioLinkCloudUser,
} from '../api/environmentContracts'
import { api, type Settings, type SettingsSnapshot, type SettingsVersion } from '../api/tauri'
import {
  EnvironmentAuthorizationService,
  type CloudSessionIdentity,
  type CredentialVault,
  type StoredRelayDpopToken,
} from './authorization'
import { createConnectionDriver, type ConnectionDriver } from './driver'
import { normalizeBaseUrl, toWebSocketBaseUrl } from './hostClassification'
import {
  AVAILABLE_CONNECTION_STATE,
  ConnectionBlockedError,
  supportsHostPhysicalFeatures,
  supportsNativeVoiceHelper,
  type ConnectionCatalogEntry,
  type ConnectionCredential,
  type ConnectionRoute,
  type EnvironmentId,
  type NetworkStatus,
  type SupervisorConnectionState,
} from './model'
import {
  connectionRouteId,
  connectionRoutes,
  entryWithLabel,
  entryWithRoutes,
  findRouteToSameAddress,
  isRelayLearnedRoute,
  mergeLearnedRoutes,
  routesAfterRemoving,
  routesAfterSignOut,
  upsertRoute,
} from './routes'
import { EnvironmentSupervisor, type WakeupReason } from './supervisor'
import {
  EMPTY_SHELL_STATE,
  EnvironmentShellController,
  type EnvironmentShellState,
} from './shellState'

export type LoadBalancingWeightPreset = 'prefer' | 'normal' | 'less' | 'manual'

export const LOAD_BALANCING_PRESET_WEIGHTS: Readonly<Record<LoadBalancingWeightPreset, number>> = {
  prefer: 2.0,
  normal: 1.0,
  less: 0.35,
  manual: 0,
}

export function weightPresetFromNumber(weight: number | undefined): LoadBalancingWeightPreset {
  if (weight === undefined) return 'normal'
  if (weight <= 0) return 'manual'
  if (weight >= 1.5) return 'prefer'
  if (weight < 0.8) return 'less'
  return 'normal'
}

interface PersistedCatalogPayload {
  readonly entries: ConnectionCatalogEntry[]
  readonly removedRelayEnvironmentIds: string[]
  readonly activeEnvironmentId?: string
}

interface PersistedCredentialsPayload {
  readonly direct: Record<string, ConnectionCredential>
  readonly relay: Record<string, StoredRelayDpopToken>
}

interface PersistedCloudSessionPayload {
  readonly user: KivioLinkCloudUser
  readonly accessToken: string
  readonly relayUrl: string
  readonly expiresAt?: string | number | null
}

function createPersistentCredentialVault(): CredentialVault {
  let loaded: PersistedCredentialsPayload | null = null
  let loadPromise: Promise<PersistedCredentialsPayload> | null = null

  const ensureLoaded = async (): Promise<PersistedCredentialsPayload> => {
    if (loaded) return loaded
    if (loadPromise) return loadPromise
    loadPromise = (async () => {
      const raw = await clientPrivateStoreRead('credentials')
      if (raw) {
        try {
          const parsed = JSON.parse(raw) as Partial<PersistedCredentialsPayload>
          loaded = {
            direct: parsed.direct && typeof parsed.direct === 'object' ? parsed.direct : {},
            relay: parsed.relay && typeof parsed.relay === 'object' ? parsed.relay : {},
          }
          return loaded
        } catch {
          // Ignore corrupt JSON
        }
      }
      loaded = { direct: {}, relay: {} }
      return loaded
    })()
    return loadPromise
  }

  const flush = async (payload: PersistedCredentialsPayload) => {
    loaded = payload
    await clientPrivateStoreWrite('credentials', JSON.stringify(payload))
  }

  return {
    async getDirect(connectionId) {
      const state = await ensureLoaded()
      return state.direct[connectionId] ?? null
    },
    async putDirect(connectionId, credential) {
      const state = await ensureLoaded()
      await flush({
        ...state,
        direct: { ...state.direct, [connectionId]: credential },
      })
    },
    async removeDirect(connectionId) {
      const state = await ensureLoaded()
      const nextDirect = { ...state.direct }
      delete nextDirect[connectionId]
      await flush({ ...state, direct: nextDirect })
    },
    async getRelayToken(environmentId) {
      const state = await ensureLoaded()
      return state.relay[environmentId] ?? null
    },
    async putRelayToken(token) {
      const state = await ensureLoaded()
      await flush({
        ...state,
        relay: { ...state.relay, [token.environmentId]: token },
      })
    },
    async removeRelayToken(environmentId) {
      const state = await ensureLoaded()
      const nextRelay = { ...state.relay }
      delete nextRelay[environmentId]
      await flush({ ...state, relay: nextRelay })
    },
  }
}

export interface EnvironmentRuntimeSnapshot {
  readonly activeEnvironmentId: EnvironmentId
  readonly primaryLocalEnvironmentId: EnvironmentId | null
  readonly entries: ReadonlyArray<ConnectionCatalogEntry>
  readonly states: Readonly<Record<EnvironmentId, SupervisorConnectionState>>
  readonly cloudUser: KivioLinkCloudUser | null
  readonly cloudRelayUrl: string
  readonly cloudEnvironments: ReadonlyArray<KivioLinkCloudEnvironment>
  readonly weights: Readonly<Record<EnvironmentId, number>>
  readonly resources: Readonly<
    Record<EnvironmentId, { snapshot: HostResourcesSnapshot; receivedAt: number }>
  >
  readonly autoBalanceDrafts: boolean
}

export interface EnvironmentRegistryOptions {
  readonly vault?: CredentialVault
  readonly auth?: EnvironmentAuthorizationService
  readonly driver?: ConnectionDriver
  readonly allowInsecureLearnedRoutes?: () => boolean
}

export class EnvironmentRegistry {
  readonly vault: CredentialVault
  readonly auth: EnvironmentAuthorizationService
  readonly driver: ConnectionDriver
  private readonly allowInsecureLearnedRoutes: () => boolean

  private readonly entries = new Map<EnvironmentId, ConnectionCatalogEntry>()
  private readonly supervisors = new Map<EnvironmentId, EnvironmentSupervisor>()
  private readonly shellControllers = new Map<EnvironmentId, EnvironmentShellController>()
  private readonly states = new Map<EnvironmentId, SupervisorConnectionState>()
  private readonly platformManagedIds = new Set<EnvironmentId>()
  private readonly removedRelayIds = new Set<EnvironmentId>()
  private readonly weights = new Map<EnvironmentId, number>()
  private readonly resources = new Map<
    EnvironmentId,
    { snapshot: HostResourcesSnapshot; receivedAt: number }
  >()
  private readonly remoteSettingsSnapshots = new Map<EnvironmentId, SettingsSnapshot>()

  private primaryLocalEnvironmentId: EnvironmentId | null = null
  private primaryBearerToken: string | null = null
  private reusedPrimaryDaemon = false
  private activeEnvironmentId: EnvironmentId = 'local'
  private autoBalanceDrafts = false
  private relayGeneration = 0
  private cloudSession: PersistedCloudSessionPayload | null = null
  private cloudEnvironments: KivioLinkCloudEnvironment[] = []
  private networkStatus: NetworkStatus =
    typeof navigator !== 'undefined' && navigator.onLine === false ? 'offline' : 'online'
  private started = false
  private startPromise: Promise<void> | null = null
  private snapshotCache: EnvironmentRuntimeSnapshot | null = null
  private readonly listeners = new Set<() => void>()

  constructor(options: EnvironmentRegistryOptions = {}) {
    this.vault = options.vault ?? createPersistentCredentialVault()
    this.auth =
      options.auth ??
      new EnvironmentAuthorizationService({
        vault: this.vault,
        getCloudSession: () => this.getCloudSessionIdentity(),
        clientLabel: safeIsTauriRuntime() ? 'Kivio Desktop' : 'Kivio Web',
        clientDeviceType: safeIsTauriRuntime() ? 'desktop' : 'unknown',
      })
    this.driver =
      options.driver ??
      createConnectionDriver({
        auth: this.auth,
        getPrimaryBearerToken: () => this.primaryBearerToken,
      })
    this.allowInsecureLearnedRoutes =
      options.allowInsecureLearnedRoutes ??
      (() => typeof window === 'undefined' || window.location?.protocol !== 'https:')
  }

  private getCloudSessionIdentity(): CloudSessionIdentity | null {
    if (!this.cloudSession?.accessToken) return null
    return {
      accountId: this.cloudSession.user.id,
      email: this.cloudSession.user.email,
      accessToken: this.cloudSession.accessToken,
      relayUrl: this.cloudSession.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL,
    }
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  private notify(): void {
    this.snapshotCache = null
    for (const listener of this.listeners) listener()
  }

  getSnapshot = (): EnvironmentRuntimeSnapshot => {
    if (this.snapshotCache) return this.snapshotCache
    const statesObj: Record<EnvironmentId, SupervisorConnectionState> = {}
    for (const [id] of this.entries) {
      if (this.isEmbeddedPrimaryLocal(id)) {
        // Embedded in-process Tauri backend is always connected locally
        statesObj[id] = {
          desired: true,
          network: 'online',
          phase: 'connected',
          stage: null,
          attempt: 1,
          generation: 1,
          lastFailure: null,
          retryAt: null,
          activeRouteId: 'primary-local',
          refusedRouteIds: [],
        }
      } else {
        statesObj[id] = this.states.get(id) ?? AVAILABLE_CONNECTION_STATE
      }
    }
    const weightsObj: Record<EnvironmentId, number> = {}
    for (const [id, w] of this.weights) weightsObj[id] = w
    const resourcesObj: Record<
      EnvironmentId,
      { snapshot: HostResourcesSnapshot; receivedAt: number }
    > = {}
    for (const [id, res] of this.resources) resourcesObj[id] = res

    this.snapshotCache = {
      activeEnvironmentId: this.activeEnvironmentId,
      primaryLocalEnvironmentId: this.primaryLocalEnvironmentId,
      entries: Array.from(this.entries.values()),
      states: statesObj,
      cloudUser: this.cloudSession?.user ?? null,
      cloudRelayUrl: this.cloudSession?.relayUrl ?? DEFAULT_KIVIO_LINK_PUBLIC_URL,
      cloudEnvironments: this.cloudEnvironments,
      weights: weightsObj,
      resources: resourcesObj,
      autoBalanceDrafts: this.autoBalanceDrafts,
    }
    return this.snapshotCache
  }

  isEmbeddedPrimaryLocal(environmentId: EnvironmentId = this.activeEnvironmentId): boolean {
    return (
      environmentId === this.primaryLocalEnvironmentId &&
      safeIsTauriRuntime() &&
      !this.reusedPrimaryDaemon
    )
  }

  async start(): Promise<void> {
    if (this.started) {
      if (this.startPromise) await this.startPromise
      return
    }
    this.started = true
    this.startPromise = this.runStart()
    await this.startPromise
  }

  private async runStart(): Promise<void> {
    // 1. Register PrimaryLocal on Desktop
    if (safeIsTauriRuntime()) {
      const localBootstrap = await getPrimaryLocalBootstrap()
      const envId = localBootstrap?.environmentId ?? 'primary-local'
      const label = localBootstrap?.label ?? 'This Mac / PC'
      const httpBaseUrl = localBootstrap?.httpBaseUrl ?? 'http://127.0.0.1:3773/'
      const wsBaseUrl = localBootstrap?.wsBaseUrl ?? 'ws://127.0.0.1:3773/'
      this.primaryLocalEnvironmentId = envId
      this.primaryBearerToken = localBootstrap?.bearerToken ?? null
      this.reusedPrimaryDaemon = localBootstrap?.reusedDaemon === true
      this.activeEnvironmentId = envId
      this.platformManagedIds.add(envId)

      const primaryEntry: ConnectionCatalogEntry = {
        target: {
          kind: 'PrimaryLocal',
          environmentId: envId,
          label,
          httpBaseUrl,
          wsBaseUrl,
        },
        profile: null,
        enabled: true,
        pinned: true,
        alwaysOn: localBootstrap?.descriptor?.alwaysOn ?? undefined,
      }
      this.entries.set(envId, primaryEntry)
      if (this.reusedPrimaryDaemon && this.primaryBearerToken) {
        this.ensureSupervisor(primaryEntry)
      }
    }

    // 2. Load persisted catalog, weights, and cloud session
    const [rawCatalog, rawLoadBal, rawCloud] = await Promise.all([
      clientPrivateStoreRead('catalog'),
      clientPrivateStoreRead('load_balancing'),
      clientPrivateStoreRead('cloud_session'),
    ])

    if (rawLoadBal) {
      try {
        const parsed = JSON.parse(rawLoadBal) as {
          weights?: Record<string, number>
          autoBalanceDrafts?: boolean
        }
        if (parsed.weights) {
          for (const [k, v] of Object.entries(parsed.weights)) {
            if (typeof v === 'number' && Number.isFinite(v)) this.weights.set(k, v)
          }
        }
        if (typeof parsed.autoBalanceDrafts === 'boolean') {
          this.autoBalanceDrafts = parsed.autoBalanceDrafts
        }
      } catch {
        // Ignore corrupt load balancing settings
      }
    }

    let persistedActiveId: string | null = null
    if (rawCatalog) {
      try {
        const parsed = JSON.parse(rawCatalog) as Partial<PersistedCatalogPayload>
        if (typeof parsed.activeEnvironmentId === 'string') {
          persistedActiveId = parsed.activeEnvironmentId
        }
        for (const removedId of parsed.removedRelayEnvironmentIds ?? []) {
          this.removedRelayIds.add(removedId)
        }
        for (const entry of parsed.entries ?? []) {
          if (!this.platformManagedIds.has(entry.target.environmentId)) {
            this.entries.set(entry.target.environmentId, entry)
            this.ensureSupervisor(entry)
          }
        }
      } catch {
        // Ignore corrupt catalog
      }
    }

    if (!safeIsTauriRuntime() && persistedActiveId && this.entries.has(persistedActiveId)) {
      this.activeEnvironmentId = persistedActiveId
    } else if (!this.entries.has(this.activeEnvironmentId)) {
      const firstId = this.entries.keys().next().value
      if (typeof firstId === 'string') this.activeEnvironmentId = firstId
    }

    if (rawCloud) {
      try {
        const parsed = JSON.parse(rawCloud) as PersistedCloudSessionPayload
        if (parsed?.accessToken && parsed?.user?.id) {
          this.cloudSession = parsed
          void this.refreshCloudEnvironments()
        }
      } catch {
        // Ignore corrupt cloud session
      }
    }

    if (typeof window !== 'undefined') {
      window.addEventListener('online', () => this.handleBrowserNetwork('online'))
      window.addEventListener('offline', () => this.handleBrowserNetwork('offline'))
      document.addEventListener('visibilitychange', () => {
        if (document.visibilityState === 'visible') {
          this.broadcastWakeup('application-active-probe')
        }
      })
    }

    this.notify()
  }

  private handleBrowserNetwork(status: NetworkStatus): void {
    this.networkStatus = status
    for (const sup of this.supervisors.values()) {
      sup.setNetworkStatus(status)
    }
  }

  broadcastWakeup(reason: WakeupReason): void {
    for (const sup of this.supervisors.values()) {
      void sup.wakeup(reason)
    }
  }

  private hasOtherAvailableEnvironments(excludeId: EnvironmentId): boolean {
    for (const [id, entry] of this.entries) {
      if (id === excludeId || !entry.enabled) continue
      if (entry.target.kind === 'PrimaryLocal' && safeIsTauriRuntime()) return true
      const state = this.states.get(id)
      if (state?.phase === 'connected' || state?.phase === 'connecting') return true
    }
    return false
  }

  private ensureSupervisor(entry: ConnectionCatalogEntry): EnvironmentSupervisor {
    const envId = entry.target.environmentId
    const existing = this.supervisors.get(envId)
    if (existing) {
      existing.updateEntry(entry)
      return existing
    }
    const supervisor = new EnvironmentSupervisor({
      entry,
      driver: this.driver,
      initialNetwork: this.networkStatus,
      hasOtherAvailableEnvironments: () => this.hasOtherAvailableEnvironments(envId),
      onLearnRoutes: async ({ activeRoute, reported }) => {
        const current = this.entries.get(envId)
        if (!current) return null
        const merged = mergeLearnedRoutes({
          entry: current,
          activeRoute,
          reported,
          allowInsecure: this.allowInsecureLearnedRoutes(),
        })
        if (!merged) return null
        const nextEntry = entryWithRoutes(current, merged)
        this.entries.set(envId, nextEntry)
        await this.persistCatalog()
        this.notify()
        return nextEntry
      },
      onFollowLabel: async (label) => {
        const current = this.entries.get(envId)
        if (!current || current.target.label === label) return null
        const nextEntry = entryWithLabel(current, label)
        this.entries.set(envId, nextEntry)
        await this.persistCatalog()
        this.notify()
        return nextEntry
      },
    })
    this.states.set(envId, supervisor.getState())
    supervisor.subscribeState((nextState) => {
      this.states.set(envId, nextState)
      this.notify()
    })
    this.supervisors.set(envId, supervisor)
    const shellController = new EnvironmentShellController({
      environmentId: envId,
      supervisor,
    })
    this.shellControllers.set(envId, shellController)
    void shellController.init()
    return supervisor
  }

  private async persistCatalog(): Promise<void> {
    const persistedEntries = Array.from(this.entries.values()).filter(
      (entry) => !this.platformManagedIds.has(entry.target.environmentId),
    )
    const payload: PersistedCatalogPayload = {
      entries: persistedEntries,
      removedRelayEnvironmentIds: Array.from(this.removedRelayIds),
      activeEnvironmentId: this.activeEnvironmentId,
    }
    await clientPrivateStoreWrite('catalog', JSON.stringify(payload))
  }

  private async persistLoadBalancing(): Promise<void> {
    const weights: Record<string, number> = {}
    for (const [k, v] of this.weights) weights[k] = v
    await clientPrivateStoreWrite(
      'load_balancing',
      JSON.stringify({ weights, autoBalanceDrafts: this.autoBalanceDrafts }),
    )
  }

  setActiveEnvironment(environmentId: EnvironmentId): void {
    if (this.activeEnvironmentId === environmentId) return
    this.activeEnvironmentId = environmentId
    if (!safeIsTauriRuntime()) {
      void this.persistCatalog()
    }
    this.notify()
  }

  getShellController(environmentId: EnvironmentId): EnvironmentShellController | undefined {
    return this.shellControllers.get(environmentId)
  }

  getShellState(environmentId: EnvironmentId): EnvironmentShellState {
    return this.shellControllers.get(environmentId)?.getState() ?? EMPTY_SHELL_STATE
  }

  isActiveHostPhysicalCapable(): boolean {
    const entry = this.entries.get(this.activeEnvironmentId)
    const sup = this.supervisors.get(this.activeEnvironmentId)
    if (!entry) return safeIsTauriRuntime()
    return supportsHostPhysicalFeatures(entry.target, sup?.getPrepared()?.descriptor)
  }

  isActiveNativeVoiceCapable(): boolean {
    const entry = this.entries.get(this.activeEnvironmentId)
    const sup = this.supervisors.get(this.activeEnvironmentId)
    if (!entry) return safeIsTauriRuntime()
    return supportsNativeVoiceHelper(entry.target, sup?.getPrepared()?.descriptor)
  }

  getSupervisor(environmentId: EnvironmentId): EnvironmentSupervisor | undefined {
    return this.supervisors.get(environmentId)
  }

  async setLoadBalancingWeight(environmentId: EnvironmentId, weight: number): Promise<void> {
    this.weights.set(environmentId, weight)
    await this.persistLoadBalancing()
    this.notify()
  }

  async setAutoBalanceDrafts(enabled: boolean): Promise<void> {
    this.autoBalanceDrafts = enabled
    await this.persistLoadBalancing()
    this.notify()
  }

  async refreshHostResources(): Promise<void> {
    const tasks: Array<Promise<void>> = []
    for (const [envId, entry] of this.entries) {
      if (!entry.enabled) continue
      if (this.isEmbeddedPrimaryLocal(envId)) {
        tasks.push(
          fetchHostResourcesViaRpc().then((snap) => {
            if (snap) {
              this.resources.set(envId, { snapshot: snap, receivedAt: Date.now() })
            }
          }),
        )
        continue
      }
      const session = this.supervisors.get(envId)?.getSession()
      if (!session) continue
      tasks.push(
        fetchHostResourcesViaRpc((cmd, args) => session.invokeRpc(cmd, args)).then((snap) => {
          if (snap) {
            this.resources.set(envId, { snapshot: snap, receivedAt: Date.now() })
          }
        }),
      )
    }
    await Promise.allSettled(tasks)
    this.notify()
  }

  /**
   * Pairs a direct HTTP/HTTPS route using a 5-minute pairing code (or `#pair=` link).
   */
  async pairDirectEnvironment(input: {
    readonly httpBaseUrl: string
    readonly pairingCode: string
    readonly expectedEnvironmentId?: EnvironmentId
    readonly pairedOverKivioLink?: {
      readonly generation: number
      readonly learnedRouteId: string
    }
  }): Promise<ConnectionCatalogEntry> {
    const base = normalizeBaseUrl(input.httpBaseUrl)
    const wsBase = toWebSocketBaseUrl(base)
    const exchanged = await this.auth.exchangeDirectPairingCode({
      httpBaseUrl: base,
      pairingCode: input.pairingCode,
      expectedEnvironmentId: input.expectedEnvironmentId,
    })
    const envId = exchanged.descriptor.environmentId
    const label = exchanged.descriptor.label
    const connectionId = `direct:${envId}:${base.replace(/\/+$/, '')}`

    const incomingRoute: ConnectionRoute = {
      target: {
        kind: 'Direct',
        environmentId: envId,
        label,
        connectionId,
      },
      profile: {
        kind: 'DirectProfile',
        connectionId,
        environmentId: envId,
        label,
        httpBaseUrl: base,
        wsBaseUrl: wsBase,
        ...(input.pairedOverKivioLink ? { pairedOver: 'kivio-link' } : {}),
      },
    }

    const previous = this.entries.get(envId)
    if (input.pairedOverKivioLink) {
      if (input.pairedOverKivioLink.generation !== this.relayGeneration) {
        throw new ConnectionBlockedError({
          reason: 'authentication',
          detail: 'Kivio Link account changed during direct pairing.',
        })
      }
      const existingRoutes = previous ? connectionRoutes(previous) : []
      const sameAddr = findRouteToSameAddress(existingRoutes, incomingRoute)
      if (
        !sameAddr ||
        connectionRouteId(sameAddr.target) !== input.pairedOverKivioLink.learnedRouteId ||
        !isRelayLearnedRoute(sameAddr)
      ) {
        throw new ConnectionBlockedError({
          reason: 'configuration',
          detail: 'This learned route changed or was removed while pairing.',
        })
      }
    }

    await this.vault.putDirect(connectionId, exchanged.credential)

    let nextEntry: ConnectionCatalogEntry
    if (previous) {
      const existingRoutes = connectionRoutes(previous)
      const sameAddr = findRouteToSameAddress(existingRoutes, incomingRoute)
      const filtered = existingRoutes.filter(
        (r) =>
          r !== sameAddr ||
          connectionRouteId(r.target) === connectionRouteId(incomingRoute.target),
      )
      nextEntry = entryWithLabel(
        entryWithRoutes(previous, upsertRoute(filtered, incomingRoute)),
        label,
      )
    } else {
      nextEntry = {
        target: incomingRoute.target,
        profile: incomingRoute.profile,
        enabled: true,
        alwaysOn: exchanged.descriptor.alwaysOn ?? undefined,
      }
    }

    this.removedRelayIds.delete(envId)
    this.entries.set(envId, nextEntry)
    this.ensureSupervisor(nextEntry).retryNow()
    await this.persistCatalog()
    this.notify()
    return nextEntry
  }

  /**
   * 1-Click Direct Route Pairing (`bindToSessionKey`):
   * Over an active `Kivio Link` session, asks the host to mint a one-time pairing code
   * cryptographically bound to this device's DPoP key thumbprint, then immediately redeems
   * it on the learned LAN/Tailscale URL and marks `pairedOver: "kivio-link"`.
   */
  async pairLearnedRouteDirectly(
    environmentId: EnvironmentId,
    learnedRouteId: string,
  ): Promise<ConnectionCatalogEntry> {
    const entry = this.entries.get(environmentId)
    if (!entry) throw new Error(`Environment ${environmentId} is not registered.`)
    const route = connectionRoutes(entry).find(
      (r) => connectionRouteId(r.target) === learnedRouteId,
    )
    if (!route || route.profile?.kind !== 'DirectProfile' || !isRelayLearnedRoute(route)) {
      throw new Error('Route is not a Kivio Link learned direct route.')
    }
    const session = this.supervisors.get(environmentId)?.getSession()
    if (!session) {
      throw new Error('Connect to the host first before pairing a direct route.')
    }
    const currentGen = this.relayGeneration
    const pairing = await session.invokeRpc<{ code: string }>('remote_web_create_pairing', {
      preferredBaseUrl: route.profile.httpBaseUrl,
      bindToSessionKey: true,
    })
    return this.pairDirectEnvironment({
      httpBaseUrl: route.profile.httpBaseUrl,
      pairingCode: pairing.code,
      expectedEnvironmentId: environmentId,
      pairedOverKivioLink: {
        generation: currentGen,
        learnedRouteId,
      },
    })
  }

  /**
   * Connects and registers a Desktop-managed SSH environment.
   */
  async addSshEnvironment(target: DesktopSshEnvironmentTarget): Promise<ConnectionCatalogEntry> {
    const lease = await desktopSshEnvironmentApi.connect(target)
    if (lease.bearerToken) {
      await this.vault.putDirect(lease.connectionId, {
        kind: 'BearerCredential',
        token: lease.bearerToken,
      })
    }
    const sshRoute: ConnectionRoute = {
      target: {
        kind: 'Ssh',
        environmentId: lease.environmentId,
        label: lease.label,
        connectionId: lease.connectionId,
      },
      profile: {
        kind: 'SshProfile',
        connectionId: lease.connectionId,
        environmentId: lease.environmentId,
        label: lease.label,
        target: lease.target,
      },
    }
    const previous = this.entries.get(lease.environmentId)
    const nextEntry: ConnectionCatalogEntry = previous
      ? entryWithLabel(
          entryWithRoutes(previous, upsertRoute(connectionRoutes(previous), sshRoute)),
          lease.label,
        )
      : {
          target: sshRoute.target,
          profile: sshRoute.profile,
          enabled: true,
        }
    this.entries.set(lease.environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
    return nextEntry
  }

  async reorderRoutes(environmentId: EnvironmentId, routeIds: ReadonlyArray<string>): Promise<void> {
    if (this.platformManagedIds.has(environmentId)) return
    const entry = this.entries.get(environmentId)
    if (!entry) return
    const current = connectionRoutes(entry)
    const byId = new Map(current.map((r) => [connectionRouteId(r.target), r]))
    if (routeIds.length !== current.length || !routeIds.every((id) => byId.has(id))) return
    const ordered = routeIds.map((id) => byId.get(id)!)
    const nextEntry = entryWithRoutes(entry, ordered)
    this.entries.set(environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
  }

  async removeRoute(environmentId: EnvironmentId, routeId: string): Promise<void> {
    if (this.platformManagedIds.has(environmentId)) return
    const entry = this.entries.get(environmentId)
    if (!entry) return
    const remaining = routesAfterRemoving(connectionRoutes(entry), routeId)
    if (remaining.length === 0) {
      await this.removeEnvironment(environmentId)
      return
    }
    await this.vault.removeDirect(routeId)
    const nextEntry = entryWithRoutes(entry, remaining)
    this.entries.set(environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
  }

  async removeEnvironment(environmentId: EnvironmentId): Promise<void> {
    if (this.platformManagedIds.has(environmentId)) {
      throw new Error('Primary local environment cannot be removed.')
    }
    const entry = this.entries.get(environmentId)
    if (!entry) return
    if (connectionRoutes(entry).some((r) => r.target.kind === 'KivioLink')) {
      this.removedRelayIds.add(environmentId)
    }
    const sup = this.supervisors.get(environmentId)
    const shellCtrl = this.shellControllers.get(environmentId)
    this.supervisors.delete(environmentId)
    this.shellControllers.delete(environmentId)
    this.states.delete(environmentId)
    shellCtrl?.dispose()
    sup?.dispose()

    for (const route of connectionRoutes(entry)) {
      if (route.target.kind === 'Direct') {
        await this.vault.removeDirect(route.target.connectionId)
      } else if (route.target.kind === 'Ssh') {
        await desktopSshEnvironmentApi.disconnect(route.target.connectionId).catch(() => {})
        await this.vault.removeDirect(route.target.connectionId)
      }
    }
    await this.vault.removeRelayToken(environmentId)
    this.entries.delete(environmentId)
    this.remoteSettingsSnapshots.delete(environmentId)

    if (this.activeEnvironmentId === environmentId) {
      this.activeEnvironmentId =
        this.primaryLocalEnvironmentId ??
        this.entries.keys().next().value ??
        'local'
    }
    await this.persistCatalog()
    this.notify()
  }

  async setEnvironmentEnabled(environmentId: EnvironmentId, enabled: boolean): Promise<void> {
    const entry = this.entries.get(environmentId)
    if (!entry) return
    const nextEntry: ConnectionCatalogEntry = { ...entry, enabled }
    this.entries.set(environmentId, nextEntry)
    this.ensureSupervisor(nextEntry)
    await this.persistCatalog()
    this.notify()
  }

  retryEnvironment(environmentId: EnvironmentId): void {
    this.supervisors.get(environmentId)?.retryNow()
  }

  // ---- Kivio Link Cloud Account & Auto-Adoption ----

  async setCloudSession(input: {
    readonly user: KivioLinkCloudUser
    readonly accessToken: string
    readonly relayUrl?: string
    readonly expiresAt?: string | number | null
  }): Promise<KivioLinkCloudUser> {
    const relayUrl = (input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL).trim()
    this.cloudSession = {
      user: input.user,
      accessToken: input.accessToken,
      relayUrl,
      expiresAt: input.expiresAt ?? null,
    }
    await clientPrivateStoreWrite('cloud_session', JSON.stringify(this.cloudSession))
    this.broadcastWakeup('credentials-changed')
    await this.refreshCloudEnvironments()
    this.notify()
    return input.user
  }

  async signInKivioLink(input: {
    readonly email: string
    readonly password: string
    readonly displayName?: string
    readonly register?: boolean
    readonly relayUrl?: string
  }): Promise<KivioLinkCloudUser> {
    const relayUrl = (input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL).trim()
    const authRes = input.register
      ? await kivioLinkCloudApi.register({
          relayUrl,
          email: input.email,
          password: input.password,
          displayName: input.displayName,
        })
      : await kivioLinkCloudApi.login({
          relayUrl,
          email: input.email,
          password: input.password,
        })

    return this.setCloudSession({
      user: authRes.user,
      accessToken: authRes.accessToken,
      relayUrl,
      expiresAt: authRes.expiresAt,
    })
  }

  async signOutKivioLink(): Promise<void> {
    this.relayGeneration += 1
    this.cloudSession = null
    this.cloudEnvironments = []
    this.removedRelayIds.clear()
    await clientPrivateStoreWrite('cloud_session', null)

    for (const [envId, entry] of Array.from(this.entries.entries())) {
      if (this.platformManagedIds.has(envId)) continue
      const remaining = routesAfterSignOut(connectionRoutes(entry))
      await this.vault.removeRelayToken(envId)
      if (remaining.length === 0) {
        const sup = this.supervisors.get(envId)
        const shellCtrl = this.shellControllers.get(envId)
        this.supervisors.delete(envId)
        this.shellControllers.delete(envId)
        this.states.delete(envId)
        shellCtrl?.dispose()
        sup?.dispose()
        this.entries.delete(envId)
      } else if (remaining.length !== connectionRoutes(entry).length) {
        const nextEntry = entryWithRoutes(entry, remaining)
        this.entries.set(envId, nextEntry)
        this.ensureSupervisor(nextEntry)
      }
    }

    if (!this.entries.has(this.activeEnvironmentId)) {
      this.activeEnvironmentId =
        this.primaryLocalEnvironmentId ??
        this.entries.keys().next().value ??
        'local'
    }
    this.broadcastWakeup('credentials-changed')
    await this.persistCatalog()
    this.notify()
  }

  async refreshCloudEnvironments(): Promise<ReadonlyArray<KivioLinkCloudEnvironment>> {
    const session = this.cloudSession
    if (!session?.accessToken) return []
    const capturedGen = this.relayGeneration
    const listed = await kivioLinkCloudApi.listEnvironments({
      relayUrl: session.relayUrl,
      accessToken: session.accessToken,
    })
    if (capturedGen !== this.relayGeneration) return []
    this.cloudEnvironments = listed

    let changed = false
    for (const cloudEnv of listed) {
      if (this.platformManagedIds.has(cloudEnv.environmentId)) continue
      if (this.removedRelayIds.has(cloudEnv.environmentId)) continue
      if (this.entries.has(cloudEnv.environmentId)) {
        const existing = this.entries.get(cloudEnv.environmentId)!
        if (
          cloudEnv.descriptor?.alwaysOn !== undefined &&
          existing.alwaysOn !== cloudEnv.descriptor.alwaysOn
        ) {
          this.entries.set(cloudEnv.environmentId, {
            ...existing,
            alwaysOn: cloudEnv.descriptor.alwaysOn ?? undefined,
          })
          changed = true
        }
        continue
      }
      const adopted: ConnectionCatalogEntry = {
        target: {
          kind: 'KivioLink',
          environmentId: cloudEnv.environmentId,
          label: cloudEnv.label || cloudEnv.environmentId,
        },
        profile: null,
        enabled: true,
        alwaysOn: cloudEnv.descriptor?.alwaysOn ?? undefined,
      }
      this.entries.set(cloudEnv.environmentId, adopted)
      this.ensureSupervisor(adopted)
      changed = true
    }

    if (changed) {
      await this.persistCatalog()
    }
    this.notify()
    return listed
  }

  async adoptRemovedCloudEnvironment(environmentId: EnvironmentId): Promise<void> {
    this.removedRelayIds.delete(environmentId)
    await this.refreshCloudEnvironments()
  }

  getCloudAccessToken(): string | null {
    return this.cloudSession?.accessToken ?? null
  }

  // ---- Scoped Remote Environment Settings CAS (Strict No-Fallback Guarantee) ----

  /**
   * Reads settings for a specific `environmentId`.
   * NEVER falls back to `PrimaryLocal` when a remote environment is offline!
   */
  async readEnvironmentSettings(environmentId: EnvironmentId): Promise<SettingsSnapshot> {
    const entry = this.entries.get(environmentId)
    if (!entry) {
      throw new Error(`Environment ${environmentId} is not registered.`)
    }
    if (this.isEmbeddedPrimaryLocal(environmentId)) {
      return api.getSettings()
    }
    const session = this.supervisors.get(environmentId)?.getSession()
    if (!session) {
      throw new Error(
        `Environment "${entry.target.label}" is currently offline. Settings cannot be read or redirected to another machine.`,
      )
    }
    const snapshot = await session.invokeRpc<SettingsSnapshot>('get_settings')
    this.remoteSettingsSnapshots.set(environmentId, snapshot)
    return snapshot
  }

  /**
   * Saves settings for a specific `environmentId` using `{ epoch, revision }` CAS.
   * NEVER falls back to `PrimaryLocal` when a remote environment is offline!
   */
  async saveEnvironmentSettings(
    environmentId: EnvironmentId,
    settings: Settings,
    expectedVersion: SettingsVersion,
  ): Promise<SettingsSnapshot> {
    const entry = this.entries.get(environmentId)
    if (!entry) {
      throw new Error(`Environment ${environmentId} is not registered.`)
    }
    if (this.isEmbeddedPrimaryLocal(environmentId)) {
      return api.saveSettings(settings, expectedVersion)
    }
    const session = this.supervisors.get(environmentId)?.getSession()
    if (!session) {
      throw new Error(
        `Environment "${entry.target.label}" is offline. Refusing to write settings to local host.`,
      )
    }
    const saved = await session.invokeRpc<SettingsSnapshot>('save_settings', {
      settings,
      expectedVersion,
    })
    this.remoteSettingsSnapshots.set(environmentId, saved)
    return saved
  }

  dispose(): void {
    for (const shellCtrl of this.shellControllers.values()) {
      shellCtrl.dispose()
    }
    this.shellControllers.clear()
    for (const sup of this.supervisors.values()) {
      sup.dispose()
    }
    this.supervisors.clear()
    this.states.clear()
    this.listeners.clear()
  }
}

let sharedRegistry: EnvironmentRegistry | null = null

export function getSharedEnvironmentRegistry(): EnvironmentRegistry {
  if (!sharedRegistry) {
    sharedRegistry = new EnvironmentRegistry()
  }
  return sharedRegistry
}

export function resetSharedEnvironmentRegistryForTest(): void {
  sharedRegistry?.dispose()
  sharedRegistry = null
}
