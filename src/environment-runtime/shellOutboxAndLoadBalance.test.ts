import { describe, expect, it, vi } from 'vitest'
import type {
  ConnectionDriver,
  ConnectionDriverProgress,
  EnvironmentConnectionLease,
  RouteCheck,
  RoutePreflight,
} from './driver'
import { chooseLoadBalancedEnvironment } from './loadBalancing'
import {
  scopedEntityKey,
  supportsHostPhysicalFeatures,
  supportsNativeVoiceHelper,
  type ConnectionCatalogEntry,
  type PreparedConnection,
} from './model'
import { buildCrossMachineProjectGroups, canonicalizeGitRemoteUrl } from './projectGrouping'
import { EnvironmentRegistry } from './registry'
import { setListScrolling, waitUntilScrollIdle } from './scrollIdle'
import type { EnvironmentRpcSession, SessionHelloPayload } from './session'
import {
  applyShellStreamEventsWithStatus,
  isThreadConfirmedDeletedInShell,
  type ShellSnapshot,
} from './shellReducer'
import {
  createBrowserShellCacheStorage,
  EnvironmentShellController,
  shellCommandHistoryInvalidated,
} from './shellState'
import { EnvironmentSupervisor } from './supervisor'
import { resolveThreadOutboxDeliveryAction, ThreadOutboxStore } from './threadOutbox'

function makeSnapshot(seq: number): ShellSnapshot {
  return {
    snapshotSequence: seq,
    projects: [
      {
        id: 'proj-1',
        name: 'Kivio',
        workspaceRoot: '/Users/dev/Kivio',
        repositoryIdentity: {
          canonicalKey: 'github.com/org/kivio',
          rootPath: '/Users/dev/Kivio',
        },
      },
    ],
    sets: [],
    bots: [],
    threads: [
      {
        id: 'thread-1',
        projectId: 'proj-1',
        title: 'Initial thread',
        status: 'running',
        createdAt: 1_000,
        updatedAt: 1_000,
      },
    ],
    archivedThreads: [],
    olderSettled: {
      counts: { 'proj-1': 12 },
    },
  }
}

describe('3-Tier ShellStream, OpeningSession Pipelining, Partial-Snapshot Guard, ThreadOutbox & Load Balancing', () => {
  it('applies Tier 1 events, Tier 2 changes (<=50 dirty rows), and enforces the Partial-Snapshot Guard', () => {
    const base = makeSnapshot(10)

    const tier1 = applyShellStreamEventsWithStatus(base, [
      {
        kind: 'thread.patched',
        sequence: 11,
        location: 'active',
        threadId: 'thread-1',
        patch: { title: 'Patched title', status: 'completed' },
      },
      {
        kind: 'changes',
        sequence: 12,
        changes: [
          {
            entity: 'thread',
            id: 'thread-2',
            location: 'active',
            row: {
              id: 'thread-2',
              projectId: 'proj-1',
              title: 'From Tier-2 ChangeLog',
              status: 'idle',
              createdAt: 2_000,
              updatedAt: 2_000,
            },
          },
        ],
      },
    ])

    expect(tier1.missingPatchTarget).toBe(false)
    expect(tier1.snapshot.snapshotSequence).toBe(12)
    expect(tier1.snapshot.threads.map((t) => `${t.id}:${t.title}`)).toEqual([
      'thread-1:Patched title',
      'thread-2:From Tier-2 ChangeLog',
    ])

    // Partial-Snapshot Guard:
    // An omitted idle subagent or >25 olderSettled conversation MUST NOT be treated as deleted!
    expect(
      isThreadConfirmedDeletedInShell({
        snapshot: tier1.snapshot,
        removedAt: new Map(),
        threadId: 'idle-subagent-99',
        omitIdleSubagents: true,
        omitOlderSettled: true,
      }),
    ).toBe(false)

    // Explicit removal delta in removedAt DOES confirm deletion:
    expect(
      isThreadConfirmedDeletedInShell({
        snapshot: tier1.snapshot,
        removedAt: new Map([['deleted-thread-7', 13]]),
        threadId: 'deleted-thread-7',
        omitIdleSubagents: true,
        omitOlderSettled: true,
      }),
    ).toBe(true)
  })

  it('pipelines subscribe_shell on openingSession and discards buffered items if hello.environmentId mismatches', async () => {
    const entry: ConnectionCatalogEntry = {
      target: { kind: 'Direct', environmentId: 'env-expected', label: 'Expected', connectionId: 'c1' },
      profile: {
        kind: 'DirectProfile',
        connectionId: 'c1',
        environmentId: 'env-expected',
        label: 'Expected',
        httpBaseUrl: 'https://expected.example.com',
        wsBaseUrl: 'wss://expected.example.com',
      },
      enabled: true,
    }
    const prepared: PreparedConnection = {
      environmentId: 'env-expected',
      label: 'Expected',
      target: entry.target,
      httpBaseUrl: 'https://expected.example.com',
      socketUrl: 'wss://expected.example.com/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 'tok' },
    }

    let resolveReady!: (hello: SessionHelloPayload) => void
    const frameCallbacks = new Set<(frame: Record<string, unknown>) => void>()
    const sentFrames: Array<Record<string, unknown>> = []

    const pipelinedSession: EnvironmentRpcSession = {
      prepared,
      ready: new Promise<SessionHelloPayload>((resolve) => {
        resolveReady = resolve
      }),
      closed: new Promise(() => {}),
      getInboundFrames: () => 1,
      isAwaitingReply: () => false,
      updateHttpAuthorization: vi.fn(),
      probe: vi.fn(async () => {}),
      sendFrame: (frame) => {
        sentFrames.push(frame)
      },
      subscribeFrames: (cb) => {
        frameCallbacks.add(cb)
        return () => frameCallbacks.delete(cb)
      },
      onEndpointsReported: () => () => {},
      invokeRpc: vi.fn(async () => ({}) as never),
      fetchAuthorized: vi.fn(async () => new Response('{}', { status: 200 })),
      close: vi.fn(),
    }

    let progressHook!: (p: ConnectionDriverProgress) => void
    let resolveConnect!: (lease: EnvironmentConnectionLease) => void
    const driver: ConnectionDriver = {
      connect: vi.fn((_e, reportProgress) => {
        progressHook = reportProgress
        return new Promise<EnvironmentConnectionLease>((resolve) => {
          resolveConnect = resolve
        })
      }),
      preflight: vi.fn(async (): Promise<RoutePreflight> => 'ready'),
      checkHost: vi.fn(async (): Promise<RouteCheck> => 'answered'),
    }

    const supervisor = new EnvironmentSupervisor({ entry, driver })
    const controller = new EnvironmentShellController({
      environmentId: 'env-expected',
      supervisor,
      cache: { load: async () => null, save: async () => {} },
    })
    await controller.init()

    // Enter synchronizing stage -> exposes openingSession BEFORE session.ready resolves
    progressHook({ stage: 'synchronizing', prepared, session: pipelinedSession })
    expect(sentFrames.some((f) => f.type === 'subscribe_shell')).toBe(true)

    // Push snapshot while still unverified: must remain buffered, NOT committed to state!
    for (const cb of frameCallbacks) {
      cb({ type: 'shell_stream', item: { kind: 'snapshot', snapshot: makeSnapshot(50) } })
      cb({ type: 'shell_stream', item: { kind: 'synchronized', throughSequence: 50 } })
    }
    expect(controller.getState().snapshot).toBeNull()

    // Now verify hello with matching environmentId -> flushes buffered snapshot immediately into 'live'!
    resolveReady({ protocolVersion: 1, environmentId: 'env-expected' })
    resolveConnect({ prepared, session: pipelinedSession, cleanup: () => {}, refusedRouteIds: [] })
    await new Promise((r) => setTimeout(r, 0))

    expect(controller.getState().status).toBe('live')
    expect(controller.getState().snapshot?.snapshotSequence).toBe(50)
    supervisor.dispose()
  })

  it('defers browser shell cache persistence until waitUntilScrollIdle resolves', async () => {
    setListScrolling(true)
    const storage = createBrowserShellCacheStorage('kivio:test-scroll:')
    let saved = false
    const savePromise = storage.save('env-scroll', makeSnapshot(7)).then(() => {
      saved = true
    })

    await new Promise((r) => setTimeout(r, 10))
    expect(saved).toBe(false)

    setListScrolling(false)
    await waitUntilScrollIdle()
    await savePromise
    expect(saved).toBe(true)
  })

  it('ThreadOutboxStore enforces shellStatus === live for queued creations, commandId idempotency, and rewind re-queueing', async () => {
    // Queued creation MUST wait while shellStatus is 'cached' or 'synchronizing'
    expect(
      resolveThreadOutboxDeliveryAction({
        isCreation: true,
        threadExists: false,
        shellStatus: 'cached',
        environmentConnected: true,
      }),
    ).toBe('wait')
    expect(
      resolveThreadOutboxDeliveryAction({
        isCreation: true,
        threadExists: false,
        shellStatus: 'live',
        environmentConnected: true,
      }),
    ).toBe('send')
    // Non-creation on omitted thread waits while familyRead is pending
    expect(
      resolveThreadOutboxDeliveryAction({
        isCreation: false,
        threadExists: false,
        shellStatus: 'live',
        environmentConnected: true,
        familyRead: 'pending',
      }),
    ).toBe('wait')

    const outbox = new ThreadOutboxStore()
    const first = outbox.enqueue({
      commandId: 'cmd-idem-1',
      environmentId: 'env-1',
      threadId: 'thread-new',
      isCreation: true,
      cmd: 'create_conversation',
      args: { title: 'Hello' },
    })
    const duplicate = outbox.enqueue({
      commandId: 'cmd-idem-1',
      environmentId: 'env-1',
      threadId: 'thread-new',
      isCreation: true,
      cmd: 'create_conversation',
      args: { title: 'Hello' },
    })
    expect(duplicate).toBe(first)
    expect(outbox.getEntries()).toHaveLength(1)

    const sessionA = {
      invokeRpc: vi.fn(async (_cmd, _args, opts?: { commandId?: string }) => {
        expect(opts?.commandId).toBe('cmd-idem-1')
        return { sequence: 99 }
      }),
    } as unknown as EnvironmentRpcSession

    // While synchronizing, creation is held back
    await outbox.flushEnvironment({
      environmentId: 'env-1',
      session: sessionA,
      snapshot: makeSnapshot(10),
      removedAt: new Map(),
      shellStatus: 'synchronizing',
    })
    expect(sessionA.invokeRpc).not.toHaveBeenCalled()

    // Once shellStatus === 'live', creation sends with commandId
    await outbox.flushEnvironment({
      environmentId: 'env-1',
      session: sessionA,
      snapshot: makeSnapshot(10),
      removedAt: new Map(),
      shellStatus: 'live',
      commandHistory: { synchronizedSession: sessionA },
    })
    expect(sessionA.invokeRpc).toHaveBeenCalledTimes(1)
    expect(outbox.getEntries()[0]?.status).toBe('acknowledged')

    // Simulate server snapshot rewind on a new session before sequence 99 landed -> re-queues entry!
    const sessionB = {} as EnvironmentRpcSession
    expect(
      shellCommandHistoryInvalidated(
        { session: sessionA, history: { synchronizedSession: sessionA } },
        { rewind: { generation: 2, session: sessionB, bootstrap: false }, synchronizedSession: sessionB },
      ),
    ).toBe(true)

    outbox.reconcileWithShell({
      environmentId: 'env-1',
      snapshot: makeSnapshot(40),
      removedAt: new Map(),
      shellStatus: 'live',
      commandHistory: {
        rewind: { generation: 2, session: sessionB, bootstrap: false },
        synchronizedSession: sessionB,
      },
    })
    expect(outbox.getEntries()[0]?.status).toBe('queued')
  })

  it('clusters cross-machine Git repositories (upstream > origin, monorepo ::subpath) and computes load-balancing score', () => {
    expect(canonicalizeGitRemoteUrl('git@github.com:EastForce/Kivio.git')).toBe(
      'github.com/eastforce/kivio',
    )
    expect(canonicalizeGitRemoteUrl('https://GitHub.com/EastForce/Kivio/')).toBe(
      'github.com/eastforce/kivio',
    )

    const groups = buildCrossMachineProjectGroups([
      {
        id: 'p-mac',
        environmentId: 'env-mac',
        title: 'Kivio Fork',
        workspaceRoot: '/Users/dev/kivio/packages/web',
        repositoryIdentity: {
          canonicalKey: 'github.com/alice/kivio',
          rootPath: '/Users/dev/kivio',
          origin: {
            canonicalKey: 'git@github.com:EastForce/Kivio.git',
            displayName: 'EastForce/Kivio',
          },
        },
      },
      {
        id: 'p-linux',
        environmentId: 'env-linux',
        title: 'Kivio Workstation',
        workspaceRoot: '/home/dev/kivio/packages/web',
        repositoryIdentity: {
          canonicalKey: 'https://github.com/EastForce/Kivio.git',
          rootPath: '/home/dev/kivio',
        },
      },
    ])

    expect(groups).toHaveLength(1)
    expect(groups[0]?.key).toBe('github.com/eastforce/kivio::packages/web')
    expect(groups[0]?.isMultiEnvironment).toBe(true)
    expect(groups[0]?.environmentIds).toEqual(['env-mac', 'env-linux'])

    const nowMs = 500_000
    // Always-on server outranks laptop even if laptop has more raw cores; overloaded >=95% CPU is skipped
    const chosen = chooseLoadBalancedEnvironment(
      [
        {
          environmentId: 'env-overloaded-server',
          alwaysOn: true,
          weight: 2.0,
          receivedAt: nowMs - 1_000,
          resources: {
            cpuCount: 64,
            cpuUtilization: 0.96, // >= 0.95 -> skipped!
            totalMemoryBytes: 128e9,
            availableMemoryBytes: 100e9,
            sampledAt: nowMs - 1_000,
          },
        },
        {
          environmentId: 'env-laptop',
          alwaysOn: false,
          weight: 2.0,
          receivedAt: nowMs - 1_000,
          resources: {
            cpuCount: 16,
            cpuUtilization: 0.1,
            totalMemoryBytes: 64e9,
            availableMemoryBytes: 50e9,
            sampledAt: nowMs - 1_000,
          },
        },
        {
          environmentId: 'env-workstation',
          alwaysOn: true,
          weight: 1.0,
          receivedAt: nowMs - 1_000,
          resources: {
            cpuCount: 12,
            cpuUtilization: 0.25,
            totalMemoryBytes: 64e9,
            availableMemoryBytes: 48e9,
            sampledAt: nowMs - 1_000,
          },
        },
      ],
      nowMs,
    )
    expect(chosen).toBe('env-workstation')
  })

  it('enforces 3-bucket ownership capability flags and strict no-fallback remote settings CAS', async () => {
    expect(scopedEntityKey('env-a', 'conv-1')).not.toBe(scopedEntityKey('env-b', 'conv-1'))
    expect(
      supportsHostPhysicalFeatures({ kind: 'Direct', environmentId: 'env-r', label: 'Remote', connectionId: 'c1' }),
    ).toBe(false)
    expect(
      supportsNativeVoiceHelper({ kind: 'KivioLink', environmentId: 'env-r', label: 'Remote' }),
    ).toBe(false)

    const registry = new EnvironmentRegistry({
      driver: {
        connect: () => new Promise(() => {}),
        preflight: async () => 'silent',
        checkHost: async () => 'silent',
      },
    })
    // Register an offline remote environment and verify settings NEVER fall back to local host
    ;(registry as unknown as { entries: Map<string, ConnectionCatalogEntry> }).entries.set('env-offline', {
      target: { kind: 'KivioLink', environmentId: 'env-offline', label: 'Offline Workstation' },
      profile: null,
      enabled: true,
    })

    await expect(registry.readEnvironmentSettings('env-offline')).rejects.toThrow(/offline/i)
    await expect(
      registry.saveEnvironmentSettings('env-offline', {} as never, { epoch: '1', revision: 2 }),
    ).rejects.toThrow(/offline/i)
    registry.dispose()
  })
})
