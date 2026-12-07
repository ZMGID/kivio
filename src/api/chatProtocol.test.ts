import { beforeEach, describe, expect, it, vi } from 'vitest'
import type {
  ChatRunEventEnvelope,
  ChatRunSnapshot,
} from '../generated/chatProtocol'
import {
  chatProtocolTesting,
  configureChatProtocolFilter,
  knownChatConversationRevision,
  setExclusiveConversationIds,
  subscribeChatProtocolIssues,
  syncChatProtocol,
} from './chatProtocol'

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  // 生产代码经 Channel 订阅实时事件;测试用 chatProtocolTesting.ingest 直灌,
  // 这里只要一个能被 new 的空壳。
  Channel: class {
    onmessage: ((payload: unknown) => void) | null = null
  },
}))

function event(seq: number, type: ChatRunEventEnvelope['type'] = 'run_started') {
  const common = {
    protocolVersion: 1,
    scope: 'run' as const,
    conversationId: 'conversation',
    runId: 'run',
    messageId: 'message',
    seq,
    baseRevision: 0,
  }
  if (type === 'text_delta') {
    return { ...common, type, delta: `${seq}`, segment: null } as ChatRunEventEnvelope
  }
  if (type === 'run_completed') {
    return { ...common, type, full: 'done', conversationRevision: 2 } as ChatRunEventEnvelope
  }
  if (type === 'hook_failed') {
    return {
      ...common,
      type,
      hookName: 'after',
      event: 'agent_end',
      message: 'boom',
    } as ChatRunEventEnvelope
  }
  return { ...common, type: 'run_started', recovery: null } as ChatRunEventEnvelope
}

function snapshot(overrides: Partial<ChatRunSnapshot> = {}): ChatRunSnapshot {
  return {
    protocolVersion: 1,
    conversationId: 'conversation',
    runId: 'run',
    messageId: 'message',
    lastSeq: 7,
    baseRevision: 1,
    recovery: null,
    status: 'running',
    content: '',
    reasoning: '',
    segments: [],
    tools: [],
    contextUsage: null,
    subagents: [],
    compaction: null,
    todoState: null,
    planState: null,
    pendingInteractions: [],
    warnings: [],
    statusNote: null,
    terminal: null,
    ...overrides,
  }
}

describe('chat protocol sequencing', () => {
  // 缺口会真的触发一次 sync（applyEvent 期间进 liveDuringSync，sync 收尾时才排干），
  // 所以这里必须给 invoke 一个合法空结果，并在断言前 flush 掉那一轮异步。
  beforeEach(() => {
    chatProtocolTesting.reset()
    invokeMock.mockReset()
    invokeMock.mockResolvedValue({
      protocolVersion: 1,
      conversationRevision: 0,
      missingRunIds: [],
      runs: [],
    })
  })

  const flushSync = () => new Promise((resolve) => setTimeout(resolve, 0))

  it('validates and delivers an authoritative text correction exactly once', async () => {
    const seen: ChatRunEventEnvelope[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item)
    })
    chatProtocolTesting.ingest(event(1))
    const correction: ChatRunEventEnvelope = { ...event(2), type: 'text_segment_replaced',
      segmentId: 'text-1', text: '最终🌱', content: '最终🌱' }
    chatProtocolTesting.ingest(correction)
    chatProtocolTesting.ingest(correction)
    await flushSync()
    expect(seen).toEqual([event(1), correction])
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('drops duplicates and drains a buffered gap in order', async () => {
    const seen: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.seq)
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(3, 'text_delta'))
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'text_delta'))
    await flushSync()
    expect(seen).toEqual([1, 2, 3])
  })

  it('does not sync exclusive-skipped frames on the All subscriber', async () => {
    setExclusiveConversationIds(['conversation'])
    const seen: Array<{ seq: number; type: string }> = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push({ seq: item.seq, type: item.type })
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(80, 'run_completed'))
    await flushSync()
    expect(seen).toEqual([
      { seq: 1, type: 'run_started' },
      { seq: 80, type: 'run_completed' },
    ])
    expect(invokeMock.mock.calls.some((call) => call[0] === 'chat_sync_state')).toBe(false)
  })

  it('still syncs a content gap on the All subscriber even for popped conversations', async () => {
    setExclusiveConversationIds(['conversation'])
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(5, 'text_delta'))
    await flushSync()
    expect(invokeMock.mock.calls.some((call) => call[0] === 'chat_sync_state')).toBe(true)
  })

  it('replays the missing answer prefix when a running popout returns to the main window', async () => {
    setExclusiveConversationIds(['conversation'])
    const seen: string[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run' && item.type === 'text_delta') seen.push(item.delta)
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest({
      ...event(5), type: 'tool_approval_withdrawn', interactionId: 'approval',
    })
    setExclusiveConversationIds([])
    invokeMock.mockImplementation((command, { request }) => {
      if (command !== 'chat_sync_state') return Promise.resolve()
      return Promise.resolve({
        protocolVersion: 1,
        conversationRevision: 1,
        missingRunIds: [],
        runs: request.cursors.length
          ? [{ kind: 'events', runId: 'run', fromSeq: 6, throughSeq: 6, events: [event(6, 'text_delta')] }]
          : [{ kind: 'snapshot', snapshot: snapshot({ lastSeq: 6, content: 'Answer written in the popout' }) }],
      })
    })
    await syncChatProtocol('conversation')
    chatProtocolTesting.ingest(event(7, 'text_delta'))
    expect(seen).toEqual(['Answer written in the popout', '7'])
  })

  it('still syncs a lifecycle gap on a Conversation subscriber', async () => {
    configureChatProtocolFilter('conversation')
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(80, 'run_completed'))
    await flushSync()
    expect(invokeMock.mock.calls.some((call) => call[0] === 'chat_sync_state')).toBe(true)
  })

  it('rejects late nonduplicate events after a continuous terminal', () => {
    const seen: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.seq)
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'run_completed'))
    chatProtocolTesting.ingest(event(3, 'text_delta'))
    expect(seen).toEqual([1, 2])
  })

  it('still delivers hook_failed after the run is terminal', () => {
    const seen: string[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.type)
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'run_completed'))
    chatProtocolTesting.ingest(event(3, 'hook_failed'))
    chatProtocolTesting.ingest(event(0, 'hook_failed'))
    chatProtocolTesting.ingest(event(4, 'text_delta'))
    expect(seen).toEqual(['run_started', 'run_completed', 'hook_failed', 'hook_failed'])
  })

  it('delivers unsequenced live worker progress after the spawning run ends', () => {
    const seen: ChatRunEventEnvelope[] = []
    chatProtocolTesting.subscribe((item) => { if (item.scope === 'run') seen.push(item) })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'run_completed'))
    const progress: ChatRunEventEnvelope = {
      protocolVersion: 1, scope: 'run', conversationId: 'conversation',
      runId: '', messageId: '', seq: 0, baseRevision: 0, type: 'subagent_updated',
      parentToolCallId: 'spawn', taskId: 'worker', name: 'Worker', model: null,
      depth: 1, status: 'running', preview: 'working', steps: [],
    }
    expect(chatProtocolTesting.validate(progress)).toBe(true)
    chatProtocolTesting.ingest(progress)
    chatProtocolTesting.ingest({ ...progress, runId: 'run', seq: 3 })
    expect(seen).toEqual([event(1), event(2, 'run_completed'), progress])
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('commits a buffered terminal only after the sequence gap closes', async () => {
    const seen: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.seq)
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(3, 'run_completed'))
    chatProtocolTesting.ingest(event(4, 'text_delta'))
    chatProtocolTesting.ingest(event(2, 'text_delta'))
    await flushSync()
    expect(seen).toEqual([1, 2, 3])
  })

  it('keeps the stream alive when a subscriber throws', () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    const seen: number[] = []
    chatProtocolTesting.subscribe(() => {
      throw new Error('bad handler')
    })
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.seq)
    })

    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'text_delta'))
    chatProtocolTesting.ingest(event(3, 'run_completed'))

    expect(seen).toEqual([1, 2, 3])
    expect(errorSpy).toHaveBeenCalled()
    errorSpy.mockRestore()
  })

  it('drops the run state instead of buffering an unbounded gap', async () => {
    const seen: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.seq)
    })
    chatProtocolTesting.ingest(event(1))
    for (let seq = 3; seq < 700; seq += 1) chatProtocolTesting.ingest(event(seq, 'text_delta'))
    await flushSync()

    // 状态被丢掉后，序列从头开始也能重新收下（等待 sync 回快照）。
    chatProtocolTesting.ingest(event(1))
    expect(seen).toEqual([1, 1])
  })

  it('drops the sync-time queue instead of buffering it unbounded', async () => {
    const seen: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item.seq)
    })
    chatProtocolTesting.ingest(event(1))

    // sync 在飞的时候 live 事件不走 pending，改道进 liveDuringSync——那道队列
    // 也得有上限，否则一次快速回答就能把内存撑起来。
    let releaseSync: (value: unknown) => void = () => {}
    invokeMock.mockReturnValueOnce(
      new Promise((resolve) => {
        releaseSync = resolve
      }),
    )
    const inFlight = syncChatProtocol('conversation')
    for (let seq = 2; seq < 700; seq += 1) chatProtocolTesting.ingest(event(seq, 'text_delta'))
    releaseSync({
      protocolVersion: 1,
      conversationRevision: 0,
      missingRunIds: [],
      runs: [],
    })
    await inFlight
    await flushSync()

    // 队列被丢掉：那 698 帧一个都没派发出来，只有最初那条 seq=1。
    expect(seen).toEqual([1])
    // run 状态也一并丢掉，序列从头开始能重新收下（等 sync 回快照）。
    chatProtocolTesting.ingest(event(1))
    expect(seen).toEqual([1, 1])
  })

  it('rejects regressed conversation revisions', () => {
    const revisions: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'conversation') revisions.push(item.revision)
    })
    const conversationEvent = (revision: number) => ({
      protocolVersion: 1 as const,
      scope: 'conversation' as const,
      conversationId: 'conversation',
      revision,
      type: 'plan_updated' as const,
      planState: { mode: 'act' as const, status: 'empty' as const, plan: null, updatedAt: revision },
    })
    chatProtocolTesting.ingest(conversationEvent(2))
    chatProtocolTesting.ingest(conversationEvent(1))
    expect(revisions).toEqual([2])
  })

  it('uses terminal conversationRevision as a monotonic watermark', () => {
    const revisions: number[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'conversation') revisions.push(item.revision)
    })
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'run_completed'))
    chatProtocolTesting.ingest({
      protocolVersion: 1,
      scope: 'conversation',
      conversationId: 'conversation',
      revision: 1,
      type: 'plan_updated',
      planState: { mode: 'act', status: 'empty', plan: null, updatedAt: 1 },
    })
    expect(revisions).toEqual([])
  })

  it('delivers a subagent activity refresh that arrives behind a newer revision', () => {
    const seen: string[] = []
    chatProtocolTesting.subscribe(item => seen.push(item.type))
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest(event(2, 'run_completed'))
    chatProtocolTesting.ingest({
      protocolVersion: 1,
      scope: 'conversation',
      conversationId: 'conversation',
      revision: 1,
      type: 'subagent_activity_added',
    })
    expect(seen).toEqual(['run_started', 'run_completed', 'subagent_activity_added'])
  })

  it('delivers a later background title update but rejects an older one', () => {
    const titles: string[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'conversation' && item.type === 'title_updated') titles.push(item.title)
    })
    const titleEvent = (revision: number, title: string) => ({
      protocolVersion: 1 as const,
      scope: 'conversation' as const,
      conversationId: 'conversation',
      revision,
      type: 'title_updated' as const,
      title,
    })
    chatProtocolTesting.ingest(titleEvent(3, 'Summary'))
    chatProtocolTesting.ingest(titleEvent(2, 'Old summary'))
    expect(titles).toEqual(['Summary'])
  })

  it('rejects a replay whose declared range is not continuous', () => {
    chatProtocolTesting.ingest(event(1))
    expect(chatProtocolTesting.isContinuousReplay('conversation', {
      kind: 'events',
      runId: 'run',
      fromSeq: 2,
      throughSeq: 3,
      events: [event(3, 'text_delta')],
    })).toBe(false)
  })

  it('rejects semantically invalid snapshot event slots', () => {
    const invalid = snapshot({
      status: 'completed',
      terminal: {
        type: 'text_delta', delta: 'not terminal', segment: null,
      } as unknown as ChatRunSnapshot['terminal'],
    })
    expect(chatProtocolTesting.validateSync({
      protocolVersion: 1,
      conversationRevision: 1,
      missingRunIds: [],
      runs: [{ kind: 'snapshot', snapshot: invalid }],
    })).toBe(false)
    expect(chatProtocolTesting.isSemanticallyValidSnapshot('conversation', invalid)).toBe(false)
  })

  it('rejects invalid fan-out recovery indexes', () => {
    const invalid = snapshot({
      recovery: {
        groupId: 'group',
        groupSize: 2,
        armIndex: 2,
        providerId: 'provider',
        model: 'model',
      },
    })
    expect(chatProtocolTesting.isSemanticallyValidSnapshot('conversation', invalid)).toBe(false)
  })

  it('rejects unknown fields and protocol versions at the schema boundary', () => {
    expect(chatProtocolTesting.validate(event(1))).toBe(true)
    expect(chatProtocolTesting.validate({ ...event(1), extra: true })).toBe(false)
    expect(chatProtocolTesting.validate({ ...event(1), protocolVersion: 2 })).toBe(false)
    expect(chatProtocolTesting.validate({
      ...event(1),
      type: 'todo_updated',
      todoState: { items: [], updatedAt: 1, extra: true },
    })).toBe(false)
  })

  it('restores the complete segment timeline from a run snapshot', () => {
    const seen: ChatRunEventEnvelope[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run') seen.push(item)
    })

    chatProtocolTesting.applySnapshot(snapshot({
      reasoning: 'thinking',
      content: 'answer',
      segments: [
        {
          id: 'text', kind: 'text', phase: 'synthesis', order: 3,
          stepNumber: 1, round: 1, text: 'answer', toolCallId: null,
        },
        {
          id: 'reasoning', kind: 'reasoning', phase: 'tool_loop', order: 1,
          stepNumber: 1, round: 1, text: 'thinking', toolCallId: null,
        },
        {
          id: 'tool', kind: 'tool', phase: 'tool_loop', order: 2,
          stepNumber: 1, round: 1, text: null, toolCallId: 'call-1',
        },
      ],
    }))

    expect(seen.map((item) => item.type)).toEqual([
      'run_started', 'reasoning_delta', 'text_delta', 'text_delta',
    ])
    expect(seen.slice(1).map((item) => (
      item.type === 'text_delta' || item.type === 'reasoning_delta'
        ? item.segment?.id
        : null
    ))).toEqual(['reasoning', 'tool', 'text'])
  })

  it('restores mixed CLI chunks without dropping unsegmented prefixes or repeating segment text', () => {
    const seen: ChatRunEventEnvelope[] = []
    chatProtocolTesting.subscribe((event) => { if (event.scope === 'run') seen.push(event) })
    chatProtocolTesting.applySnapshot(snapshot({
      content: '开头—正文—结尾', reasoning: '先分析，再检查',
      segments: [
        { id: 'r', kind: 'reasoning', phase: 'tool_loop', order: 1, stepNumber: 1, round: 1, text: '检查', toolCallId: null },
        { id: 't', kind: 'text', phase: 'synthesis', order: 2, stepNumber: 1, round: 1, text: '正文', toolCallId: null },
      ],
    }))
    const text = seen.filter(event => event.type === 'text_delta')
    const reasoning = seen.filter(event => event.type === 'reasoning_delta')
    expect(text.map(event => event.delta).join('')).toBe('开头—正文—结尾')
    expect(reasoning.map(event => event.delta).join('')).toBe('先分析，再检查')
    expect(text[0].segment?.text).toBe('正文')
    expect(reasoning[0].segment?.text).toBe('检查')
  })

  it('restores retry and CLI connection progress when returning to a running conversation', () => {
    const seen: ChatRunEventEnvelope[] = []
    chatProtocolTesting.subscribe((item) => { if (item.scope === 'run') seen.push(item) })
    const retry = { attempt: 2, maxRetries: 10, retryAtMs: 8000, reason: 'Server overloaded' }
    chatProtocolTesting.applySnapshot(snapshot({ statusNote: 'retry 2/10', retryStatus: retry, cliConnectingAgent: 'Codex CLI' }))
    expect(seen.slice(1)).toMatchObject([
      { type: 'status_note_updated', note: 'retry 2/10', retry },
      { type: 'cli_connection_updated', agent: 'Codex CLI' },
    ])
  })

  it('marks snapshot events as restored deliveries', () => {
    const sources: string[] = []
    chatProtocolTesting.subscribe((_item, delivery) => sources.push(delivery.source))

    chatProtocolTesting.applySnapshot(snapshot({ content: 'restored' }))

    expect(sources).toEqual(['snapshot', 'snapshot'])
  })

  it('preserves the exact terminal event from a snapshot', () => {
    const errors: string[] = []
    chatProtocolTesting.subscribe((item) => {
      if (item.scope === 'run' && item.type === 'run_failed') errors.push(item.error)
    })
    chatProtocolTesting.applySnapshot(snapshot({
      status: 'failed',
      terminal: {
        type: 'run_failed',
        error: 'provider disconnected',
        full: 'partial',
        conversationRevision: 4,
      },
    }))
    expect(errors).toEqual(['provider disconnected'])
  })

  it('validates the complete sync result and rejects extra fields', () => {
    const valid = {
      protocolVersion: 1,
      conversationRevision: 3,
      missingRunIds: [],
      runs: [],
    }
    expect(chatProtocolTesting.validateSync(valid)).toBe(true)
    expect(chatProtocolTesting.validateSync({ ...valid, extra: true })).toBe(false)
    expect(chatProtocolTesting.validateSync({ ...valid, protocolVersion: 2 })).toBe(false)
  })
})

describe('chat protocol sync', () => {
  const syncResult = (conversationRevision = 0) => ({
    protocolVersion: 1,
    conversationRevision,
    missingRunIds: [],
    runs: [],
  })
  const sentCursors = (call: number) => {
    const syncCalls = invokeMock.mock.calls.filter((item) => item[0] === 'chat_sync_state')
    return (syncCalls[call][1] as { request: { cursors: unknown } }).request.cursors
  }

  beforeEach(() => {
    chatProtocolTesting.reset()
    invokeMock.mockReset()
  })

  it('seeds the revision on first sight instead of demanding a resync', async () => {
    const issues: string[] = []
    subscribeChatProtocolIssues((issue) => issues.push(issue))

    invokeMock.mockResolvedValue(syncResult(7))
    await syncChatProtocol('conversation')
    expect(issues).toEqual([])

    invokeMock.mockResolvedValue(syncResult(8))
    await syncChatProtocol('conversation')
    expect(issues).toEqual(['resync_required'])
  })

  it('accepts an older backup revision when the retained source has been replaced', async () => {
    invokeMock.mockResolvedValue(syncResult(7))
    await syncChatProtocol('conversation')
    invokeMock.mockResolvedValue(syncResult(3))
    const result = await syncChatProtocol('conversation', { revision: 7, source: 'replaced' })
    expect(result?.conversationRevision).toBe(3)
    expect(result?.historyReplay).toBeUndefined()
    expect(knownChatConversationRevision('conversation')).toBe(3)
  })

  it('resumes one retained window and its live run while a concurrent event arrives', async () => {
    const seen: number[] = []
    chatProtocolTesting.subscribe(item => { if (item.scope === 'run') seen.push(item.seq) })
    chatProtocolTesting.ingest(event(1))
    const after = { revision: 1, source: 'old' }
    const historyReplay = { after, through: { revision: 2, source: 'new' }, patches: [
      { revision: 2, updatedAt: 10, events: [{ type: 'title_updated', title: 'Changed elsewhere' }] },
    ] }
    let release!: () => void
    invokeMock.mockImplementation(async (command, args) => {
      if (command !== 'chat_sync_state') return
      expect(args.request).toMatchObject({ after, cursors: [{ runId: 'run', lastSeq: 1 }] })
      await new Promise<void>(resolve => { release = resolve })
      return { ...syncResult(2), historyReplay, runs: [
        { kind: 'events', runId: 'run', fromSeq: 2, throughSeq: 2, events: [event(2, 'text_delta')] },
      ] }
    })
    const resumed = syncChatProtocol('conversation', after)
    const shared = syncChatProtocol('conversation', after)
    await vi.waitFor(() => expect(release).toBeTypeOf('function'))
    chatProtocolTesting.ingest(event(3, 'text_delta'))
    release()
    expect(await resumed).toEqual({ conversationRevision: 2, historyReplay })
    expect(await shared).toEqual(await resumed)
    expect(seen).toEqual([1, 2, 3])
    expect(invokeMock.mock.calls.filter(call => call[0] === 'chat_sync_state')).toHaveLength(1)
  })

  it('stops sending cursors once a run reaches a terminal state', async () => {
    invokeMock.mockResolvedValue(syncResult())
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest({ ...event(1), runId: 'live-run' } as ChatRunEventEnvelope)

    await syncChatProtocol('conversation')
    expect(sentCursors(0)).toEqual([
      { runId: 'run', lastSeq: 1 },
      { runId: 'live-run', lastSeq: 1 },
    ])

    chatProtocolTesting.ingest(event(2, 'run_completed'))
    await syncChatProtocol('conversation')
    expect(sentCursors(1)).toEqual([{ runId: 'live-run', lastSeq: 1 }])
  })

  it('subscribes with the configured conversation filter', async () => {
    chatProtocolTesting.resetNativeListener()
    configureChatProtocolFilter('conv_popout')
    invokeMock.mockResolvedValue(syncResult())
    await syncChatProtocol('conv_popout')
    expect(invokeMock).toHaveBeenCalledWith(
      'chat_protocol_subscribe',
      expect.objectContaining({ conversationId: 'conv_popout' }),
    )
  })

  it('resyncs only in-flight All runs that actually received a stream', () => {
    chatProtocolTesting.ingest(event(1))
    chatProtocolTesting.ingest({ ...event(1), runId: 'live-run', conversationId: 'other' } as ChatRunEventEnvelope)
    chatProtocolTesting.ingest({ ...event(2, 'text_delta'), runId: 'live-run', conversationId: 'other' } as ChatRunEventEnvelope)
    expect(chatProtocolTesting.conversationIdsToResync()).toEqual(['other'])
  })
})
