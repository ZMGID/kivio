import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  desktopPreviewTunnelApi,
  hostKivioLinkApi,
  kivioLinkCloudApi,
  normalizeKivioLinkHostSnapshot,
} from '../../api/environmentContracts'
import { api } from '../../api/tauri'
import {
  getSharedEnvironmentRegistry,
  resetSharedEnvironmentRegistryForTest,
  type ConnectionCatalogEntry,
  type EnvironmentSupervisor,
} from '../../environment-runtime/public/index'
import { KivioLinkEnvironmentsSection } from './KivioLinkEnvironmentsSection'

describe('KivioLinkEnvironmentsSection UI', () => {
  beforeEach(() => {
    localStorage.clear()
    resetSharedEnvironmentRegistryForTest()
  })

  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
    resetSharedEnvironmentRegistryForTest()
    localStorage.clear()
  })

  it('signs into Kivio Link via Google OAuth Device Flow, auto-adopts account environments, and supports 1-click Pair directly & route controls', async () => {
    vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({
      ok: true,
      passwordAuthEnabled: false,
      oauthProviders: [
        { id: 'google', enabled: true },
        { id: 'github', enabled: true },
      ],
    })
    const startDeviceSpy = vi.spyOn(kivioLinkCloudApi, 'startDeviceAuth').mockResolvedValue({
      deviceCode: 'dc-live-1',
      userCode: 'K7M9-P4Q2',
      verificationUri: 'https://api.eastforceglobal.com/kivio-link/device',
      verificationUriComplete:
        'https://api.eastforceglobal.com/kivio-link/device?user_code=K7M9-P4Q2',
      expiresIn: 600,
      interval: 0,
    })

    let pollCount = 0
    let allowApproval = false
    const pollSpy = vi.spyOn(kivioLinkCloudApi, 'pollDeviceToken').mockImplementation(async () => {
      pollCount += 1
      if (!allowApproval || pollCount < 2) {
        return { status: 'pending' }
      }
      return {
        status: 'approved',
        accessToken: 'cloud-tok-123',
        tokenType: 'Bearer',
        expiresIn: 86_400,
      }
    })
    const meSpy = vi.spyOn(kivioLinkCloudApi, 'me').mockResolvedValue({
      id: 'u-1',
      email: 'dev@eastforce.io',
      displayName: 'Dev',
      emailVerified: true,
    })
    vi.spyOn(kivioLinkCloudApi, 'listEnvironments').mockResolvedValue([
      {
        environmentId: 'env-cloud-rig',
        label: 'Cloud Linux Rig',
        status: 'online',
        descriptor: {
          environmentId: 'env-cloud-rig',
          label: 'Cloud Linux Rig',
          serverVersion: '4.1.0',
          protocolVersion: 1,
          platform: { os: 'linux', arch: 'x86_64' },
          alwaysOn: true,
          capabilities: {},
        },
      },
    ])
    vi.spyOn(kivioLinkCloudApi, 'listHostRequests').mockResolvedValue([])

    const openWindowSpy = vi.spyOn(window, 'open').mockImplementation(() => null)
    const writeTextMock = vi.fn(async () => {})
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: writeTextMock },
    })

    const registry = getSharedEnvironmentRegistry()
    const setSessionSpy = vi.spyOn(registry, 'setCloudSession')
    const pairDirectlySpy = vi
      .spyOn(registry, 'pairLearnedRouteDirectly')
      .mockResolvedValue({
        target: {
          kind: 'KivioLink',
          environmentId: 'env-cloud-rig',
          label: 'Cloud Linux Rig',
        },
        profile: null,
        enabled: true,
      })

    render(<KivioLinkEnvironmentsSection lang="en" />)

    // Email & password inputs are completely gone
    expect(screen.queryByPlaceholderText(/email/i)).toBeNull()
    expect(screen.queryByPlaceholderText(/password/i)).toBeNull()

    const googleBtn = screen.getByRole('button', { name: /continue with google/i })
    expect(screen.getByRole('button', { name: /continue with github/i })).toBeTruthy()
    fireEvent.click(googleBtn)

    const expectedGoogleUrl =
      'https://api.eastforceglobal.com/kivio-link/api/v1/auth/google/start?user_code=K7M9-P4Q2'

    await waitFor(() => {
      expect(startDeviceSpy).toHaveBeenCalledWith({
        relayUrl: 'https://api.eastforceglobal.com/kivio-link',
        clientId: 'kivio-desktop',
        scope: 'environments:all',
      })
      expect(openWindowSpy).toHaveBeenCalledWith(
        expectedGoogleUrl,
        '_blank',
        'noopener,noreferrer',
      )
      expect(screen.getByText('K7M9-P4Q2')).toBeTruthy()
    })

    // Test Reopen browser & Copy link buttons while authorization is pending
    fireEvent.click(screen.getByRole('button', { name: /reopen browser/i }))
    expect(openWindowSpy).toHaveBeenCalledTimes(2)

    fireEvent.click(screen.getByRole('button', { name: /copy link/i }))
    await waitFor(() => {
      expect(writeTextMock).toHaveBeenCalledWith(expectedGoogleUrl)
    })

    allowApproval = true

    await waitFor(() => {
      expect(pollSpy).toHaveBeenCalled()
      expect(meSpy).toHaveBeenCalledWith(
        {
          relayUrl: 'https://api.eastforceglobal.com/kivio-link',
          accessToken: 'cloud-tok-123',
        },
        expect.any(AbortSignal),
      )
      expect(setSessionSpy).toHaveBeenCalledTimes(1)
      expect(screen.getByText('Cloud Linux Rig')).toBeTruthy()
    })

    // Add a learned relay route to verify the "Pair directly" action renders and fires
    const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> })
      .entries
    const existing = entriesMap.get('env-cloud-rig')!
    entriesMap.set('env-cloud-rig', {
      ...existing,
      alternateRoutes: [
        {
          target: {
            kind: 'Direct',
            environmentId: 'env-cloud-rig',
            label: 'Cloud Linux Rig',
            connectionId: 'learned:env-cloud-rig:http://192.168.1.90:8787',
          },
          profile: {
            kind: 'DirectProfile',
            connectionId: 'learned:env-cloud-rig:http://192.168.1.90:8787',
            environmentId: 'env-cloud-rig',
            label: 'Cloud Linux Rig',
            httpBaseUrl: 'http://192.168.1.90:8787',
            wsBaseUrl: 'ws://192.168.1.90:8787',
            learned: true,
            authorization: 'kivio-link',
          },
        },
      ],
    })
    const statesMap = (registry as unknown as { states: Map<string, unknown> }).states
    statesMap.set('env-cloud-rig', {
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
    ;(registry as unknown as { notify: () => void }).notify()

    const pairDirectBtn = await screen.findByRole('button', { name: /pair directly/i })
    fireEvent.click(pairDirectBtn)

    await waitFor(() => {
      expect(pairDirectlySpy).toHaveBeenCalledWith(
        'env-cloud-rig',
        'learned:env-cloud-rig:http://192.168.1.90:8787',
      )
    })
  })

  it('reflects provider availability from GET /api/v1/status and uses api.openExternal + Cancel on Desktop', async () => {
    const winRecord = window as unknown as Record<string, unknown>
    winRecord.__TAURI_INTERNALS__ = {}
    try {
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockRejectedValue(new Error('not started'))
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({
        ok: true,
        oauthProviders: [
          { id: 'google', enabled: false },
          { id: 'github', enabled: true },
        ],
      })
      vi.spyOn(kivioLinkCloudApi, 'startDeviceAuth').mockResolvedValue({
        deviceCode: 'dc-gh-9',
        userCode: 'GH22-XY88',
        verificationUri: 'https://api.eastforceglobal.com/kivio-link/device',
        verificationUriComplete:
          'https://api.eastforceglobal.com/kivio-link/device?user_code=GH22-XY88',
        expiresIn: 600,
        interval: 4,
      })
      vi.spyOn(kivioLinkCloudApi, 'pollDeviceToken').mockResolvedValue({ status: 'pending' })
      const openExternalSpy = vi.spyOn(api, 'openExternal').mockResolvedValue(undefined)

      render(<KivioLinkEnvironmentsSection lang="zh" />)

      const googleBtn = screen.getByRole('button', { name: '使用 Google 登录' }) as HTMLButtonElement
      const githubBtn = screen.getByRole('button', { name: '使用 GitHub 登录' }) as HTMLButtonElement

      await waitFor(() => {
        expect(googleBtn.disabled).toBe(true)
        expect(githubBtn.disabled).toBe(false)
        expect(screen.getByText(/暂未启用 Google 登录/)).toBeTruthy()
      })

      fireEvent.click(githubBtn)

      await waitFor(() => {
        expect(openExternalSpy).toHaveBeenCalledWith(
          'https://api.eastforceglobal.com/kivio-link/api/v1/auth/github/start?user_code=GH22-XY88',
        )
        expect(screen.getByText('GH22-XY88')).toBeTruthy()
      })

      fireEvent.click(screen.getByRole('button', { name: '取消' }))
      expect(screen.queryByText('GH22-XY88')).toBeNull()
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })

  it('renders flat Rust KivioLinkHostSnapshot on Desktop and passes previewWsUrl + dpopToken when opening a preview tunnel', async () => {
    const winRecord = window as unknown as Record<string, unknown>
    winRecord.__TAURI_INTERNALS__ = {}
    try {
      const flatSnap = normalizeKivioLinkHostSnapshot({
        environmentId: 'env-local-mac',
        hostKeyThumbprint: 'hk-1',
        enabled: true,
        linked: true,
        tunnelConnected: true,
        relayUrl: 'https://api.eastforceglobal.com/kivio-link',
        label: 'Local Mac',
        requireConnectDeviceApproval: true,
        pendingDeviceApprovals: [
          { thumbprint: 'tp-dev-1', verificationCode: 'C9D8-E7F6', label: 'iPad Pro' },
        ],
        approvedDevices: [],
      })
      vi.spyOn(kivioLinkCloudApi, 'status').mockResolvedValue({ ok: true })
      vi.spyOn(hostKivioLinkApi, 'snapshot').mockResolvedValue(flatSnap)
      vi.spyOn(hostKivioLinkApi, 'subscribeChanged').mockResolvedValue(() => {})
      const approveSpy = vi.spyOn(hostKivioLinkApi, 'approveDevice').mockResolvedValue({
        ...flatSnap,
        pendingDevices: [],
        approvedDevices: [
          {
            proofKeyThumbprint: 'tp-dev-1',
            verificationCode: 'C9D8-E7F6',
            label: 'iPad Pro',
            approvedAt: Date.now(),
          },
        ],
      })
      vi.spyOn(desktopPreviewTunnelApi, 'list').mockResolvedValue([])
      const openTunnelSpy = vi.spyOn(desktopPreviewTunnelApi, 'open').mockResolvedValue({
        tunnelId: 'tun-99',
        environmentId: 'env-remote-ws',
        remotePort: 3000,
        localPort: 10888,
        localSocksAddr: '127.0.0.1:10888',
        activeConnections: 0,
        createdAt: Date.now(),
      })

      const registry = getSharedEnvironmentRegistry()
      const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> })
        .entries
      entriesMap.set('env-remote-ws', {
        target: {
          kind: 'KivioLink',
          environmentId: 'env-remote-ws',
          label: 'Remote Workstation',
        },
        profile: null,
        enabled: true,
      })
      vi.spyOn(registry, 'getSupervisor').mockReturnValue({
        getPrepared: () => ({
          environmentId: 'env-remote-ws',
          label: 'Remote Workstation',
          target: {
            kind: 'KivioLink',
            environmentId: 'env-remote-ws',
            label: 'Remote Workstation',
          },
          httpBaseUrl: 'https://api.eastforceglobal.com/kivio-link/t/env-remote-ws/',
          socketUrl: 'wss://api.eastforceglobal.com/kivio-link/t/env-remote-ws/ws/v1',
          httpAuthorization: {
            kind: 'Dpop',
            accessToken: 'dpop-session-tok-77',
            expiresAtEpochMs: Date.now() + 3600_000,
          },
        }),
      } as unknown as EnvironmentSupervisor)
      ;(registry as unknown as { notify: () => void }).notify()

      render(<KivioLinkEnvironmentsSection lang="en" />)

      await waitFor(() => {
        expect(screen.getByText('C9D8-E7F6')).toBeTruthy()
      })

      const approveBtns = screen.getAllByRole('button', { name: /^approve$/i })
      fireEvent.click(approveBtns[0]!)
      await waitFor(() => {
        expect(approveSpy).toHaveBeenCalledWith('tp-dev-1')
      })

      const openTunnelBtn = screen.getByRole('button', { name: /open preview tunnel/i })
      fireEvent.click(openTunnelBtn)

      await waitFor(() => {
        expect(openTunnelSpy).toHaveBeenCalledWith({
          environmentId: 'env-remote-ws',
          remotePort: 3000,
          previewWsUrl:
            'wss://api.eastforceglobal.com/kivio-link/t/env-remote-ws/api/v1/preview/tunnel',
          dpopToken: 'dpop-session-tok-77',
        })
      })
    } finally {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
    }
  })
})
