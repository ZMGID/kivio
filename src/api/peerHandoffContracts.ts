import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { safeIsTauriRuntime } from './environmentContracts'

export type PeerAccessLevel =
  | 'read_only'
  | 'approval_required'
  | 'workspace_write'
  | 'full_access'
  | 'read-only'
  | 'approval-required'
  | 'auto-accept-edits'
  | 'auto'
  | 'full-access'

export interface PeerLinkSummary {
  environmentId: string
  label: string
  urls: string[]
  access: PeerAccessLevel | string
  status: 'reachable' | 'unreachable' | 'expired'
  linkedAt: string | number
  expiresAt: string | number
  lastReachedAt?: string | number | null
  lastError?: string | null
}

export interface PeerIncomingTaskForReview {
  id: string
  title: string | null
  text: string
  execution?: {
    cwd?: string
    sandbox?: string
    project?: string
    agent?: string
  }
  route?: {
    agent?: string
    model?: string
    provider_id?: string
    project_id?: string
  }
  output_schema: Record<string, unknown> | null
}

export interface PeerIncomingLink {
  id: string
  name: string
  paired: boolean
  access?: string
  urls?: string[]
  expires_at?: string | number
  repeatable_task: string | null
  tasks: PeerIncomingTaskForReview[]
}

export interface PeerConnectionRequest {
  id: string
  hint: string
  thread: string
}

export interface PeerSettingsSnapshot {
  requests: PeerConnectionRequest[]
  incoming: PeerIncomingLink[]
  outgoing?: PeerLinkSummary[]
}

export interface PeerInvitationInfo {
  id: string
  environmentId?: string
  label?: string
  invitation: string
  port?: string
  urls?: string[]
  access?: string
  expiresAt?: string | number
}

export type PeerClientPairingResult =
  | {
      type: 'credential'
      environmentId: string
      label: string
      urls: string[]
      credential: string
      pairingUrl?: string | null
      expiresAt: string | number
    }
  | {
      type: 'unsupported'
      environmentId: string
      label: string
      urls: string[]
      reason: 'link_access' | 'unreachable' | 'version' | 'refused' | string
      message?: string
    }

export interface PeerRelayThreadMessage {
  id: string
  role: 'user' | 'assistant' | 'system' | 'tool' | string
  content: string
  createdAt?: number | string
  timestamp?: number | string
  status?: string
  toolName?: string
  toolCallId?: string
}

export interface PeerRelayThreadSnapshot {
  threadId: string
  title: string
  status?: 'idle' | 'running' | 'completed' | 'failed' | string
  agent?: string | null
  model?: string | null
  updatedAt?: number | string
  sequence?: number
  messages: PeerRelayThreadMessage[]
  hasMoreHistory?: boolean
  nextHistoryCursor?: string | null
  historyCursor?: string | null
}

export type PeerThreadStreamItem =
  | { kind: 'snapshot'; snapshot: PeerRelayThreadSnapshot }
  | {
      kind: 'event'
      eventType?: string
      sequence?: number
      message?: PeerRelayThreadMessage
      delta?: { messageId: string; offset?: number; chunk: string; done?: boolean }
      status?: string
      error?: string
    }
  | {
      kind: 'delta'
      threadId?: string
      messageId?: string
      channel?: string
      delta: string
      seq: number
    }
  | {
      kind: 'tool_update'
      threadId?: string
      messageId?: string
      tool: unknown
      seq: number
    }
  | {
      kind: 'status_changed'
      threadId?: string
      status: string
      response?: string | null
      error?: string | null
      seq: number
    }
  | {
      kind: 'protocol_event'
      threadId?: string
      event: unknown
      seq: number
    }
  | { kind: 'heartbeat'; serverTimeMs?: number }
  | { kind: 'closed'; reason?: string }

export interface PeerThreadStreamEventPayload {
  subscriptionId: string
  environmentId: string
  threadId: string
  item: PeerThreadStreamItem
}

export function normalizePeerRelayMessage(msg: PeerRelayThreadMessage): PeerRelayThreadMessage {
  return {
    ...msg,
    createdAt: msg.createdAt ?? msg.timestamp,
  }
}

export function normalizePeerRelaySnapshot(
  snapshot: PeerRelayThreadSnapshot,
): PeerRelayThreadSnapshot {
  return {
    ...snapshot,
    messages: Array.isArray(snapshot.messages)
      ? snapshot.messages.map(normalizePeerRelayMessage)
      : [],
    nextHistoryCursor: snapshot.nextHistoryCursor ?? snapshot.historyCursor ?? null,
  }
}

export interface PeerHandoffProjectChoice {
  id: string
  name: string
  rootPath: string
}

export interface PeerHandoffTargetOption {
  environmentId: string
  label: string
  status: 'reachable' | 'unreachable' | 'expired' | string
  access: string
  eligible: boolean
  projectId: string | null
  projectSelectionRequired: boolean
  projectChoices: PeerHandoffProjectChoice[]
  canAutoClone: boolean
  reason?: string | null
}

export interface PeerHandoffOptionsResult {
  threadId: string
  canonicalRepoKey: string | null
  remoteUrl: string | null
  canPackGit: boolean
  options: PeerHandoffTargetOption[]
}

export interface PeerHandoffStartResult {
  state: 'pending' | 'departing' | 'departed' | 'failed'
  handoffId: string
  threadId?: string | null
  movedToEnvironmentId: string
  movedToLabel: string
  movedToThreadId?: string | null
  worktreePath?: string | null
  branch?: string | null
  lfs?: boolean
  lastError?: string | null
}

export const peerLinksApi = {
  list: () => invoke<PeerSettingsSnapshot>('kivio_peer_settings', { action: { action: 'list' } }),
  targets: () =>
    invoke<{ targets: { id: string; name: string }[] }>('kivio_peer_settings', {
      action: { action: 'targets' },
    }),
  invite: (input: {
    thread?: string | null
    access?: PeerAccessLevel | string
    urls?: string[]
    repeatableTask?: string | null
  }) =>
    invoke<PeerInvitationInfo>('kivio_peer_settings', {
      action: {
        action: 'invite',
        ...(input.thread ? { thread: input.thread } : {}),
        ...(input.access ? { access: input.access } : {}),
        ...(input.urls && input.urls.length > 0 ? { urls: input.urls } : {}),
        repeatable_task: input.repeatableTask ?? null,
      },
    }),
  link: (input: {
    url: string
    alternateUrls?: string[]
    pairingCode: string
    access?: PeerAccessLevel | string
    expectedEnvironmentId?: string
    expectedLabel?: string
    requestId?: string
  }) =>
    invoke<{ link: PeerLinkSummary; alreadyLinked: boolean; notified?: boolean }>(
      'kivio_peer_settings',
      {
        action: {
          action: 'link',
          url: input.url,
          ...(input.alternateUrls && input.alternateUrls.length > 0
            ? { alternate_urls: input.alternateUrls }
            : {}),
          pairing_code: input.pairingCode,
          ...(input.access ? { access: input.access } : {}),
          ...(input.expectedEnvironmentId
            ? { expected_environment_id: input.expectedEnvironmentId }
            : {}),
          ...(input.expectedLabel ? { expected_label: input.expectedLabel } : {}),
          ...(input.requestId ? { request_id: input.requestId } : {}),
        },
      },
    ),
  unlink: (environmentId: string) =>
    invoke<{ removed: boolean; endedThere: boolean }>('kivio_peer_settings', {
      action: { action: 'unlink', environment_id: environmentId },
    }),
  connectLegacy: (requestId: string, invitation: string, port: number | null) =>
    invoke<{ linked: string; notified: boolean }>('kivio_peer_settings', {
      action: { action: 'connect', request_id: requestId, invitation, port },
    }),
  dismissRequest: (requestId: string) =>
    invoke<void>('kivio_peer_settings', {
      action: { action: 'dismiss', request_id: requestId },
    }),
  revokeIncoming: (id: string) =>
    invoke<void>('kivio_peer_settings', { action: { action: 'revoke', id } }),
  decideTask: (linkId: string, taskId: string, approve: boolean) =>
    invoke<void>('kivio_peer_settings', {
      action: { action: 'decide', link_id: linkId, task_id: taskId, approve },
    }),
  mintClientPairing: (input: {
    environmentId: string
    scopes?: string[]
    clientLabel?: string
    forLinkAccess?: string
  }) => invoke<PeerClientPairingResult>('kivio_peer_client_pairing', { input }),
}

export const peerThreadRelayApi = {
  subscribe: async (input: { subscriptionId?: string; environmentId: string; threadId: string }) => {
    const raw = await invoke<{
      subscriptionId: string
      label: string
      snapshot: PeerRelayThreadSnapshot
    }>('kivio_peer_thread_relay', {
      action: {
        action: 'subscribe',
        ...(input.subscriptionId ? { subscriptionId: input.subscriptionId } : {}),
        environmentId: input.environmentId,
        threadId: input.threadId,
      },
    })
    return {
      ...raw,
      snapshot: raw.snapshot ? normalizePeerRelaySnapshot(raw.snapshot) : raw.snapshot,
    }
  },
  unsubscribe: (subscriptionId: string) =>
    invoke<{ stopped: boolean }>('kivio_peer_thread_relay', {
      action: { action: 'unsubscribe', subscriptionId },
    }),
  history: async (input: {
    environmentId: string
    threadId: string
    cursor?: string | null
    limit?: number
  }) => {
    const page = await invoke<{
      threadId: string
      messages: PeerRelayThreadMessage[]
      nextCursor?: string | null
      historyCursor?: string | null
      hasMore: boolean
    }>('kivio_peer_thread_relay', {
      action: {
        action: 'history',
        environmentId: input.environmentId,
        threadId: input.threadId,
        ...(input.cursor ? { cursor: input.cursor } : {}),
        ...(input.limit !== undefined ? { limit: input.limit } : {}),
      },
    })
    return {
      threadId: page.threadId,
      messages: Array.isArray(page.messages) ? page.messages.map(normalizePeerRelayMessage) : [],
      nextCursor: page.nextCursor ?? page.historyCursor ?? null,
      hasMore: Boolean(page.hasMore),
    }
  },
  item: (input: { environmentId: string; threadId: string; itemId: string }) =>
    invoke<{
      threadId: string
      itemId: string
      kind: 'message' | 'tool_call' | string
      item: unknown
    }>('kivio_peer_thread_relay', {
      action: {
        action: 'item',
        environmentId: input.environmentId,
        threadId: input.threadId,
        itemId: input.itemId,
      },
    }),
  onStreamEvent: (handler: (event: PeerThreadStreamEventPayload) => void) =>
    safeIsTauriRuntime() || (typeof document !== 'undefined' && document.documentElement.dataset.remoteWeb === '1')
      ? listen<PeerThreadStreamEventPayload>('kivio-peer-thread-stream', ({ payload }) =>
          handler(payload),
        )
      : Promise.resolve(() => {}),
}

export const peerHandoffApi = {
  options: (threadId: string) =>
    invoke<PeerHandoffOptionsResult>('kivio_peer_handoff', {
      action: { action: 'options', threadId },
    }),
  start: (input: {
    threadId: string
    environmentId: string
    projectId?: string | null
    autoClone?: boolean
    autoCloneParentDir?: string | null
    continuationPrompt?: string | null
    resumeOnArrival?: boolean
  }) =>
    invoke<PeerHandoffStartResult>('kivio_peer_handoff', {
      action: {
        action: 'start',
        threadId: input.threadId,
        environmentId: input.environmentId,
        ...(input.projectId ? { projectId: input.projectId } : {}),
        ...(input.autoClone !== undefined ? { autoClone: input.autoClone } : {}),
        ...(input.autoCloneParentDir ? { autoCloneParentDir: input.autoCloneParentDir } : {}),
        ...(input.continuationPrompt ? { continuationPrompt: input.continuationPrompt } : {}),
        ...(input.resumeOnArrival !== undefined ? { resumeOnArrival: input.resumeOnArrival } : {}),
      },
    }),
  cancel: (threadId: string, handoffId?: string) =>
    invoke<{ cancelled: boolean }>('kivio_peer_handoff', {
      action: {
        action: 'cancel',
        threadId,
        ...(handoffId ? { handoffId } : {}),
      },
    }),
  adopt: (threadId: string) =>
    invoke<{ adopted: boolean; threadId: string }>('kivio_peer_handoff', {
      action: { action: 'adopt', threadId },
    }),
  onChanged: (handler: (payload: PeerHandoffStartResult) => void) =>
    safeIsTauriRuntime() || (typeof document !== 'undefined' && document.documentElement.dataset.remoteWeb === '1')
      ? listen<PeerHandoffStartResult>('kivio-peer-handoff-changed', ({ payload }) =>
          handler(payload),
        )
      : Promise.resolve(() => {}),
}
