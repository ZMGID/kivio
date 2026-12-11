import type {
  DesktopSshEnvironmentTarget,
  ExecutionEnvironmentDescriptor,
} from '../api/environmentContracts'

export type EnvironmentId = string

export type PrimaryLocalTarget = {
  readonly kind: 'PrimaryLocal'
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly httpBaseUrl: string
  readonly wsBaseUrl: string
}

export type DirectConnectionTarget = {
  readonly kind: 'Direct'
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly connectionId: string
}

export type KivioLinkConnectionTarget = {
  readonly kind: 'KivioLink'
  readonly environmentId: EnvironmentId
  readonly label: string
}

export type SshConnectionTarget = {
  readonly kind: 'Ssh'
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly connectionId: string
}

export type ConnectionTarget =
  | PrimaryLocalTarget
  | DirectConnectionTarget
  | KivioLinkConnectionTarget
  | SshConnectionTarget

export type DirectConnectionProfile = {
  readonly kind: 'DirectProfile'
  readonly connectionId: string
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly httpBaseUrl: string
  readonly wsBaseUrl: string
  readonly learned?: boolean
  readonly authorization?: 'kivio-link'
  readonly network?: 'tailscale'
  readonly pairedOver?: 'kivio-link'
}

export type SshConnectionProfile = {
  readonly kind: 'SshProfile'
  readonly connectionId: string
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly target: DesktopSshEnvironmentTarget
}

export type ConnectionProfile = DirectConnectionProfile | SshConnectionProfile

export interface ConnectionRoute {
  readonly target: ConnectionTarget
  readonly profile: ConnectionProfile | null
}

export interface ConnectionCatalogEntry {
  readonly target: ConnectionTarget
  readonly profile: ConnectionProfile | null
  readonly alternateRoutes?: ReadonlyArray<ConnectionRoute>
  readonly enabled: boolean
  readonly pinned?: boolean
  readonly alwaysOn?: boolean
  readonly unsupportedReason?: string
  readonly serverUpdateRequired?: boolean
}

export type ConnectionCredential =
  | {
      readonly kind: 'BearerCredential'
      readonly token: string
    }
  | {
      readonly kind: 'DpopCredential'
      readonly accessToken: string
      readonly expiresAtEpochMs: number
      readonly dpopThumbprint?: string
    }

export type NetworkStatus = 'unknown' | 'offline' | 'online'

export type ConnectionTransientReason =
  | 'network'
  | 'timeout'
  | 'transport'
  | 'endpoint-unavailable'
  | 'relay-unavailable'
  | 'remote-unavailable'
  | 'session-pending'
  | 'approval-pending'

export type ConnectionBlockedReason =
  | 'authentication'
  | 'configuration'
  | 'permission'
  | 'unsupported'

export type ConnectionHop = 'device' | 'relay' | 'tunnel' | 'server'

export type ConnectionFailureCause =
  | 'origin_unreachable'
  | 'invalid_response'
  | 'tunnel_down'
  | 'dns'
  | 'tls'
  | 'refused'
  | 'timeout'
  | 'unknown'
  | 'clock_skew'
  | 'session_expired'
  | 'session_revoked'
  | 'missing_credential'
  | 'dpop_proof_rejected'
  | 'not_linked'
  | 'relay_error'
  | 'tunnel_pending'
  | 'tunnel_not_enabled'
  | 'approval_pending'

export interface ConnectionFailureFields {
  readonly hop?: ConnectionHop
  readonly via?: 'relay' | 'direct'
  readonly failureCause?: ConnectionFailureCause
  readonly httpStatus?: number
  readonly traceId?: string
}

export class ConnectionTransientError extends Error {
  readonly _tag = 'ConnectionTransientError' as const
  readonly reason: ConnectionTransientReason
  readonly detail: string
  readonly verificationCode?: string
  readonly hop?: ConnectionHop
  readonly via?: 'relay' | 'direct'
  readonly failureCause?: ConnectionFailureCause
  readonly httpStatus?: number
  readonly traceId?: string

  constructor(
    input: {
      readonly reason: ConnectionTransientReason
      readonly detail: string
      readonly verificationCode?: string
    } & ConnectionFailureFields,
  ) {
    super(input.detail)
    this.name = 'ConnectionTransientError'
    this.reason = input.reason
    this.detail = input.detail
    this.verificationCode = input.verificationCode
    this.hop = input.hop
    this.via = input.via
    this.failureCause = input.failureCause
    this.httpStatus = input.httpStatus
    this.traceId = input.traceId
  }
}

export class ConnectionBlockedError extends Error {
  readonly _tag = 'ConnectionBlockedError' as const
  readonly reason: ConnectionBlockedReason
  readonly detail: string
  readonly serverUpdateRequired?: boolean
  readonly hop?: ConnectionHop
  readonly via?: 'relay' | 'direct'
  readonly failureCause?: ConnectionFailureCause
  readonly httpStatus?: number
  readonly traceId?: string

  constructor(
    input: {
      readonly reason: ConnectionBlockedReason
      readonly detail: string
      readonly serverUpdateRequired?: boolean
    } & ConnectionFailureFields,
  ) {
    super(input.detail)
    this.name = 'ConnectionBlockedError'
    this.reason = input.reason
    this.detail = input.detail
    this.serverUpdateRequired = input.serverUpdateRequired
    this.hop = input.hop
    this.via = input.via
    this.failureCause = input.failureCause
    this.httpStatus = input.httpStatus
    this.traceId = input.traceId
  }
}

export type ConnectionAttemptError = ConnectionTransientError | ConnectionBlockedError

export function isConnectionAttemptError(error: unknown): error is ConnectionAttemptError {
  return error instanceof ConnectionTransientError || error instanceof ConnectionBlockedError
}

export function isHostCredentialRefusal(error: ConnectionAttemptError): boolean {
  return (
    error._tag === 'ConnectionBlockedError' &&
    error.hop === 'server' &&
    (error.reason === 'authentication' || error.reason === 'permission')
  )
}

export const DPOP_ACCESS_TOKEN_REFRESH_SKEW_MS = 60_000

export interface DirectDpopConnection {
  readonly connectionId: string
  readonly httpBaseUrl: string
}

export type PreparedHttpAuthorization =
  | {
      readonly kind: 'SameOriginCookie'
    }
  | {
      readonly kind: 'Bearer'
      readonly token: string
    }
  | {
      readonly kind: 'Dpop'
      readonly accessToken: string
      readonly expiresAtEpochMs: number
      /** Present ONLY for direct host sessions; omitted for `cloud-connect` sessions which never self-renew on host. */
      readonly directConnection?: DirectDpopConnection
    }

export interface PreparedConnection {
  readonly environmentId: EnvironmentId
  readonly label: string
  readonly httpBaseUrl: string
  readonly socketUrl: string
  readonly httpAuthorization: PreparedHttpAuthorization
  readonly target: ConnectionTarget
  readonly descriptor?: ExecutionEnvironmentDescriptor
}

export type SupervisorConnectionPhase =
  | 'available'
  | 'offline'
  | 'connecting'
  | 'backoff'
  | 'connected'
  | 'blocked'

export type ConnectionAttemptStage = 'preparing' | 'opening' | 'synchronizing'

export interface SupervisorConnectionState {
  readonly desired: boolean
  readonly network: NetworkStatus
  readonly phase: SupervisorConnectionPhase
  readonly stage: ConnectionAttemptStage | null
  readonly attempt: number
  readonly generation: number
  readonly lastFailure: ConnectionAttemptError | null
  readonly retryAt: number | null
  readonly activeRouteId: string | null
  readonly refusedRouteIds: ReadonlyArray<string>
  readonly confirmedResumes?: number
  /** Non-blocking quiet indicator when an `alwaysOn: false` laptop is sleeping while other hosts are available. */
  readonly quietOffline?: boolean
}

export const NO_REFUSED_ROUTES: ReadonlyArray<string> = Object.freeze([])

export const AVAILABLE_CONNECTION_STATE: SupervisorConnectionState = Object.freeze({
  desired: false,
  network: 'unknown',
  phase: 'available',
  stage: null,
  attempt: 0,
  generation: 0,
  lastFailure: null,
  retryAt: null,
  activeRouteId: null,
  refusedRouteIds: NO_REFUSED_ROUTES,
})

export type ConnectionProjectionPhase = 'disconnected' | 'synchronizing' | 'ready'

export function connectionProjectionPhase(
  state: SupervisorConnectionState,
): ConnectionProjectionPhase {
  switch (state.phase) {
    case 'connecting':
      return 'synchronizing'
    case 'connected':
      return 'ready'
    case 'available':
    case 'offline':
    case 'backoff':
    case 'blocked':
      return 'disconnected'
  }
}

/**
 * 3-Bucket Ownership Split:
 * 1. Environment-Owned: conversations, sets, projects, bots, ImGateway channels, scheduled tasks, automations, settings CAS.
 * 2. Host-Physical: Lens, screenshot OCR, replace translation, desktop pet, global shortcuts, native voice helper.
 * 3. Client-Local: connection catalog, route order, DPoP keypair, UI theme/font scale, load-balancing weights.
 */
export type EnvironmentOwnershipBucket = 'environment-owned' | 'host-physical' | 'client-local'

export interface ScopedEntityRef<Id extends string = string> {
  readonly environmentId: EnvironmentId
  readonly id: Id
}

export function scopedEntityKey(environmentId: EnvironmentId, entityId: string): string {
  return `${environmentId}\0${entityId}`
}

export function supportsHostPhysicalFeatures(
  target: ConnectionTarget | null | undefined,
  descriptor?: ExecutionEnvironmentDescriptor | null,
): boolean {
  if (!target) return false
  if (target.kind !== 'PrimaryLocal') return false
  return descriptor?.capabilities.hostPhysicalTools !== false
}

export function supportsNativeVoiceHelper(
  target: ConnectionTarget | null | undefined,
  descriptor?: ExecutionEnvironmentDescriptor | null,
): boolean {
  if (!target || target.kind !== 'PrimaryLocal') return false
  return descriptor?.capabilities.nativeVoiceHelper !== false
}
