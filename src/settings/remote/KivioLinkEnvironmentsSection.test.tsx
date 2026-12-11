import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { kivioLinkCloudApi } from '../../api/environmentContracts'
import {
  getSharedEnvironmentRegistry,
  resetSharedEnvironmentRegistryForTest,
  type ConnectionCatalogEntry,
} from '../../environment-runtime/public/index'
import { KivioLinkEnvironmentsSection } from './KivioLinkEnvironmentsSection'

describe('KivioLinkEnvironmentsSection UI', () => {
  beforeEach(() => {
    resetSharedEnvironmentRegistryForTest()
  })

  afterEach(() => {
    cleanup()
    vi.restoreAllMocks()
    resetSharedEnvironmentRegistryForTest()
  })

  it('signs into Kivio Link, auto-adopts account environments, and supports 1-click Pair directly & route controls', async () => {
    vi.spyOn(kivioLinkCloudApi, 'login').mockResolvedValue({
      user: { id: 'u-1', email: 'dev@eastforce.io', displayName: 'Dev' },
      accessToken: 'cloud-tok-123',
      expiresAt: Date.now() + 86_400_000,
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

    const registry = getSharedEnvironmentRegistry()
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

    const emailInputs = screen.getAllByPlaceholderText(/email/i)
    const passwordInputs = screen.getAllByPlaceholderText(/password/i)
    fireEvent.change(emailInputs[0]!, { target: { value: 'dev@eastforce.io' } })
    fireEvent.change(passwordInputs[0]!, { target: { value: 'correct-horse-battery' } })

    const signInBtn = screen.getByRole('button', { name: /sign in to kivio link/i })
    fireEvent.click(signInBtn)

    await waitFor(() => {
      expect(kivioLinkCloudApi.login).toHaveBeenCalledTimes(1)
      expect(screen.getByText('Cloud Linux Rig')).toBeTruthy()
    })

    // Add a learned relay route to verify the "Pair directly" action renders and fires
    const entriesMap = (registry as unknown as { entries: Map<string, ConnectionCatalogEntry> }).entries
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
})
