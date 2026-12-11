import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

export type RemoteWebBindMode = 'loopback' | 'lan'

export interface RemoteWebConfig {
  enabled: boolean
  autoStart: boolean
  bindMode: RemoteWebBindMode
  port: number
  sshHostHint: string
}

/** Session timestamps are Unix milliseconds. */
export interface RemoteWebDeviceSession {
  sessionId: string
  deviceLabel: string
  remoteAddr: string
  createdAt: number
  lastSeenAt: number
  expiresAt: number
  online: boolean
}

export interface RemoteWebNetworkInfo {
  username: string
  hostname: string
  lanIps: string[]
  tailscaleIps: string[]
  sshCommand: string
  localUrl: string
  lanUrls: string[]
}

export interface RemoteWebPairingInfo {
  code: string
  /** Unix milliseconds. */
  expiresAt: number
  pairingUrl: string
  qrSvg: string
  boundToSessionKey?: boolean
}

export interface RemoteConnectDeviceClientMeta {
  label?: string
  ipAddress?: string
  userAgent?: string
  deviceType?: string
  os?: string
  browser?: string
}

export interface RemotePendingDeviceApproval {
  proofKeyThumbprint: string
  verificationCode: string
  requestedAt?: number
  expiresAt?: number
  client?: RemoteConnectDeviceClientMeta
}

export interface RemoteApprovedConnectDevice {
  proofKeyThumbprint: string
  verificationCode: string
  approvedAt: number
  client?: RemoteConnectDeviceClientMeta
}

export interface RemoteWebSnapshot {
  config: RemoteWebConfig
  running: boolean
  boundAddr: string | null
  lastError: string | null
  activeWsCount: number
  masterTokenMasked: string
  sessions: RemoteWebDeviceSession[]
  network: RemoteWebNetworkInfo
  environmentId?: string
  requireConnectDeviceApproval?: boolean
  pendingDeviceApprovals?: RemotePendingDeviceApproval[]
  approvedConnectDevices?: RemoteApprovedConnectDevice[]
}

export function remoteWebSnapshot() {
  return invoke<RemoteWebSnapshot>('remote_web_snapshot')
}

export function remoteWebUpdateConfig(config: RemoteWebConfig) {
  return invoke<RemoteWebSnapshot>('remote_web_update_config', { config })
}

export function remoteWebCreatePairing(preferredBaseUrl?: string, options?: { bindToSessionKey?: boolean }) {
  return invoke<RemoteWebPairingInfo>('remote_web_create_pairing', {
    preferredBaseUrl,
    ...(options?.bindToSessionKey ? { bindToSessionKey: true } : {}),
  })
}

export function remoteWebRevealMasterToken() {
  return invoke<string>('remote_web_reveal_master_token')
}

export function remoteWebRevokeSession(sessionId: string) {
  return invoke<RemoteWebSnapshot>('remote_web_revoke_session', { sessionId })
}

export function remoteWebResetMasterToken() {
  return invoke<RemoteWebSnapshot>('remote_web_reset_master_token')
}

export function subscribeRemoteWebChanged(handler: (snapshot: RemoteWebSnapshot) => void) {
  return listen<RemoteWebSnapshot>('remote-web-changed', ({ payload }) => handler(payload))
}
