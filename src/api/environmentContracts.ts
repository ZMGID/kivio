import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

export function safeIsTauriRuntime(): boolean {
  if (typeof window === 'undefined') return false
  if (typeof document !== 'undefined' && document.documentElement?.dataset?.remoteWeb === '1') {
    return false
  }
  return '__TAURI_INTERNALS__' in window
}

export const DEFAULT_KIVIO_LINK_PUBLIC_URL = 'https://api.eastforceglobal.com/kivio-link'

export type EnvironmentPlatformOs = 'darwin' | 'linux' | 'windows' | 'unknown'
export type EnvironmentPlatformArch = 'arm64' | 'x64' | 'other'
export type EnvironmentMachineKind =
  | 'server'
  | 'cloud'
  | 'linux'
  | 'desktop'
  | 'laptop'
  | 'mac-mini'
  | 'mac-studio'

export interface ExecutionEnvironmentPlatform {
  os: EnvironmentPlatformOs | string
  arch: EnvironmentPlatformArch | string
  machine?: EnvironmentMachineKind | string | null
}

export interface ReportedDirectEndpoint {
  httpBaseUrl: string
  wsBaseUrl?: string
  kind?: 'lan' | 'tailnet' | 'vpn' | 'public' | string
}

export interface ExecutionEnvironmentCapabilities {
  repositoryIdentity?: boolean
  connectionProbe?: boolean
  accessTokenRenewal?: boolean
  sessionKeyPairing?: boolean
  attachmentUploads?: boolean
  previewTunnelSetting?: boolean
  peerLinks?: boolean
  mcpModeLimitHeader?: boolean
  linkFence?: boolean
  linkThreadStream?: boolean
  linkClientPairing?: boolean
  linkPairingForLink?: boolean
  threadHandoff?: boolean
  threadImport?: boolean
  shellThreadFamilies?: boolean
  shellOlderSettled?: boolean
  wsAckWindow?: number
  hostPhysicalTools?: boolean
  nativeVoiceHelper?: boolean
  [key: string]: unknown
}

export interface ExecutionEnvironmentDescriptor {
  environmentId: string
  label: string
  serverVersion: string
  protocolVersion?: number
  orchestrationProtocolVersion?: number
  dbMigration?: string | number | null
  databaseMigration?: string | number | null
  platform: ExecutionEnvironmentPlatform
  alwaysOn?: boolean | null
  directEndpoints?: ReportedDirectEndpoint[]
  capabilities: ExecutionEnvironmentCapabilities
}

export interface HostResourcesSnapshot {
  cpuCount: number
  cpuUtilization: number | null
  availableMemoryBytes: number
  totalMemoryBytes: number
  sampledAt: number
}

export interface PrimaryLocalBootstrapInfo {
  environmentId: string
  label: string
  httpBaseUrl: string
  wsBaseUrl: string
  bearerToken?: string | null
  reusedDaemon: boolean
  descriptor?: ExecutionEnvironmentDescriptor | null
}

export interface KivioLinkCloudUser {
  id: string
  userId?: string
  email: string
  displayName?: string | null
  emailVerified?: boolean
  createdAt?: string | number
}

export interface KivioLinkAuthResult {
  user: KivioLinkCloudUser
  accessToken: string
  tokenType?: string
  expiresAt?: string | number | null
}

export interface KivioLinkManagedEndpoint {
  httpBaseUrl: string
  wsBaseUrl: string
  providerKind?: string
}

export interface KivioLinkCloudEnvironment {
  environmentId: string
  label: string
  status: 'online' | 'offline'
  endpoint?: KivioLinkManagedEndpoint | null
  offlineReason?: 'tunnel_released' | string | null
  endpointFailure?: string | null
  endpointStatus?: number | null
  descriptor?: ExecutionEnvironmentDescriptor | null
  linkedAt?: string | number | null
  checkedAt?: string | number | null
  generation?: number
  holdWebhooksWhileOffline?: boolean
  notificationsEnabled?: boolean
}

export interface KivioLinkHostRequest {
  requestId: string
  id?: string
  status: 'pending' | 'approved' | 'rejected' | 'linked' | 'expired' | string
  environmentId: string
  environmentPublicKey?: string
  hostKeyThumbprint?: string
  verificationCode?: string
  label: string
  managedTunnelsEnabled?: boolean
  reported?: {
    hostName?: string
    platform?: string
    arch?: string
    version?: string
  } | null
  createdAt: string | number
  lastSeenAt?: string | number
  expiresAt: string | number
  decidedAt?: string | number | null
}

export interface KivioLinkConnectResult {
  environmentId: string
  endpoint: KivioLinkManagedEndpoint
  credential: string
  expiresAt: string | number
}

export interface KivioLinkActivityItem {
  environmentId: string
  threadId?: string
  title?: string
  status?: string
  summary?: string
  updatedAt?: string | number
}

export interface KivioLinkHostConfig {
  enabled: boolean
  relayUrl: string
  requireConnectDeviceApproval: boolean
  holdWebhooksWhileOffline?: boolean
  notificationsEnabled?: boolean
  customLabel?: string
}

export interface KivioLinkHostPendingDevice {
  proofKeyThumbprint: string
  verificationCode: string
  label?: string
  deviceType?: string
  os?: string
  requestedAt?: number | string
}

export interface KivioLinkHostApprovedDevice {
  proofKeyThumbprint: string
  verificationCode: string
  label?: string
  deviceType?: string
  os?: string
  approvedAt: number | string
}

export interface KivioLinkHostSnapshot {
  environmentId: string
  label: string
  config: KivioLinkHostConfig
  linked: boolean
  linkedEmail?: string | null
  tunnelConnected: boolean
  tunnelEndpoint?: KivioLinkManagedEndpoint | null
  pendingHostRequest?: {
    requestId: string
    email: string
    verificationCode: string
    expiresAt: string | number
  } | null
  lastError?: string | null
  pendingDevices: KivioLinkHostPendingDevice[]
  approvedDevices: KivioLinkHostApprovedDevice[]
}

export interface DesktopSshEnvironmentTarget {
  alias: string
  hostname: string
  username?: string
  port?: number
  remoteKivioPath?: string
}

export interface DesktopSshEnvironmentLease {
  connectionId: string
  environmentId: string
  label: string
  target: DesktopSshEnvironmentTarget
  httpBaseUrl: string
  wsBaseUrl: string
  bearerToken?: string
  ownership: 'managed' | 'external'
}

export interface DesktopPreviewTunnelInfo {
  tunnelId: string
  environmentId: string
  environmentLabel?: string
  remotePort: number
  localSocksAddr: string
  localHttpProxyUrl?: string
  activeConnections: number
  createdAt: number
}

export class KivioLinkHttpError extends Error {
  readonly status: number
  readonly code?: string
  readonly reason?: string
  readonly dpopFailureReason?: string
  readonly serverTimeMs?: number
  readonly verificationCode?: string
  readonly traceId?: string

  constructor(input: {
    status: number
    message: string
    code?: string
    reason?: string
    dpopFailureReason?: string
    serverTimeMs?: number
    verificationCode?: string
    traceId?: string
  }) {
    super(input.message)
    this.name = 'KivioLinkHttpError'
    this.status = input.status
    this.code = input.code
    this.reason = input.reason
    this.dpopFailureReason = input.dpopFailureReason
    this.serverTimeMs = input.serverTimeMs
    this.verificationCode = input.verificationCode
    this.traceId = input.traceId
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

export function joinUrlPath(baseUrl: string, relativePath: string): string {
  const url = new URL(baseUrl)
  const basePath = url.pathname.replace(/\/+$/, '')
  const cleanRel = relativePath.startsWith('/') ? relativePath : `/${relativePath}`
  url.pathname = `${basePath}${cleanRel}` || '/'
  return url.toString()
}

function parseServerTimeHeader(response: Response): number | undefined {
  const headerVal =
    response.headers.get('x-kivio-server-time-ms') ??
    response.headers.get('X-Kivio-Server-Time-Ms')
  if (!headerVal) return undefined
  const parsed = Number(headerVal)
  return Number.isFinite(parsed) ? parsed : undefined
}

async function parseKivioLinkResponse(response: Response): Promise<unknown> {
  const headerServerTime = parseServerTimeHeader(response)
  const data: unknown = await response.json().catch(() => null)
  if (response.ok) return data

  const body = isRecord(data) ? data : {}
  const serverTimeMs =
    typeof body.serverTimeMs === 'number'
      ? body.serverTimeMs
      : typeof body.server_time_ms === 'number'
        ? body.server_time_ms
        : headerServerTime
  const dpopFailureReason =
    typeof body.dpopFailureReason === 'string'
      ? body.dpopFailureReason
      : typeof body.dpop_failure_reason === 'string'
        ? body.dpop_failure_reason
        : typeof body.failureReason === 'string'
          ? body.failureReason
          : undefined
  const code = typeof body.code === 'string' ? body.code : undefined
  const reason =
    typeof body.reason === 'string'
      ? body.reason
      : typeof body.error === 'string'
        ? body.error
        : undefined
  const verificationCode =
    typeof body.verificationCode === 'string'
      ? body.verificationCode
      : typeof body.verification_code === 'string'
        ? body.verification_code
        : undefined
  const traceId =
    typeof body.traceId === 'string'
      ? body.traceId
      : typeof body.trace_id === 'string'
        ? body.trace_id
        : undefined
  const message =
    typeof body.message === 'string'
      ? body.message
      : typeof body.detail === 'string'
        ? body.detail
        : typeof body.error === 'string'
          ? body.error
          : `HTTP ${response.status}`

  throw new KivioLinkHttpError({
    status: response.status,
    message,
    code,
    reason,
    dpopFailureReason,
    serverTimeMs,
    verificationCode,
    traceId,
  })
}

function normalizeCloudUser(raw: unknown): KivioLinkCloudUser {
  const record = isRecord(raw) ? raw : {}
  const id =
    typeof record.id === 'string' && record.id
      ? record.id
      : typeof record.userId === 'string'
        ? record.userId
        : ''
  return {
    id,
    userId: typeof record.userId === 'string' ? record.userId : id,
    email: typeof record.email === 'string' ? record.email : '',
    displayName: typeof record.displayName === 'string' ? record.displayName : null,
    emailVerified: typeof record.emailVerified === 'boolean' ? record.emailVerified : undefined,
    createdAt:
      typeof record.createdAt === 'string' || typeof record.createdAt === 'number'
        ? record.createdAt
        : undefined,
  }
}

function normalizeHostRequest(raw: unknown): KivioLinkHostRequest {
  const record = isRecord(raw) ? raw : {}
  const reported = isRecord(record.reported) ? record.reported : null
  const requestId =
    typeof record.requestId === 'string' && record.requestId
      ? record.requestId
      : typeof record.id === 'string'
        ? record.id
        : ''
  const label =
    typeof record.label === 'string' && record.label.trim()
      ? record.label
      : reported && typeof reported.hostName === 'string' && reported.hostName.trim()
        ? reported.hostName
        : typeof record.environmentId === 'string'
          ? record.environmentId
          : requestId
  return {
    requestId,
    id: requestId,
    status: typeof record.status === 'string' ? record.status : 'pending',
    environmentId: typeof record.environmentId === 'string' ? record.environmentId : '',
    environmentPublicKey:
      typeof record.environmentPublicKey === 'string' ? record.environmentPublicKey : undefined,
    hostKeyThumbprint:
      typeof record.hostKeyThumbprint === 'string' ? record.hostKeyThumbprint : undefined,
    verificationCode:
      typeof record.verificationCode === 'string' ? record.verificationCode : undefined,
    label,
    managedTunnelsEnabled:
      typeof record.managedTunnelsEnabled === 'boolean' ? record.managedTunnelsEnabled : undefined,
    reported: reported
      ? {
          hostName: typeof reported.hostName === 'string' ? reported.hostName : undefined,
          platform: typeof reported.platform === 'string' ? reported.platform : undefined,
          arch: typeof reported.arch === 'string' ? reported.arch : undefined,
          version: typeof reported.version === 'string' ? reported.version : undefined,
        }
      : null,
    createdAt:
      typeof record.createdAt === 'string' || typeof record.createdAt === 'number'
        ? record.createdAt
        : Date.now(),
    lastSeenAt:
      typeof record.lastSeenAt === 'string' || typeof record.lastSeenAt === 'number'
        ? record.lastSeenAt
        : undefined,
    expiresAt:
      typeof record.expiresAt === 'string' || typeof record.expiresAt === 'number'
        ? record.expiresAt
        : Date.now(),
    decidedAt:
      typeof record.decidedAt === 'string' || typeof record.decidedAt === 'number'
        ? record.decidedAt
        : null,
  }
}

export const kivioLinkCloudApi = {
  async health(relayUrl = DEFAULT_KIVIO_LINK_PUBLIC_URL, signal?: AbortSignal) {
    const res = await fetch(joinUrlPath(relayUrl, '/api/v1/health'), {
      cache: 'no-store',
      signal,
    })
    return (await parseKivioLinkResponse(res)) as {
      ok: boolean
      version: string
      relayIssuer: string
      cloudMintPublicKey: string
    }
  },

  async register(
    input: { relayUrl?: string; email: string; password: string; displayName?: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkAuthResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/auth/register'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        email: input.email.trim(),
        password: input.password,
        ...(input.displayName?.trim() ? { displayName: input.displayName.trim() } : {}),
      }),
      signal,
    })
    const raw = (await parseKivioLinkResponse(res)) as Record<string, unknown>
    return {
      user: normalizeCloudUser(raw.user),
      accessToken: typeof raw.accessToken === 'string' ? raw.accessToken : '',
      tokenType: typeof raw.tokenType === 'string' ? raw.tokenType : 'Bearer',
      expiresAt:
        typeof raw.expiresAt === 'string' || typeof raw.expiresAt === 'number'
          ? raw.expiresAt
          : null,
    }
  },

  async login(
    input: { relayUrl?: string; email: string; password: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkAuthResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/auth/login'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ email: input.email.trim(), password: input.password }),
      signal,
    })
    const raw = (await parseKivioLinkResponse(res)) as Record<string, unknown>
    return {
      user: normalizeCloudUser(raw.user),
      accessToken: typeof raw.accessToken === 'string' ? raw.accessToken : '',
      tokenType: typeof raw.tokenType === 'string' ? raw.tokenType : 'Bearer',
      expiresAt:
        typeof raw.expiresAt === 'string' || typeof raw.expiresAt === 'number'
          ? raw.expiresAt
          : null,
    }
  },

  async me(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkCloudUser> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/auth/me'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = (await parseKivioLinkResponse(res)) as Record<string, unknown>
    return normalizeCloudUser(raw.user ?? raw)
  },

  async listEnvironments(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkCloudEnvironment[]> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/environments'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    if (Array.isArray(raw)) return raw as KivioLinkCloudEnvironment[]
    if (isRecord(raw) && Array.isArray(raw.environments)) {
      return raw.environments as KivioLinkCloudEnvironment[]
    }
    return []
  },

  async unlinkEnvironment(
    input: { relayUrl?: string; accessToken: string; environmentId: string },
    signal?: AbortSignal,
  ): Promise<void> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(base, `/api/v1/environments/${encodeURIComponent(input.environmentId)}`),
      {
        method: 'DELETE',
        headers: { Authorization: `Bearer ${input.accessToken}` },
        signal,
      },
    )
    await parseKivioLinkResponse(res)
  },

  async updateEnvironmentPreferences(
    input: {
      relayUrl?: string
      accessToken: string
      environmentId: string
      holdWebhooksWhileOffline?: boolean
      notificationsEnabled?: boolean
      label?: string
    },
    signal?: AbortSignal,
  ) {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(
        base,
        `/api/v1/environments/${encodeURIComponent(input.environmentId)}/preferences`,
      ),
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${input.accessToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify({
          ...(input.holdWebhooksWhileOffline !== undefined
            ? { holdWebhooksWhileOffline: input.holdWebhooksWhileOffline }
            : {}),
          ...(input.notificationsEnabled !== undefined
            ? { notificationsEnabled: input.notificationsEnabled }
            : {}),
          ...(input.label !== undefined ? { label: input.label } : {}),
        }),
        signal,
      },
    )
    return parseKivioLinkResponse(res)
  },

  async listHostRequests(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkHostRequest[]> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/host-requests'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    const items = Array.isArray(raw)
      ? raw
      : isRecord(raw) && Array.isArray(raw.requests)
        ? raw.requests
        : []
    return items.map(normalizeHostRequest)
  },

  async approveHostRequest(
    input: {
      relayUrl?: string
      accessToken: string
      requestId: string
      hostKeyThumbprint?: string
    },
    signal?: AbortSignal,
  ): Promise<KivioLinkHostRequest> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(base, `/api/v1/host-requests/${encodeURIComponent(input.requestId)}/approve`),
      {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${input.accessToken}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify(
          input.hostKeyThumbprint ? { hostKeyThumbprint: input.hostKeyThumbprint } : {},
        ),
        signal,
      },
    )
    return normalizeHostRequest(await parseKivioLinkResponse(res))
  },

  async rejectHostRequest(
    input: { relayUrl?: string; accessToken: string; requestId: string },
    signal?: AbortSignal,
  ): Promise<void> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(
      joinUrlPath(base, `/api/v1/host-requests/${encodeURIComponent(input.requestId)}/reject`),
      {
        method: 'POST',
        headers: { Authorization: `Bearer ${input.accessToken}` },
        signal,
      },
    )
    await parseKivioLinkResponse(res)
  },

  async connectEnvironment(
    input: {
      relayUrl?: string
      accessToken: string
      environmentId: string
      dpopProof: string
      clientProofKeyThumbprint: string
      deviceId?: string
    },
    signal?: AbortSignal,
  ): Promise<KivioLinkConnectResult> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const url = joinUrlPath(
      base,
      `/api/v1/environments/${encodeURIComponent(input.environmentId)}/connect`,
    )
    const res = await fetch(url, {
      method: 'POST',
      headers: {
        Authorization: `Bearer ${input.accessToken}`,
        DPoP: input.dpopProof,
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        clientProofKeyThumbprint: input.clientProofKeyThumbprint,
        ...(input.deviceId ? { deviceId: input.deviceId } : {}),
      }),
      signal,
    })
    return (await parseKivioLinkResponse(res)) as KivioLinkConnectResult
  },

  async listActivity(
    input: { relayUrl?: string; accessToken: string },
    signal?: AbortSignal,
  ): Promise<KivioLinkActivityItem[]> {
    const base = input.relayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL
    const res = await fetch(joinUrlPath(base, '/api/v1/activity'), {
      headers: { Authorization: `Bearer ${input.accessToken}` },
      cache: 'no-store',
      signal,
    })
    const raw = await parseKivioLinkResponse(res)
    if (isRecord(raw)) {
      if (Array.isArray(raw.activities)) return raw.activities as KivioLinkActivityItem[]
      if (Array.isArray(raw.items)) return raw.items as KivioLinkActivityItem[]
    }
    return []
  },
}

const LOCAL_FALLBACK_PREFIX = 'kivio:client-store:'

/**
 * Desktop Private Client Store (`app_data_dir()/kivio_link/client_<key>.json`, 0700/0600 atomic JSON).
 * On standalone Web/PWA (or if the host IPC is unavailable in preview), falls back to browser storage
 * while keeping WebCrypto private keys non-extractable in IndexedDB.
 */
export type DesktopClientStoreKey =
  | 'catalog'
  | 'credentials'
  | 'dpop_key'
  | 'cloud_session'
  | 'load_balancing'

export async function clientPrivateStoreRead(key: DesktopClientStoreKey): Promise<string | null> {
  if (safeIsTauriRuntime()) {
    try {
      return await invoke<string | null>('kivio_client_store_read', { key })
    } catch {
      // Fallback during early boot or browser preview
    }
  }
  try {
    return typeof localStorage !== 'undefined'
      ? localStorage.getItem(`${LOCAL_FALLBACK_PREFIX}${key}`)
      : null
  } catch {
    return null
  }
}

export async function clientPrivateStoreWrite(
  key: DesktopClientStoreKey,
  value: string | null,
): Promise<void> {
  if (safeIsTauriRuntime()) {
    try {
      await invoke<void>('kivio_client_store_write', { key, value })
      return
    } catch {
      // Fallback in browser preview
    }
  }
  try {
    if (typeof localStorage === 'undefined') return
    if (value === null) localStorage.removeItem(`${LOCAL_FALLBACK_PREFIX}${key}`)
    else localStorage.setItem(`${LOCAL_FALLBACK_PREFIX}${key}`, value)
  } catch {
    // Ignore storage quota errors in restricted webviews
  }
}

export async function getPrimaryLocalBootstrap(): Promise<PrimaryLocalBootstrapInfo | null> {
  if (!safeIsTauriRuntime()) return null
  try {
    return await invoke<PrimaryLocalBootstrapInfo>('kivio_primary_local_info')
  } catch {
    return null
  }
}

export const hostKivioLinkApi = {
  snapshot: () => invoke<KivioLinkHostSnapshot>('kivio_link_host_snapshot'),
  update: (
    patch: Partial<KivioLinkHostConfig> & {
      cloudToken?: string | null
      forEmail?: string | null
      unlink?: boolean
    },
  ) => invoke<KivioLinkHostSnapshot>('kivio_link_host_update', { config: patch }),
  approveDevice: (thumbprintOrCode: string) =>
    invoke<KivioLinkHostSnapshot>('kivio_link_approve_device', { thumbprintOrCode }),
  revokeDevice: (thumbprint: string) =>
    invoke<KivioLinkHostSnapshot>('kivio_link_revoke_device', { thumbprint }),
  subscribeChanged: (handler: (snapshot: KivioLinkHostSnapshot) => void) =>
    safeIsTauriRuntime()
      ? listen<KivioLinkHostSnapshot>('kivio-link-host-changed', ({ payload }) => handler(payload))
      : Promise.resolve(() => {}),
}

export const desktopSshEnvironmentApi = {
  list: async (): Promise<DesktopSshEnvironmentLease[]> => {
    if (!safeIsTauriRuntime()) return []
    try {
      return await invoke<DesktopSshEnvironmentLease[]>('kivio_ssh_environments_list')
    } catch {
      return []
    }
  },
  connect: (target: DesktopSshEnvironmentTarget) =>
    invoke<DesktopSshEnvironmentLease>('kivio_ssh_environment_connect', { target }),
  disconnect: (connectionId: string) =>
    invoke<void>('kivio_ssh_environment_disconnect', { connectionId }),
}

export const desktopPreviewTunnelApi = {
  list: async (): Promise<DesktopPreviewTunnelInfo[]> => {
    if (!safeIsTauriRuntime()) return []
    try {
      return await invoke<DesktopPreviewTunnelInfo[]>('kivio_preview_tunnels_list')
    } catch {
      return []
    }
  },
  open: (input: { environmentId: string; remotePort: number; localPort?: number }) =>
    invoke<DesktopPreviewTunnelInfo>('kivio_preview_tunnel_open', input),
  close: (tunnelId: string) => invoke<void>('kivio_preview_tunnel_close', { tunnelId }),
}

export async function fetchHostResourcesViaRpc(
  invokeFn: (cmd: string, args?: Record<string, unknown>) => Promise<unknown> = (cmd, args) =>
    invoke(cmd, args),
): Promise<HostResourcesSnapshot | null> {
  try {
    const raw = await invokeFn('host_resources_snapshot')
    if (!isRecord(raw)) return null
    return {
      cpuCount: typeof raw.cpuCount === 'number' ? raw.cpuCount : 0,
      cpuUtilization: typeof raw.cpuUtilization === 'number' ? raw.cpuUtilization : null,
      availableMemoryBytes:
        typeof raw.availableMemoryBytes === 'number' ? raw.availableMemoryBytes : 0,
      totalMemoryBytes: typeof raw.totalMemoryBytes === 'number' ? raw.totalMemoryBytes : 0,
      sampledAt: typeof raw.sampledAt === 'number' ? raw.sampledAt : Date.now(),
    }
  } catch {
    return null
  }
}
