import { Channel, invoke } from '@tauri-apps/api/core'
import { validateEvent, validateSync } from 'virtual:chat-protocol-validators'
import {
  CHAT_PROTOCOL_VERSION,
  type ChatHistoryCursor,
  type ChatProtocolEvent,
  type ChatRunEvent,
  type ChatRunEventEnvelope,
  type ChatRunSnapshot,
  type ChatSyncResult,
} from '../generated/chatProtocol'

export type ChatProtocolIssue = 'version_mismatch' | 'invalid_event' | 'resync_required'
export type ChatProtocolDelivery =
  | { source: 'live' }
  | { source: 'snapshot'; pendingInteractions: ChatRunSnapshot['pendingInteractions'] }
type Subscriber = (event: ChatProtocolEvent, delivery: ChatProtocolDelivery) => void

type RunState = {
  conversationId: string
  lastSeq: number
  terminal: boolean
  pending: Map<number, ChatRunEventEnvelope>
}

const MAX_PENDING_EVENTS = 500
const MAX_TERMINAL_RUNS = 256

function pruneTerminalRuns() {
  let terminalCount = 0
  for (const state of runs.values()) {
    if (state.terminal) terminalCount += 1
  }
  if (terminalCount <= MAX_TERMINAL_RUNS) return
  let toRemove = terminalCount - MAX_TERMINAL_RUNS
  for (const [runId, state] of runs) {
    if (!state.terminal) continue
    runs.delete(runId)
    toRemove -= 1
    if (toRemove <= 0) break
  }
}

const subscribers = new Set<Subscriber>()
const issueSubscribers = new Set<(issue: ChatProtocolIssue, conversationId?: string) => void>()
const runs = new Map<string, RunState>()
export type ChatSyncCheckpoint = Pick<ChatSyncResult, 'conversationRevision' | 'historyReplay'>
const syncing = new Map<string, { after?: ChatHistoryCursor; replay: Promise<ChatSyncCheckpoint | undefined> }>()
const liveDuringSync = new Map<string, ChatRunEventEnvelope[]>()
const conversationRevisions = new Map<string, number>()
const syncRetryAttempts = new Map<string, number>()
const syncRetryTimers = new Map<string, ReturnType<typeof setTimeout>>()
const exclusiveConversationIds = new Set<string>()
const projectionRecoveries = new Map<string, symbol>()
let nativeListener: Promise<void> | null = null
let subscribeConversationId: string | null = null
let subscribeGeneration = 0
let channelResetHooked = false

const CHAT_PROTOCOL_CHANNEL_RESET_EVENT = 'chat-protocol-channel-reset'

/** 弹出窗在订阅前调用：该 WebView 的通道只收这一条对话。主窗不要调。 */
export function configureChatProtocolFilter(conversationId: string | null) {
  if (subscribeConversationId === conversationId) return
  subscribeConversationId = conversationId
  // 已经订过 All 的话必须重订，否则 nativeListener 单例会把错误的 filter 钉死到窗口关掉。
  if (nativeListener) {
    nativeListener = null
    void ensureListener()
  }
}

/** 主窗 All 订阅者：这些对话的高频帧被独占路由跳过，seq 缺口不要当丢包去 sync。 */
export function setExclusiveConversationIds(ids: Iterable<string>) {
  const next = new Set(ids)
  for (const id of exclusiveConversationIds) {
    if (!next.has(id) && [...runs.values()].some((run) => run.conversationId === id && !run.terminal)) {
      projectionRecoveries.set(id, Symbol())
    }
  }
  exclusiveConversationIds.clear()
  for (const id of next) {
    if (!id) continue
    projectionRecoveries.delete(id)
    exclusiveConversationIds.add(id)
  }
}

export function knownChatConversationRevision(conversationId: string): number {
  return conversationRevisions.get(conversationId) ?? 0
}

export function recordChatConversationRevision(conversationId: string, revision: number) {
  if (!Number.isFinite(revision)) return
  conversationRevisions.set(conversationId, Math.max(knownChatConversationRevision(conversationId), revision))
}

function reportIssue(issue: ChatProtocolIssue, conversationId?: string) {
  for (const subscriber of issueSubscribers) subscriber(issue, conversationId)
}

function dispatch(event: ChatProtocolEvent, delivery: ChatProtocolDelivery = { source: 'live' }) {
  // 一个订阅者抛错不能连累其他订阅者：共用一条通道后这里是单点。
  for (const subscriber of subscribers) {
    try {
      subscriber(event, delivery)
    } catch (error) {
      console.error('Chat protocol subscriber threw', error, event)
    }
  }
}

function runState(event: ChatRunEventEnvelope): RunState {
  const existing = runs.get(event.runId)
  if (existing) return existing
  const created: RunState = {
    conversationId: event.conversationId,
    lastSeq: 0,
    terminal: false,
    pending: new Map(),
  }
  runs.set(event.runId, created)
  return created
}

function isTerminal(
  event: ChatRunEventEnvelope,
): event is Extract<ChatRunEventEnvelope, { type: 'run_completed' | 'run_failed' | 'run_cancelled' }> {
  return event.type === 'run_completed'
    || event.type === 'run_failed'
    || event.type === 'run_cancelled'
}

/** 独占路由仍会发给主窗 All 的低频边沿。它们和被跳过的 token 共用 seq，不能当缺口去 sync。 */
function isExclusiveSparseLifecycle(type: ChatRunEventEnvelope['type']): boolean {
  return type === 'run_started'
    || type === 'run_completed'
    || type === 'run_failed'
    || type === 'run_cancelled'
    || type === 'session_consent_requested'
    || type === 'tool_approval_requested'
    || type === 'tool_approval_withdrawn'
    || type === 'user_prompt_requested'
    || type === 'user_prompt_resolved'
}

function advanceTerminalRevision(event: ChatRunEventEnvelope) {
  if (isTerminal(event)) recordChatConversationRevision(event.conversationId, event.conversationRevision)
}

function scheduleSync(conversationId: string, delayMs = 0) {
  if (syncRetryTimers.has(conversationId)) return
  const timer = setTimeout(() => {
    syncRetryTimers.delete(conversationId)
    void syncChatProtocol(conversationId)
  }, delayMs)
  syncRetryTimers.set(conversationId, timer)
}

function retrySync(conversationId: string) {
  const attempts = (syncRetryAttempts.get(conversationId) ?? 0) + 1
  syncRetryAttempts.set(conversationId, attempts)
  if (attempts <= 3) {
    scheduleSync(conversationId, 250 * attempts)
    return
  }
  // 放弃补洞时得把该会话的 run 状态一起丢掉，否则前端 reload 也带不走缺口，
  // 下次 sync 还是带着老 cursor 去要补丁。丢掉后后端会回快照。
  for (const [runId, state] of runs) {
    if (state.conversationId === conversationId) runs.delete(runId)
  }
  syncRetryAttempts.delete(conversationId)
  reportIssue('resync_required', conversationId)
}

function applyRunEvent(event: ChatRunEventEnvelope) {
  // Live worker updates outlive their spawning run and do not have a replay sequence.
  if (event.type === 'subagent_updated' && event.seq === 0) {
    dispatch(event)
    return
  }
  const state = runState(event)
  // HookFailed 是旁路警告，可在 run 已终态、甚至 hub 已 prune（seq=0 直播帧）之后到达。
  // 不当成内容序列的缺口，也不因 terminal 丢弃——否则黄条永远出不来。
  if (event.type === 'hook_failed') {
    if (event.seq > state.lastSeq) state.lastSeq = event.seq
    dispatch(event)
    return
  }
  if (event.seq <= state.lastSeq) return
  if (state.terminal) return
  // 主窗 All：弹出窗独占时 token 不进这条 Channel，run_started 之后直接到审批/终态。
  // 把中间 seq 当缺口会 chat_sync_state 把整段流再拉回主窗，独占路由白做。
  // 弹出窗（订了 Conversation）仍应把缺口当丢包，走 sync。
  if (
    event.seq > state.lastSeq + 1
    && !subscribeConversationId
    && exclusiveConversationIds.has(event.conversationId)
    && isExclusiveSparseLifecycle(event.type)
  ) {
    state.lastSeq = event.seq - 1
  }
  if (event.seq > state.lastSeq + 1) {
    if (state.pending.size >= MAX_PENDING_EVENTS) {
      // 缺口补不上时 pending 会把整个回答（几千个 delta）攒进内存且永不派发。
      // 丢掉这个 run 的状态：下次 sync 不带它的 cursor，后端直接回快照重建。
      runs.delete(event.runId)
      void syncChatProtocol(event.conversationId)
      return
    }
    state.pending.set(event.seq, event)
    void syncChatProtocol(event.conversationId)
    return
  }
  // 先推进 lastSeq/terminal 再派发：即使派发路径出问题，序列也不会卡在原地
  // 把之后每一帧都判成 gap。
  let next: ChatRunEventEnvelope | undefined = event
  while (next) {
    advanceTerminalRevision(next)
    state.lastSeq = next.seq
    state.terminal = isTerminal(next)
    dispatch(next)
    if (state.terminal) {
      pruneTerminalRuns()
      return
    }
    next = state.pending.get(state.lastSeq + 1)
    if (next) state.pending.delete(next.seq)
  }
}

function isContinuousReplay(
  conversationId: string,
  replay: Extract<ChatSyncResult['runs'][number], { kind: 'events' }>,
): boolean {
  const state = runs.get(replay.runId)
  const expectedFrom = (state?.lastSeq ?? 0) + 1
  if (replay.fromSeq !== expectedFrom) return false
  let expectedSeq = expectedFrom
  for (const event of replay.events) {
    if (
      event.conversationId !== conversationId
      || event.runId !== replay.runId
      || event.seq !== expectedSeq
    ) return false
    expectedSeq += 1
  }
  return replay.throughSeq === expectedSeq - 1
}

function isSemanticallyValidSnapshot(conversationId: string, snapshot: ChatRunSnapshot): boolean {
  const terminalType = snapshot.terminal?.type
  const terminalMatchesStatus = snapshot.status === 'running'
    ? snapshot.terminal === null
    : snapshot.status === 'completed'
      ? terminalType === 'run_completed'
      : snapshot.status === 'failed'
        ? terminalType === 'run_failed'
        : terminalType === 'run_cancelled'
  const recovery = snapshot.recovery
  const validRecovery = recovery === null || (
    recovery.groupId.length > 0
    && recovery.groupSize > 0
    && recovery.armIndex < recovery.groupSize
    && (recovery.activeArmCount === undefined
      || (recovery.activeArmCount > 0 && recovery.activeArmCount <= recovery.groupSize))
    && recovery.providerId.length > 0
    && recovery.model.length > 0
  )
  return snapshot.conversationId === conversationId
    && validRecovery
    && terminalMatchesStatus
    && snapshot.subagents.every((event) => event.type === 'subagent_updated')
    && (snapshot.compaction === null || snapshot.compaction.type === 'compaction_updated')
    && snapshot.pendingInteractions.every((event) => (
      event.type === 'session_consent_requested'
      || event.type === 'tool_approval_requested'
      || event.type === 'user_prompt_requested'
    ))
    && snapshot.warnings.every((event) => event.type === 'hook_failed')
}

function applyEvent(event: ChatProtocolEvent) {
  if (event.scope === 'conversation') {
    const current = conversationRevisions.get(event.conversationId) ?? 0
    if (event.revision < current && event.type !== 'subagent_activity_added') return
    recordChatConversationRevision(event.conversationId, event.revision)
    dispatch(event)
    return
  }
  if (syncing.has(event.conversationId)) {
    const queue = liveDuringSync.get(event.conversationId) ?? []
    // A dropped suffix needs a new snapshot even if no more live events arrive.
    if (queue.length >= MAX_PENDING_EVENTS) {
      projectionRecoveries.set(event.conversationId, Symbol())
      liveDuringSync.delete(event.conversationId)
      for (const [runId, state] of runs) {
        if (state.conversationId === event.conversationId) runs.delete(runId)
      }
      return
    }
    queue.push(event)
    liveDuringSync.set(event.conversationId, queue)
    return
  }
  applyRunEvent(event)
}

function syntheticEnvelope(snapshot: ChatRunSnapshot, event: ChatRunEvent): ChatRunEventEnvelope {
  return {
    protocolVersion: CHAT_PROTOCOL_VERSION,
    scope: 'run',
    conversationId: snapshot.conversationId,
    runId: snapshot.runId,
    messageId: snapshot.messageId,
    seq: snapshot.lastSeq,
    baseRevision: snapshot.baseRevision,
    ...event,
  }
}

function applySnapshot(snapshot: ChatRunSnapshot) {
  const state: RunState = {
    conversationId: snapshot.conversationId,
    lastSeq: snapshot.lastSeq,
    terminal: snapshot.status !== 'running',
    pending: new Map(),
  }
  runs.set(snapshot.runId, state)
  const restored = { source: 'snapshot' as const, pendingInteractions: snapshot.pendingInteractions }
  dispatch(syntheticEnvelope(snapshot, { type: 'run_started', recovery: snapshot.recovery }), restored)
  const orderedSegments = [...snapshot.segments].sort((left, right) => left.order - right.order)
  // A CLI can interleave unsegmented text with timeline entries. Restore the
  // aggregate independently when the segments cannot reproduce its prefix.
  const segmentPrefixLength = (kind: 'text' | 'reasoning', full: string): number | null => {
    let offset = 0
    for (const segment of orderedSegments) {
      if (segment.kind !== kind) continue
      const part = segment.text ?? ''
      if (!part) continue
      if (full && !full.startsWith(part, offset)) return null
      offset += part.length
    }
    return offset
  }
  const contentPrefixLength = segmentPrefixLength('text', snapshot.content)
  const reasoningPrefixLength = segmentPrefixLength('reasoning', snapshot.reasoning)
  for (const segment of orderedSegments) {
    const text = segment.text ?? ''
    if (segment.kind === 'reasoning') {
      dispatch(syntheticEnvelope(snapshot, { type: 'reasoning_delta', delta: reasoningPrefixLength === null ? '' : text, segment }), restored)
    } else {
      const delta = segment.kind === 'text' && contentPrefixLength !== null ? text : ''
      dispatch(syntheticEnvelope(snapshot, { type: 'text_delta', delta, segment }), restored)
    }
  }
  const reasoning = snapshot.reasoning.slice(reasoningPrefixLength ?? 0)
  const content = snapshot.content.slice(contentPrefixLength ?? 0)
  if (reasoning) dispatch(syntheticEnvelope(snapshot, { type: 'reasoning_delta', delta: reasoning, segment: null }), restored)
  if (content) dispatch(syntheticEnvelope(snapshot, { type: 'text_delta', delta: content, segment: null }), restored)
  for (const tool of snapshot.tools) {
    dispatch(syntheticEnvelope(snapshot, { type: 'tool_updated', tool }), restored)
  }
  if (snapshot.contextUsage) {
    dispatch(syntheticEnvelope(snapshot, { type: 'context_usage_updated', usage: snapshot.contextUsage }), restored)
  }
  for (const subagent of snapshot.subagents) {
    dispatch(syntheticEnvelope(snapshot, subagent), restored)
  }
  if (snapshot.compaction) {
    dispatch(syntheticEnvelope(snapshot, snapshot.compaction), restored)
  }
  if (snapshot.todoState) {
    dispatch(syntheticEnvelope(snapshot, { type: 'todo_updated', todoState: snapshot.todoState }), restored)
  }
  if (snapshot.planState) {
    dispatch(syntheticEnvelope(snapshot, { type: 'plan_updated', planState: snapshot.planState }), restored)
  }
  for (const pending of snapshot.pendingInteractions) {
    dispatch(syntheticEnvelope(snapshot, pending), restored)
  }
  for (const warning of snapshot.warnings) {
    dispatch(syntheticEnvelope(snapshot, warning), restored)
  }
  if (snapshot.statusNote || snapshot.retryStatus) {
    dispatch(syntheticEnvelope(snapshot, { type: 'status_note_updated', note: snapshot.statusNote, retry: snapshot.retryStatus }), restored)
  }
  if (snapshot.cliConnectingAgent) {
    dispatch(syntheticEnvelope(snapshot, { type: 'cli_connection_updated', agent: snapshot.cliConnectingAgent }), restored)
  }
  if (snapshot.terminal) dispatch(syntheticEnvelope(snapshot, snapshot.terminal), restored)
}

function handleLiveEvent(payload: unknown) {
  if (typeof payload !== 'object' || payload === null) {
    reportIssue('invalid_event')
    return
  }
  const version = (payload as { protocolVersion?: unknown }).protocolVersion
  if (version !== CHAT_PROTOCOL_VERSION) {
    reportIssue('version_mismatch')
    return
  }
  // Ajv 全量校验只在 dev 跑：事件与 sync 快照均由同进程 Rust 端生成（protocol.rs 是唯一源），
  // 生产环境只做顶层结构与语义不变量校验，避免超大快照在主线程上耗费数十毫秒跑递归 schema 校验。
  if (import.meta.env.DEV && !validateEvent(payload)) {
    console.error('Rejected invalid chat protocol event', validateEvent.errors, payload)
    const conversationId = (payload as { conversationId?: unknown }).conversationId
    reportIssue('invalid_event', typeof conversationId === 'string' ? conversationId : undefined)
    if (typeof conversationId === 'string') void syncChatProtocol(conversationId)
    return
  }
  applyEvent(payload as ChatProtocolEvent)
}

function hookChannelResetListener() {
  if (channelResetHooked) return
  channelResetHooked = true
  // 必须绑当前 WebView：全局 listen 会收到其它窗口的 emit_to（见 App.tsx chat-open-request）。
  void import('@tauri-apps/api/window').then(({ getCurrentWindow }) => (
    getCurrentWindow().listen(CHAT_PROTOCOL_CHANNEL_RESET_EVENT, () => {
      void resubscribeChatProtocol()
    })
  )).catch(() => {
    channelResetHooked = false
  })
}

function conversationIdsToResync(): string[] {
  if (subscribeConversationId) return [subscribeConversationId]
  const ids = new Set<string>()
  for (const state of runs.values()) {
    if (state.terminal) continue
    if (exclusiveConversationIds.has(state.conversationId) && state.pending.size === 0) continue
    if (state.pending.size > 0 || state.lastSeq > 1) ids.add(state.conversationId)
  }
  return [...ids]
}

async function startListener() {
  const generation = ++subscribeGeneration
  const channel = new Channel<unknown>()
  channel.onmessage = (payload) => {
    if (generation !== subscribeGeneration) return
    handleLiveEvent(payload)
  }
  const conversationId = subscribeConversationId
  await invoke('chat_protocol_subscribe', {
    channel,
    conversationId,
  })
  hookChannelResetListener()
  if (generation !== subscribeGeneration) return
}

async function ensureListener() {
  // 实时协议走 Tauri ipc Channel（点对点、保序），不再经过全局事件总线的
  // 广播 + 逐 WebView 反序列化。WebView 重载后模块级单例归零，重新订阅即替换
  // 该窗口 label 的槽；弹出窗带 conversationId 只收自己那条对话。
  // 订阅空窗期丢掉的事件由挂载时的 chat_sync_state 对账补齐。
  nativeListener ??= startListener().catch((error) => {
    nativeListener = null
    throw error
  })
  await nativeListener
}

/** Channel 投递失败或 filter 订错后重建通道，再对已知会话 sync。 */
let resubscribeInFlight = false
let resubscribePending = false
export async function resubscribeChatProtocol() {
  if (resubscribeInFlight) {
    resubscribePending = true
    return
  }
  resubscribeInFlight = true
  try {
    do {
      resubscribePending = false
      subscribeGeneration += 1
      nativeListener = null
      await ensureListener()
      await Promise.all(conversationIdsToResync().map((id) => syncChatProtocol(id)))
    } while (resubscribePending)
  } finally {
    resubscribeInFlight = false
  }
}

export async function subscribeChatProtocol(subscriber: Subscriber) {
  subscribers.add(subscriber)
  await ensureListener()
  return () => subscribers.delete(subscriber)
}

export function subscribeChatProtocolIssues(
  subscriber: (issue: ChatProtocolIssue, conversationId?: string) => void,
) {
  issueSubscribers.add(subscriber)
  return () => issueSubscribers.delete(subscriber)
}

/** Concurrent gap recovery and navigation share a replay and its durable watermark. */
export function syncChatProtocol(conversationId: string, after?: ChatHistoryCursor): Promise<ChatSyncCheckpoint | undefined> {
  const inFlight = syncing.get(conversationId)
  if (inFlight) {
    if (!after || (after.revision === inFlight.after?.revision && after.source === inFlight.after.source)) {
      return inFlight.replay
    }
    // A live gap request may have started without the newly selected window's cursor.
    return inFlight.replay.then(() => syncChatProtocol(conversationId, after))
  }
  const replay = replayChatProtocol(conversationId, after)
  syncing.set(conversationId, { after, replay })
  return replay
}

function hasValidSyncShape(value: unknown): value is ChatSyncResult {
  if (typeof value !== 'object' || value === null) return false
  const candidate = value as Partial<ChatSyncResult>
  return (
    (candidate.conversationRevision === null || typeof candidate.conversationRevision === 'number')
    && Array.isArray(candidate.missingRunIds)
    && Array.isArray(candidate.runs)
  )
}

async function replayChatProtocol(conversationId: string, after?: ChatHistoryCursor) {
  let checkpoint: ChatSyncCheckpoint | undefined
  let acceptedSync = false
  let projectionRecovery: symbol | undefined
  try {
    await ensureListener()
    // 只给还在跑的 run 带 cursor：后端 5 分钟后会剪掉已完成的 run，
    // 再带着它们的 cursor 去 sync 只会被算进 missingRunIds，白触发一次全量 reload。
    // run 的状态本身要留着（快照恢复/去重还要用），所以是不带 cursor，不是删。
    // A sparse lifecycle cursor from a popout may be ahead of text the main
    // window never received. Rebuild the running projection from a snapshot.
    projectionRecovery = projectionRecoveries.get(conversationId)
    const cursors = projectionRecovery ? [] : [...runs.entries()]
      .filter(([, state]) => state.conversationId === conversationId && !state.terminal)
      .map(([runId, state]) => ({ runId, lastSeq: state.lastSeq }))
    const revisionBeforeRequest = conversationRevisions.get(conversationId)
    const result = await invoke<unknown>('chat_sync_state', {
      request: { protocolVersion: CHAT_PROTOCOL_VERSION, conversationId, cursors, ...(after ? { after } : {}) },
    })
    const resultVersion = typeof result === 'object' && result !== null
      ? (result as { protocolVersion?: unknown }).protocolVersion
      : undefined
    if (resultVersion !== CHAT_PROTOCOL_VERSION) {
      reportIssue('version_mismatch')
      return
    }
    if (!hasValidSyncShape(result) || (import.meta.env.DEV && !validateSync(result))) {
      console.error('Rejected invalid chat protocol sync result', validateSync.errors, result)
      reportIssue('invalid_event')
      retrySync(conversationId)
      return
    }
    const validated = result
    const invalidRun = validated.runs.find((run) => (
      run.kind === 'snapshot'
        ? !isSemanticallyValidSnapshot(conversationId, run.snapshot)
        : !isContinuousReplay(conversationId, run)
    ))
    if (invalidRun) {
      console.error('Rejected invalid chat protocol sync run', invalidRun)
      reportIssue('invalid_event', conversationId)
      retrySync(conversationId)
      return
    }
    acceptedSync = true
    if (projectionRecovery && projectionRecoveries.get(conversationId) === projectionRecovery) {
      projectionRecoveries.delete(conversationId)
    }
    // 本窗口没见过这个会话时，直接把后端 revision 收下当基线。
    // 任何有内容的会话 revision 都 > 0，把「没见过」当「落后」会导致
    // 第一次切进任何会话都必定触发一次多余的全量 reload。
    const knownRevision = conversationRevisions.get(conversationId)
    if (!after && knownRevision !== undefined && (validated.conversationRevision === null || validated.conversationRevision > knownRevision)) {
      reportIssue('resync_required', conversationId)
    }
    if (validated.conversationRevision !== null) {
      // Restoring a backup can replace a source with an older revision. Only reset
      // the old watermark if no newer live revision arrived during the handshake.
      if (after && !validated.historyReplay && validated.conversationRevision < after.revision
        && knownRevision === revisionBeforeRequest) {
        conversationRevisions.set(conversationId, validated.conversationRevision)
      } else recordChatConversationRevision(conversationId, validated.conversationRevision)
    }
    if (validated.missingRunIds.length > 0) {
      for (const runId of validated.missingRunIds) runs.delete(runId)
      reportIssue('resync_required', conversationId)
    }
    for (const run of validated.runs) {
      if (run.kind === 'snapshot') {
        applySnapshot(run.snapshot)
      } else {
        for (const event of run.events) applyRunEvent(event)
      }
    }
    // A missing cursor cannot establish the retained display window as current.
    if (!validated.missingRunIds.length) {
      checkpoint = { conversationRevision: validated.conversationRevision, historyReplay: validated.historyReplay }
    }
  } catch (error) {
    if (String(error).toLowerCase().includes('protocol version mismatch')) {
      reportIssue('version_mismatch')
      return
    }
    console.error('Failed to synchronize chat protocol state', error)
    retrySync(conversationId)
  } finally {
    syncing.delete(conversationId)
    const queued = liveDuringSync.get(conversationId) ?? []
    liveDuringSync.delete(conversationId)
    queued.sort((left, right) => left.seq - right.seq)
    for (const event of queued) applyRunEvent(event)
    const unresolvedGap = [...runs.values()].some(
      (state) => state.conversationId === conversationId && state.pending.size > 0 && !state.terminal,
    )
    if (unresolvedGap || projectionRecoveries.has(conversationId)) checkpoint = undefined
    if (acceptedSync && unresolvedGap) retrySync(conversationId)
    else if (acceptedSync) syncRetryAttempts.delete(conversationId)
    if (acceptedSync && projectionRecoveries.has(conversationId)) scheduleSync(conversationId)
  }
  return checkpoint
}

export const chatProtocolTesting = {
  reset() {
    runs.clear()
    syncing.clear()
    liveDuringSync.clear()
    conversationRevisions.clear()
    exclusiveConversationIds.clear()
    projectionRecoveries.clear()
    syncRetryAttempts.clear()
    for (const timer of syncRetryTimers.values()) clearTimeout(timer)
    syncRetryTimers.clear()
    subscribers.clear()
    issueSubscribers.clear()
    subscribeConversationId = null
    resubscribeInFlight = false
  },
  resetNativeListener() {
    nativeListener = null
    subscribeGeneration += 1
  },
  subscribe(subscriber: Subscriber) {
    subscribers.add(subscriber)
    return () => subscribers.delete(subscriber)
  },
  ingest(event: ChatProtocolEvent) {
    applyEvent(event)
  },
  applySnapshot(snapshot: ChatRunSnapshot) {
    applySnapshot(snapshot)
  },
  validate(payload: unknown) {
    return import.meta.env.DEV ? validateEvent(payload) : true
  },
  validateSync(payload: unknown) {
    return validateSync(payload)
  },
  isContinuousReplay,
  isSemanticallyValidSnapshot,
  conversationIdsToResync,
}
