import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  peerHandoffApi,
  peerLinksApi,
  peerThreadRelayApi,
  type PeerThreadStreamEventPayload,
} from '../api/peerHandoffContracts'
import {
  ConnectionBlockedError,
  ConnectionDiagnosisPanel,
  ConnectionTransientError,
  getSharedEnvironmentRegistry,
  presentConnectionDiagnosis,
  resetSharedEnvironmentRegistryForTest,
  type ConnectionCatalogEntry,
} from '../environment-runtime/public/index'
import { ComposerEnvironmentPicker, ProjectEnvironmentBadge } from './MultiMachineEnvironmentBadge'
import { PeerThreadViewerDrawer } from './PeerThreadViewerDrawer'
import {
  closePeerThreadViewer,
  openPeerThreadViewer,
  parsePeerDelegatedThreadId,
} from './peerThreadViewerStore'
import { ConversationHandoffBanner, ThreadHandoffModal } from './ThreadHandoffModal'

describe('Multi-Device Diagnostics, Environment Load-Balance Picker, Peer SSE Drawer & Thread Handoff UI', () => {
  beforeEach(() => {
    resetSharedEnvironmentRegistryForTest()
    closePeerThreadViewer()
  })

  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
    closePeerThreadViewer()
    resetSharedEnvironmentRegistryForTest()
  })

  it('renders 4-Hop Connection Diagnostics with clock_skew alert and approval_pending short code', () => {
    const skewFailure = new ConnectionBlockedError({
      reason: 'authentication',
      detail: 'Clock skewed',
      hop: 'server',
      via: 'relay',
      failureCause: 'clock_skew',
      httpStatus: 401,
      traceId: 'trace-skew-99',
    })
    const skewDiag = presentConnectionDiagnosis({
      hostLabel: 'Mac Studio',
      state: {
        desired: true,
        network: 'online',
        phase: 'blocked',
        stage: null,
        attempt: 1,
        generation: 1,
        lastFailure: skewFailure,
        retryAt: null,
        activeRouteId: 'kivio-link',
        refusedRouteIds: [],
      },
      via: 'relay',
      zh: false,
    })!

    expect(skewDiag.isClockSkew).toBe(true)
    expect(skewDiag.hops.map((h) => `${h.hop}:${h.result}`)).toEqual([
      'device:ok',
      'relay:ok',
      'tunnel:ok',
      'server:failed',
    ])

    render(<ConnectionDiagnosisPanel hostLabel="Mac Studio" diagnosis={skewDiag} zh={false} />)
    expect(screen.getByRole('alert').textContent).toContain('Clock skew detected')
    expect(screen.getByText('This device')).toBeTruthy()
    expect(screen.getAllByText('Kivio Link').length).toBeGreaterThan(0)
    expect(screen.getByText('Mac Studio tunnel')).toBeTruthy()
    expect(screen.getByText('Kivio on Mac Studio')).toBeTruthy()

    cleanup()

    const approvalFailure = new ConnectionTransientError({
      reason: 'approval-pending',
      detail: 'Waiting for approval',
      hop: 'server',
      via: 'relay',
      failureCause: 'approval_pending',
      verificationCode: 'ABCD-2345',
    })
    const approvalDiag = presentConnectionDiagnosis({
      hostLabel: 'Mac Studio',
      state: {
        desired: true,
        network: 'online',
        phase: 'backoff',
        stage: null,
        attempt: 1,
        generation: 1,
        lastFailure: approvalFailure,
        retryAt: Date.now() + 4_000,
        activeRouteId: 'kivio-link',
        refusedRouteIds: [],
      },
      via: 'relay',
      zh: false,
    })!
    render(<ConnectionDiagnosisPanel hostLabel="Mac Studio" diagnosis={approvalDiag} zh={false} />)
    expect(screen.getByText('ABCD-2345')).toBeTruthy()
  })

  it('renders ProjectEnvironmentBadge and ComposerEnvironmentPicker with Auto balance mode', () => {
    const registry = getSharedEnvironmentRegistry()
    const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> }).entries
    const statesMap = (registry as unknown as { states: Map<string, unknown> }).states
    const resourcesMap = (registry as unknown as { resources: Map<string, unknown> }).resources
    const nowMs = Date.now()

    entriesMap.set('local', {
      target: {
        kind: 'PrimaryLocal',
        environmentId: 'local',
        label: 'MacBook Air',
        httpBaseUrl: 'http://127.0.0.1:8787',
        wsBaseUrl: 'ws://127.0.0.1:8787',
      },
      profile: null,
      enabled: true,
      alwaysOn: false,
    })
    entriesMap.set('env-workstation', {
      target: {
        kind: 'KivioLink',
        environmentId: 'env-workstation',
        label: 'Linux Workstation',
      },
      profile: null,
      enabled: true,
      alwaysOn: true,
    })
    statesMap.set('local', {
      phase: 'connected',
      desired: true,
      network: 'online',
      stage: null,
      attempt: 1,
      generation: 1,
      lastFailure: null,
      retryAt: null,
      activeRouteId: 'primary-local',
      refusedRouteIds: [],
    })
    statesMap.set('env-workstation', {
      phase: 'connected',
      desired: true,
      network: 'online',
      stage: null,
      attempt: 1,
      generation: 1,
      lastFailure: null,
      retryAt: null,
      activeRouteId: 'kivio-link',
      refusedRouteIds: [],
    })
    resourcesMap.set('local', {
      receivedAt: nowMs,
      snapshot: {
        cpuCount: 8,
        cpuUtilization: 0.4,
        totalMemoryBytes: 16e9,
        availableMemoryBytes: 8e9,
        sampledAt: nowMs,
      },
    })
    resourcesMap.set('env-workstation', {
      receivedAt: nowMs,
      snapshot: {
        cpuCount: 32,
        cpuUtilization: 0.1,
        totalMemoryBytes: 128e9,
        availableMemoryBytes: 96e9,
        sampledAt: nowMs,
      },
    })
    registry.setActiveEnvironment('local')

    const project = {
      id: 'proj-kivio',
      name: 'Kivio',
      root_path: '/workspace/kivio',
      environment_id: 'env-workstation',
      created_at: 1,
      updated_at: 1,
    }

    const onSelected = vi.fn()
    render(
      <div>
        <ProjectEnvironmentBadge project={project} />
        <ComposerEnvironmentPicker project={project} onEnvironmentSelected={onSelected} />
      </div>,
    )

    expect(screen.getByTestId('project-env-badge-proj-kivio').textContent).toContain(
      'Linux Workstation',
    )
    const trigger = screen.getByTestId('composer-environment-picker-trigger')
    fireEvent.click(trigger)

    const autoOption = screen.getByTestId('composer-env-option-auto')
    fireEvent.click(autoOption)

    // Always-on Linux Workstation wins Auto balance over MacBook Air laptop!
    expect(onSelected).toHaveBeenCalledWith('env-workstation', true)
    expect(registry.getSnapshot().activeEnvironmentId).toBe('env-workstation')
  })

  it('parses peer-delegated IDs, streams live SSE events in PeerThreadViewerDrawer, and 1-click connects to interact', async () => {
    expect(parsePeerDelegatedThreadId('peer:env-remote-1:thread-abc')).toEqual({
      environmentId: 'env-remote-1',
      threadId: 'thread-abc',
    })
    expect(parsePeerDelegatedThreadId('peer://env-remote-2/thread-xyz')).toEqual({
      environmentId: 'env-remote-2',
      threadId: 'thread-xyz',
    })

    const listeners: Array<(ev: PeerThreadStreamEventPayload) => void> = []
    vi.spyOn(peerThreadRelayApi, 'history').mockResolvedValue({
      threadId: 'thread-abc',
      messages: [
        {
          id: 'm-1',
          role: 'assistant',
          content: 'Initial peer summary from remote workstation',
          createdAt: 1_000,
        },
      ],
      hasMore: false,
      nextCursor: null,
    })
    vi.spyOn(peerThreadRelayApi, 'onStreamEvent').mockImplementation(async (listener) => {
      listeners.push(listener)
      return () => {}
    })
    vi.spyOn(peerThreadRelayApi, 'subscribe').mockResolvedValue({
      subscriptionId: 'sub-1',
      label: 'Remote Rig',
      snapshot: {
        threadId: 'thread-abc',
        title: 'Investigate Linux build',
        messages: [
          {
            id: 'm-1',
            role: 'assistant',
            content: 'Initial peer summary from remote workstation',
          },
        ],
      },
    })
    vi.spyOn(peerThreadRelayApi, 'unsubscribe').mockResolvedValue({ stopped: true })
    vi.spyOn(peerLinksApi, 'mintClientPairing').mockResolvedValue({
      type: 'credential',
      environmentId: 'env-remote-1',
      label: 'Remote Rig',
      urls: ['https://rig.tailnet.ts.net:8443'],
      credential: 'PAIR-DIRECT-5M',
      expiresAt: Date.now() + 300_000,
    })

    const registry = getSharedEnvironmentRegistry()
    const pairSpy = vi.spyOn(registry, 'pairDirectEnvironment').mockResolvedValue({
      target: {
        kind: 'Direct',
        environmentId: 'env-remote-1',
        label: 'Remote Rig',
        connectionId: 'c-direct',
      },
      profile: null,
      enabled: true,
    })

    const onConnected = vi.fn()
    openPeerThreadViewer({
      environmentId: 'env-remote-1',
      threadId: 'thread-abc',
      title: 'Investigate Linux build',
    })

    render(<PeerThreadViewerDrawer lang="en" onConnectedToInteract={onConnected} />)

    await waitFor(() => {
      expect(screen.getByText('Initial peer summary from remote workstation')).toBeTruthy()
    })

    // Emit live SSE delta, tool_update, and status_changed variants (including Rust peer_handoff/relay.rs shapes)
    for (const cb of listeners) {
      cb({
        subscriptionId: 'sub-1',
        environmentId: 'env-remote-1',
        threadId: 'thread-abc',
        item: {
          kind: 'delta',
          channel: 'answer',
          seq: 7,
          messageId: 'm-2',
          delta: 'Cargo workspace check passed!',
        },
      })
      cb({
        subscriptionId: 'sub-1',
        environmentId: 'env-remote-1',
        threadId: 'thread-abc',
        item: {
          kind: 'tool_update',
          seq: 8,
          tool: { id: 'tc-1', name: 'run_command', status: 'completed' },
        },
      })
      cb({
        subscriptionId: 'sub-1',
        environmentId: 'env-remote-1',
        threadId: 'thread-abc',
        item: {
          kind: 'status_changed',
          seq: 9,
          status: 'completed',
          response: 'All checks green',
        },
      })
    }

    await waitFor(() => {
      expect(screen.getByText('Cargo workspace check passed!')).toBeTruthy()
      expect(screen.getByText('run_command (completed)')).toBeTruthy()
      expect(screen.getByText('completed: All checks green')).toBeTruthy()
    })

    // Click 1-click "Connect to interact"
    fireEvent.click(screen.getByTestId('peer-thread-connect-interact-btn'))

    await waitFor(() => {
      expect(peerLinksApi.mintClientPairing).toHaveBeenCalledWith({
        environmentId: 'env-remote-1',
      })
      expect(pairSpy).toHaveBeenCalledWith({
        httpBaseUrl: 'https://rig.tailnet.ts.net:8443',
        pairingCode: 'PAIR-DIRECT-5M',
        expectedEnvironmentId: 'env-remote-1',
      })
      expect(onConnected).toHaveBeenCalledWith('env-remote-1', 'thread-abc')
    })
  })

  it('renders moved/fenced ConversationHandoffBanner and executes ThreadHandoffModal migration flow', async () => {
    const adoptSpy = vi.spyOn(peerHandoffApi, 'adopt').mockResolvedValue({
      adopted: true,
      threadId: 'conv-fenced',
    })
    const onAdopted = vi.fn()

    render(
      <ConversationHandoffBanner
        conversation={{
          id: 'conv-fenced',
          link_origin: {
            linkId: 'link-1',
            environmentId: 'env-laptop',
            label: 'MacBook Pro',
            access: 'full_access',
            fenced: true,
          },
        }}
        lang="en"
        onConversationAdopted={onAdopted}
      />,
    )

    expect(screen.getByTestId('conversation-fenced-banner')).toBeTruthy()
    fireEvent.click(screen.getByTestId('conversation-adopt-btn'))
    await waitFor(() => {
      expect(adoptSpy).toHaveBeenCalledWith('conv-fenced')
      expect(onAdopted).toHaveBeenCalledWith('conv-fenced')
    })

    cleanup()

    vi.spyOn(peerHandoffApi, 'options').mockResolvedValue({
      threadId: 'conv-1',
      canonicalRepoKey: 'github.com/eastforce/kivio',
      remoteUrl: 'https://github.com/EastForce/Kivio.git',
      canPackGit: true,
      options: [
        {
          environmentId: 'env-linux-box',
          label: 'Linux Build Box',
          status: 'reachable',
          access: 'full_access',
          eligible: true,
          projectId: null,
          projectSelectionRequired: false,
          projectChoices: [],
          canAutoClone: true,
        },
      ],
    })
    vi.spyOn(peerHandoffApi, 'onChanged').mockResolvedValue(() => {})
    const startSpy = vi.spyOn(peerHandoffApi, 'start').mockResolvedValue({
      state: 'departed',
      handoffId: 'ho-1',
      movedToEnvironmentId: 'env-linux-box',
      movedToLabel: 'Linux Build Box',
      movedToThreadId: 'conv-remote-1',
    })

    const onCompleted = vi.fn()
    render(
      <ThreadHandoffModal
        open={true}
        conversationId="conv-1"
        conversationTitle="Refactor multi-device sync"
        lang="en"
        onClose={() => {}}
        onHandoffCompleted={onCompleted}
      />,
    )

    await waitFor(() => {
      expect(screen.getByTestId('thread-handoff-submit-btn')).toBeTruthy()
    })

    fireEvent.click(screen.getByTestId('thread-handoff-submit-btn'))

    await waitFor(() => {
      expect(startSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          threadId: 'conv-1',
          environmentId: 'env-linux-box',
          autoClone: true,
          resumeOnArrival: true,
        }),
      )
      expect(onCompleted).toHaveBeenCalledTimes(1)
    })
  })
})
