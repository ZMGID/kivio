import { SERIALIZE_TO_IPC_FN } from '@tauri-apps/api/core'
import {
  generateRpcCommandId,
  isMutatingRpcCommand,
  type ActiveEnvironmentBoundSession,
  type ActiveEnvironmentSessionSource,
} from '../api/remoteBridge'
import { refreshSettingsSnapshot } from '../api/settingsCache'
import { joinBaseUrlPath } from './hostClassification'
import { ConnectionBlockedError, isConnectionAttemptError } from './model'
import { getSharedEnvironmentRegistry, type EnvironmentRegistry } from './registry'
import type { EnvironmentRpcSession } from './session'

/** Refresh 30m-bucketed signed asset URLs 5 minutes before expiry so active DOM nodes stay valid. */
export const SIGNED_ASSET_REFRESH_SKEW_MS = 5 * 60_000

interface CachedSignedAsset {
  readonly url: string
  readonly expiresAt: number
}

interface SignedAssetRpcResponse {
  readonly url: string
  readonly relativeUrl?: string
  readonly expiresAt: number
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function buildAssetCacheKey(
  environmentId: string,
  httpBaseUrl: string,
  signPath: string,
  download: boolean,
): string {
  return `${environmentId}\u0000${httpBaseUrl.replace(/\/+$/, '')}\u0000${download ? 'dl' : 'in'}\u0000${signPath}`
}

function toSignPath(path: string, protocol?: string): string {
  if (protocol === 'kivio-preview') {
    return path.startsWith('preview:') || path.startsWith('kivio-preview:')
      ? path
      : `preview:${path}`
  }
  return path
}

class SignedEnvironmentAssetCache {
  private readonly entries = new Map<string, CachedSignedAsset>()
  private readonly inflight = new Map<string, Promise<string>>()

  async sign(
    session: ActiveEnvironmentBoundSession,
    path: string,
    options?: { readonly protocol?: string; readonly download?: boolean },
  ): Promise<string> {
    const signPath = toSignPath(path, options?.protocol)
    const download = options?.download === true
    const key = buildAssetCacheKey(session.environmentId, session.httpBaseUrl, signPath, download)
    const now = Date.now()
    const cached = this.entries.get(key)
    if (cached && cached.expiresAt > now + SIGNED_ASSET_REFRESH_SKEW_MS) {
      return cached.url
    }
    const pending = this.inflight.get(key)
    if (pending) return pending

    const request = (async () => {
      const signed = (await session.invokeRpc('remote_sign_asset_url', {
        path: signPath,
        ...(download ? { download: true } : {}),
      })) as SignedAssetRpcResponse
      const rel = signed.relativeUrl || signed.url
      const fullUrl =
        rel.startsWith('http://') || rel.startsWith('https://')
          ? rel
          : joinBaseUrlPath(session.httpBaseUrl, rel)
      if (typeof signed.expiresAt === 'number' && Number.isFinite(signed.expiresAt)) {
        this.entries.set(key, { url: fullUrl, expiresAt: signed.expiresAt })
      }
      return fullUrl
    })().finally(() => {
      this.inflight.delete(key)
    })

    this.inflight.set(key, request)
    return request
  }

  peekOrPrefetch(
    session: ActiveEnvironmentBoundSession,
    path: string,
    protocol?: string,
  ): string | null {
    const signPath = toSignPath(path, protocol)
    const key = buildAssetCacheKey(session.environmentId, session.httpBaseUrl, signPath, false)
    const now = Date.now()
    const cached = this.entries.get(key)
    if (cached && cached.expiresAt > now + SIGNED_ASSET_REFRESH_SKEW_MS) {
      return cached.url
    }
    void this.sign(session, path, { protocol }).catch(() => {})
    if (cached && cached.expiresAt > now) {
      return cached.url
    }
    if (protocol === 'kivio-preview') {
      return `${joinBaseUrlPath(session.httpBaseUrl, '/api/v1/preview')}?path=${encodeURIComponent(path)}`
    }
    return `${joinBaseUrlPath(session.httpBaseUrl, '/api/v1/asset')}?path=${encodeURIComponent(path)}`
  }

  async prewarmForRpc(
    cmd: string,
    _args: Record<string, unknown>,
    result: unknown,
    session: ActiveEnvironmentBoundSession,
  ): Promise<void> {
    if (cmd === 'create_html_preview' && typeof result === 'string' && result.trim()) {
      await this.sign(session, result, { protocol: 'kivio-preview' }).catch(() => {})
      return
    }
    if (cmd === 'mcp_app_load_resource' && isRecord(result) && typeof result.previewId === 'string') {
      await this.sign(session, result.previewId, { protocol: 'kivio-preview' }).catch(() => {})
      return
    }
    if (cmd === 'bots_open_page_preview' && isRecord(result) && typeof result.id === 'string') {
      await this.sign(session, result.id, { protocol: 'kivio-preview' }).catch(() => {})
      return
    }
    if (
      (cmd === 'chat_get_conversation' ||
        cmd === 'chat_get_conversation_window' ||
        cmd === 'chat_get_conversation_page') &&
      isRecord(result)
    ) {
      const conv = isRecord(result.conversation) ? result.conversation : null
      const convId =
        typeof conv?.id === 'string'
          ? conv.id
          : typeof _args.conversationId === 'string'
            ? _args.conversationId
            : null
      const messages = Array.isArray(conv?.messages)
        ? conv.messages
        : Array.isArray(result.messages)
          ? result.messages
          : []
      if (!convId || messages.length === 0) return

      const renderPaths = new Set<string>()
      for (const msg of messages) {
        if (!isRecord(msg)) continue
        const toolCalls = Array.isArray(msg.toolCalls)
          ? msg.toolCalls
          : Array.isArray(msg.tool_calls)
            ? msg.tool_calls
            : []
        for (const tc of toolCalls) {
          if (!isRecord(tc)) continue
          const sc = isRecord(tc.structuredContent)
            ? tc.structuredContent
            : isRecord(tc.structured_content)
              ? tc.structured_content
              : null
          if (!sc || sc.type !== 'html_render') continue
          const attId =
            typeof sc.attachmentId === 'string'
              ? sc.attachmentId
              : typeof sc.attachment_id === 'string'
                ? sc.attachment_id
                : null
          if (attId) {
            renderPaths.add(`render/${convId}/${attId}`)
          }
        }
      }
      if (renderPaths.size > 0) {
        await Promise.allSettled(
          Array.from(renderPaths).map((rp) =>
            this.sign(session, rp, { protocol: 'kivio-preview' }),
          ),
        )
      }
    }
  }

  clear(): void {
    this.entries.clear()
    this.inflight.clear()
  }
}

const sharedAssetCache = new SignedEnvironmentAssetCache()

export function resetSignedEnvironmentAssetCacheForTest(): void {
  sharedAssetCache.clear()
}

function wrapRpcSession(
  environmentId: string,
  session: EnvironmentRpcSession,
): ActiveEnvironmentBoundSession {
  return {
    environmentId,
    httpBaseUrl: session.prepared.httpBaseUrl,
    serverVersion: session.prepared.descriptor?.serverVersion,
    invokeRpc: (cmd, args, options) => session.invokeRpc(cmd, args, options),
    sendFrame: (frame) => session.sendFrame(frame),
    subscribeFrames: (listener) =>
      session.subscribeFrames((frame) => {
        if (isRecord(frame)) listener(frame)
      }),
  }
}

/**
 * Resolves a 30-minute bucketed HMAC-SHA256 signed asset URL against the active remote environment.
 * Returns `null` when the active environment is the embedded local Tauri backend with no remote session.
 */
export async function resolveSignedEnvironmentAssetUrl(
  path: string,
  options?: {
    readonly protocol?: string
    readonly download?: boolean
    readonly registry?: EnvironmentRegistry
  },
): Promise<string | null> {
  const registry = options?.registry ?? getSharedEnvironmentRegistry()
  const activeId = registry.getSnapshot().activeEnvironmentId
  if (registry.isEmbeddedPrimaryLocal(activeId)) return null
  const session = registry.getSupervisor(activeId)?.getSession()
  if (!session) return null
  return sharedAssetCache.sign(wrapRpcSession(activeId, session), path, {
    protocol: options?.protocol,
    download: options?.download,
  })
}

/**
 * Creates a live `ActiveEnvironmentSessionSource` bound to `EnvironmentRegistry`'s active environment.
 * Automatically tracks `activeEnvironmentId` switches, DPoP token renewals, and 60s LAN route upgrades.
 */
export function createRegistrySessionSource(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
): ActiveEnvironmentSessionSource {
  const listeners = new Set<() => void>()
  const wrappedByRaw = new WeakMap<EnvironmentRpcSession, ActiveEnvironmentBoundSession>()
  let watchedEnvId: string | null = null
  let unsubSupervisorSession: (() => void) | null = null
  let unsubSupervisorState: (() => void) | null = null

  function emitChange() {
    for (const listener of [...listeners]) {
      listener()
    }
  }

  function syncSupervisorSubscription() {
    const activeId = registry.getSnapshot().activeEnvironmentId
    const sup = registry.getSupervisor(activeId)
    if (watchedEnvId === activeId && unsubSupervisorSession) return
    const envSwitched = watchedEnvId !== null && watchedEnvId !== activeId
    watchedEnvId = activeId
    unsubSupervisorSession?.()
    unsubSupervisorSession = null
    unsubSupervisorState?.()
    unsubSupervisorState = null
    if (sup) {
      unsubSupervisorSession = sup.subscribeSession(() => {
        emitChange()
      })
      unsubSupervisorState = sup.subscribeState(() => {
        emitChange()
      })
    }
    if (envSwitched) {
      emitChange()
      void refreshSettingsSnapshot().catch(() => {})
    }
  }

  registry.subscribe(() => {
    syncSupervisorSubscription()
  })
  syncSupervisorSubscription()

  function getActiveSession(): ActiveEnvironmentBoundSession | null {
    syncSupervisorSubscription()
    const activeId = registry.getSnapshot().activeEnvironmentId
    if (registry.isEmbeddedPrimaryLocal(activeId)) return null
    const raw = registry.getSupervisor(activeId)?.getSession() ?? null
    if (!raw) return null
    let wrapped = wrappedByRaw.get(raw)
    if (!wrapped) {
      wrapped = wrapRpcSession(activeId, raw)
      wrappedByRaw.set(raw, wrapped)
    }
    return wrapped
  }

  return {
    getActiveSession,
    waitForActiveSession(signal: AbortSignal): Promise<ActiveEnvironmentBoundSession> {
      const immediate = getActiveSession()
      if (immediate) return Promise.resolve(immediate)
      if (signal.aborted) {
        return Promise.reject(new DOMException('Aborted', 'AbortError'))
      }
      return new Promise<ActiveEnvironmentBoundSession>((resolve, reject) => {
        let settled = false
        const cleanup = () => {
          signal.removeEventListener('abort', onAbort)
          unsub()
        }
        const onAbort = () => {
          if (settled) return
          settled = true
          cleanup()
          reject(new DOMException('Aborted', 'AbortError'))
        }
        const check = () => {
          if (settled) return
          const session = getActiveSession()
          if (session) {
            settled = true
            cleanup()
            resolve(session)
            return
          }
          const activeId = registry.getSnapshot().activeEnvironmentId
          const state = registry.getSupervisor(activeId)?.getState()
          if (
            state?.phase === 'blocked' &&
            state.lastFailure &&
            isConnectionAttemptError(state.lastFailure) &&
            state.lastFailure instanceof ConnectionBlockedError
          ) {
            settled = true
            cleanup()
            reject(state.lastFailure)
          }
        }
        const unsub = this.subscribeActiveSession(check)
        signal.addEventListener('abort', onAbort, { once: true })
        check()
      })
    },
    subscribeActiveSession(listener: () => void): () => void {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    resolveAssetUrl(path: string, protocol?: string): string | null {
      const session = getActiveSession()
      if (!session) return null
      return sharedAssetCache.peekOrPrefetch(session, path, protocol)
    },
    prewarmRpcAssets(cmd, args, result, session) {
      return sharedAssetCache.prewarmForRpc(cmd, args, result, session)
    },
  }
}

// ---- Desktop Multi-Environment Tauri Bridge ----

const DESKTOP_LOCAL_ONLY_EXACT = new Set([
  'kivio_client_store_read',
  'kivio_client_store_write',
  'kivio_primary_local_info',
  'kivio_link_host_snapshot',
  'kivio_link_host_update',
  'kivio_link_approve_device',
  'kivio_link_revoke_device',
  'kivio_ssh_environments_list',
  'kivio_ssh_environment_connect',
  'kivio_ssh_environment_disconnect',
  'kivio_preview_tunnels_list',
  'kivio_preview_tunnel_open',
  'kivio_preview_tunnel_close',
  'remote_web_snapshot',
  'remote_web_update_config',
  'remote_web_create_pairing',
  'remote_web_reveal_master_token',
  'remote_web_revoke_session',
  'remote_web_reset_master_token',
  'open_external',
  'start_dragging',
  'chat_write_clipboard_text',
  'chat_remember_last_route',
  'chat_report_notification_view',
  'chat_traffic_light_center_y',
  'chat_list_conversation_popouts',
  'chat_open_conversation_popout',
  'chat_focus_conversation_popout',
  'chat_take_external_sends',
  'chat_ack_external_send',
  'chat_renew_external_sends',
  'chat_release_external_sends',
  'dock_available_editors',
  'dock_workspace_watch_set',
])

const DESKTOP_LOCAL_ONLY_PREFIXES = [
  'plugin:window|',
  'plugin:webview|',
  'plugin:app|',
  'plugin:opener|',
  'plugin:shell|',
  'plugin:clipboard-manager|',
  'plugin:global-shortcut|',
  'plugin:process|',
  'plugin:updater|',
  'plugin:os|',
  'plugin:fs|',
  'plugin:notification|',
  'chat_window_',
  'translate_',
  'resolve_translation_',
  'lens_',
  'permissions_',
  'hotkey_',
]

const DESKTOP_ALWAYS_LOCAL_EVENTS = new Set([
  'kivio-link-changed',
  'kivio-link-host-changed',
  'remote-web-changed',
  'app-update-changed',
  'chat-open-request',
  'chat-popout-scope-changed',
  'chat-popouts-changed',
])

function isDesktopLocalOnlyCommand(cmd: string): boolean {
  if (DESKTOP_LOCAL_ONLY_EXACT.has(cmd)) return true
  return DESKTOP_LOCAL_ONLY_PREFIXES.some((prefix) => cmd.startsWith(prefix))
}

function isDesktopAlwaysLocalEvent(event: string): boolean {
  return event.startsWith('tauri://') || DESKTOP_ALWAYS_LOCAL_EVENTS.has(event)
}

function extractChannelId(raw: unknown): number | undefined {
  let value = raw
  if (value && typeof value === 'object' && SERIALIZE_TO_IPC_FN in value) {
    const serialize = (value as Record<string, unknown>)[SERIALIZE_TO_IPC_FN]
    if (typeof serialize === 'function') value = serialize.call(value)
  }
  const match = typeof value === 'string' && /^__CHANNEL__:(\d+)$/.exec(value)
  return match ? Number(match[1]) : undefined
}

interface TauriInternalsShape {
  invoke: (cmd: string, args?: Record<string, unknown>, options?: unknown) => Promise<unknown>
  convertFileSrc: (filePath: string, protocol?: string) => string
  transformCallback: (callback?: (payload: unknown) => void, once?: boolean) => number
  unregisterCallback: (id: number) => void
  runCallback?: (id: number, payload: unknown) => void
  callbacks?: Record<number, (payload: unknown) => void>
  metadata?: unknown
}

/**
 * Installs a zero-overhead multi-environment router around Desktop `window.__TAURI_INTERNALS__`.
 * - When `PrimaryLocal` is active (default), calls pass directly through to native Tauri IPC.
 * - When the user switches `activeEnvironmentId` to a remote machine, environment-owned RPCs,
 *   live `chat_protocol` channels, `ShellStream` updates, Tauri events, and 30m-bucketed signed
 *   asset URLs route dynamically to that remote environment's `EnvironmentRpcSession`.
 */
export function installDesktopMultiEnvironmentBridge(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
): () => void {
  if (typeof window === 'undefined') return () => {}
  const win = window as unknown as {
    __TAURI_INTERNALS__?: TauriInternalsShape & { __kivioMultiEnvInstalled?: boolean }
  }
  const internals = win.__TAURI_INTERNALS__
  if (!internals || internals.__kivioMultiEnvInstalled) return () => {}

  const nativeInvoke = internals.invoke.bind(internals)
  const nativeConvertFileSrc = internals.convertFileSrc.bind(internals)
  const nativeTransformCallback = internals.transformCallback.bind(internals)
  const nativeUnregisterCallback = internals.unregisterCallback.bind(internals)

  const sessionSource = createRegistrySessionSource(registry)
  const lifetime = new AbortController()
  const callbackFns = new Map<number, { fn: (payload: unknown) => void; once: boolean }>()
  const eventSubscribers = new Map<string, Set<number>>()
  const remoteChannels = new Map<
    number,
    { id: number; index: number; conversationId: string | null }
  >()

  let attachedSession: ActiveEnvironmentBoundSession | null = null
  let lastActiveEnvId: string | null = null
  let unsubFrames: (() => void) | null = null

  function invokeCallback(id: number, payload: unknown) {
    const entry = callbackFns.get(id)
    if (!entry) return
    if (entry.once) callbackFns.delete(id)
    try {
      entry.fn(payload)
    } catch (err) {
      queueMicrotask(() => {
        throw err
      })
    }
  }

  function dispatchSyntheticEvent(event: string, payload: unknown) {
    for (const handlerId of eventSubscribers.get(event) ?? []) {
      invokeCallback(handlerId, { event, id: handlerId, payload })
    }
  }

  function syncActiveEnvironment() {
    const snap = registry.getSnapshot()
    const currentEnvId = snap.activeEnvironmentId
    const isLocal = registry.isEmbeddedPrimaryLocal(currentEnvId)
    const nextSession = isLocal ? null : sessionSource.getActiveSession()

    const envChanged = lastActiveEnvId !== null && lastActiveEnvId !== currentEnvId
    lastActiveEnvId = currentEnvId

    if (nextSession !== attachedSession) {
      unsubFrames?.()
      unsubFrames = null
      attachedSession = nextSession
      if (nextSession) {
        for (const event of eventSubscribers.keys()) {
          if (!isDesktopAlwaysLocalEvent(event)) {
            nextSession.sendFrame({ type: 'listen', event })
          }
        }
        unsubFrames = nextSession.subscribeFrames((frame) => {
          if (registry.isEmbeddedPrimaryLocal()) return
          switch (frame.type) {
            case 'tauri_event':
              if (typeof frame.event === 'string' && !isDesktopAlwaysLocalEvent(frame.event)) {
                dispatchSyntheticEvent(frame.event, frame.payload)
              }
              break
            case 'chat_protocol': {
              const ev = isRecord(frame.event) ? frame.event : {}
              const cid = ev.conversationId
              for (const ch of Array.from(remoteChannels.values())) {
                if (!callbackFns.has(ch.id)) {
                  remoteChannels.delete(ch.id)
                  continue
                }
                if (!ch.conversationId || cid === ch.conversationId) {
                  invokeCallback(ch.id, { index: ch.index++, message: frame.event })
                }
              }
              break
            }
            case 'shell_event': {
              const ev = isRecord(frame.event) ? frame.event : {}
              if (ev.aggregateKind === 'bot') {
                dispatchSyntheticEvent('bots-changed', null)
              } else {
                dispatchSyntheticEvent('chat-conversations-changed', null)
              }
              break
            }
          }
        })
      }
    }

    if (envChanged) {
      remoteChannels.clear()
      dispatchSyntheticEvent('chat-protocol-channel-reset', null)
      dispatchSyntheticEvent('chat-conversations-changed', null)
      dispatchSyntheticEvent('bots-changed', null)
      void refreshSettingsSnapshot().catch(() => {})
    }
  }

  const unsubSource = sessionSource.subscribeActiveSession(syncActiveEnvironment)
  const unsubRegistry = registry.subscribe(syncActiveEnvironment)
  syncActiveEnvironment()

  internals.transformCallback = (callback = () => {}, once = false): number => {
    const wrapped = (payload: unknown) => {
      // Gate local environment-scoped Tauri events while viewing a remote environment
      if (
        !registry.isEmbeddedPrimaryLocal() &&
        isRecord(payload) &&
        typeof payload.event === 'string' &&
        !isDesktopAlwaysLocalEvent(payload.event)
      ) {
        return
      }
      callback(payload)
    }
    const id = nativeTransformCallback(wrapped, once)
    callbackFns.set(id, { fn: callback, once })
    return id
  }

  internals.unregisterCallback = (id: number): void => {
    callbackFns.delete(id)
    remoteChannels.delete(id)
    nativeUnregisterCallback(id)
  }

  internals.invoke = async (
    cmd: string,
    rawArgs?: Record<string, unknown>,
    options?: unknown,
  ): Promise<unknown> => {
    const args = isRecord(rawArgs) ? rawArgs : {}

    if (cmd === 'plugin:event|listen') {
      const event = typeof args.event === 'string' ? args.event : null
      const handler = typeof args.handler === 'number' ? args.handler : null
      if (event && handler !== null) {
        const set = eventSubscribers.get(event) ?? new Set<number>()
        const wasEmpty = set.size === 0
        set.add(handler)
        eventSubscribers.set(event, set)
        if (wasEmpty && attachedSession && !isDesktopAlwaysLocalEvent(event)) {
          attachedSession.sendFrame({ type: 'listen', event })
        }
      }
      return nativeInvoke(cmd, rawArgs, options)
    }

    if (cmd === 'plugin:event|unlisten') {
      const event = typeof args.event === 'string' ? args.event : null
      const eventId = typeof args.eventId === 'number' ? args.eventId : null
      if (event && eventId !== null) {
        const set = eventSubscribers.get(event)
        set?.delete(eventId)
        if (set && set.size === 0) {
          eventSubscribers.delete(event)
          if (attachedSession && !isDesktopAlwaysLocalEvent(event)) {
            attachedSession.sendFrame({ type: 'unlisten', event })
          }
        }
      }
      return nativeInvoke(cmd, rawArgs, options)
    }

    if (registry.isEmbeddedPrimaryLocal() || isDesktopLocalOnlyCommand(cmd)) {
      return nativeInvoke(cmd, rawArgs, options)
    }

    if (cmd.startsWith('plugin:dialog|')) {
      return null
    }

    if (cmd === 'open_html_render') {
      if (typeof args.conversationId === 'string' && typeof args.attachmentId === 'string') {
        const activeSess =
          sessionSource.getActiveSession() ??
          (await sessionSource.waitForActiveSession(lifetime.signal))
        const url = await sharedAssetCache.sign(
          activeSess,
          `render/${args.conversationId}/${args.attachmentId}`,
          { protocol: 'kivio-preview' },
        )
        return nativeInvoke('open_external', { url })
      }
      return null
    }

    if (cmd === 'chat_protocol_subscribe') {
      const id = extractChannelId(args.channel)
      if (id === undefined || !callbackFns.has(id)) {
        throw new Error('Invalid remote chat protocol channel')
      }
      const conversationId = typeof args.conversationId === 'string' ? args.conversationId : null
      for (const [existingId, existing] of remoteChannels) {
        if (existingId !== id && existing.conversationId === conversationId) {
          remoteChannels.delete(existingId)
        }
      }
      remoteChannels.set(id, { id, index: 0, conversationId })
      return null
    }

    const commandId = isMutatingRpcCommand(cmd) ? generateRpcCommandId() : undefined
    const activeSess =
      sessionSource.getActiveSession() ??
      (await sessionSource.waitForActiveSession(lifetime.signal))
    const result = await activeSess.invokeRpc(cmd, args, {
      ...(commandId ? { commandId } : {}),
      signal: lifetime.signal,
    })
    await sharedAssetCache.prewarmForRpc(cmd, args, result, activeSess)
    return result
  }

  internals.convertFileSrc = (filePath: string, protocol?: string): string => {
    if (registry.isEmbeddedPrimaryLocal()) {
      return nativeConvertFileSrc(filePath, protocol)
    }
    return sessionSource.resolveAssetUrl(filePath, protocol) ?? nativeConvertFileSrc(filePath, protocol)
  }

  internals.__kivioMultiEnvInstalled = true

  return () => {
    lifetime.abort()
    unsubFrames?.()
    unsubSource()
    unsubRegistry()
    internals.invoke = nativeInvoke
    internals.convertFileSrc = nativeConvertFileSrc
    internals.transformCallback = nativeTransformCallback
    internals.unregisterCallback = nativeUnregisterCallback
    delete internals.__kivioMultiEnvInstalled
  }
}
