// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  buildKivioLinkOAuthStartUrl,
  kivioLinkCloudApi,
  KivioLinkHttpError,
} from '../api/environmentContracts'
import {
  createMemoryCredentialVault,
  EnvironmentAuthorizationService,
  OAUTH_DPOP_RENEWAL_GRANT,
  OAUTH_TOKEN_EXCHANGE_GRANT,
} from './authorization'
import { EnvironmentRegistry } from './registry'
import { getServerClockOffset, resetServerClocksForTest } from './clock'
import {
  computeDpopJwkThumbprint,
  connectDeviceVerificationCode,
  consumeWindowPairingFragment,
  createDpopProof,
  loadOrCreateDpopProofKey,
  normalizeDpopHtu,
  parsePairingInput,
  resetDpopKeyCacheForTest,
} from './dpop'
import { ConnectionBlockedError, ConnectionTransientError } from './model'

function decodeJwtPart(segment: string): Record<string, unknown> {
  const padded = segment.replace(/-/g, '+').replace(/_/g, '/')
  const json = atob(padded + '='.repeat((4 - (padded.length % 4)) % 4))
  return JSON.parse(json) as Record<string, unknown>
}

describe('ES256 DPoP Crypto, Pairing Fragment Wipe & Authorization Service', () => {
  beforeEach(() => {
    resetDpopKeyCacheForTest()
    resetServerClocksForTest()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('generates P-256 DPoP keypair, RFC 7638 thumbprint, XXXX-XXXX code, and preserves sub-path htu', async () => {
    const key = await loadOrCreateDpopProofKey()
    expect(key.publicJwk.kty).toBe('EC')
    expect(key.publicJwk.crv).toBe('P-256')
    expect(key.thumbprint).toBe(await computeDpopJwkThumbprint(key.publicJwk))
    expect(key.verificationCode).toMatch(/^[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{4}-[23456789ABCDEFGHJKLMNPQRSTUVWXYZ]{4}$/)
    expect(connectDeviceVerificationCode(key.thumbprint)).toBe(key.verificationCode)

    const subPathUrl = 'https://api.eastforceglobal.com/kivio-link/t/env-workstation/oauth/token?foo=1#frag'
    expect(normalizeDpopHtu(subPathUrl)).toBe(
      'https://api.eastforceglobal.com/kivio-link/t/env-workstation/oauth/token',
    )

    const proof = await createDpopProof({
      method: 'post',
      url: subPathUrl,
      accessToken: 'tok_live_123',
      key,
      nowMs: 1_700_000_000_000,
    })
    const [headerSeg, payloadSeg, sigSeg] = proof.split('.')
    expect(sigSeg?.length).toBeGreaterThan(20)

    const header = decodeJwtPart(headerSeg!)
    const payload = decodeJwtPart(payloadSeg!)
    expect(header.typ).toBe('dpop+jwt')
    expect(header.alg).toBe('ES256')
    expect(header.jwk).toEqual(key.publicJwk)
    expect(payload.htm).toBe('POST')
    expect(payload.htu).toBe(
      'https://api.eastforceglobal.com/kivio-link/t/env-workstation/oauth/token',
    )
    expect(payload.iat).toBe(1_700_000_000)
    expect(typeof payload.ath).toBe('string')
    expect(typeof payload.jti).toBe('string')
  })

  it('parses #pair= pairing links and immediately wipes window.location.hash via history.replaceState', () => {
    const parsedFull = parsePairingInput(
      'https://studio.local:8443/?label=Studio%20Mac#pair=KIVIO_PAIR_SECRET_99',
    )
    expect(parsedFull).toEqual({
      secret: 'KIVIO_PAIR_SECRET_99',
      hostUrl: 'https://studio.local:8443/',
      label: 'Studio Mac',
    })

    const replaceSpy = vi.spyOn(window.history, 'replaceState')
    window.history.replaceState(null, '', '/?host=https%3A%2F%2F10.0.0.8%3A9443#pair=SECRET_ONE_TIME')
    replaceSpy.mockClear()

    const consumed = consumeWindowPairingFragment()
    expect(consumed?.secret).toBe('SECRET_ONE_TIME')
    expect(consumed?.hostUrl).toBe('https://10.0.0.8:9443')
    expect(replaceSpy).toHaveBeenCalledTimes(1)
    expect(String(replaceSpy.mock.calls[0]?.[2] ?? '')).not.toContain('SECRET_ONE_TIME')
  })

  it('exchanges direct pairing code and renews DPoP token in-place within 60s pre-expiry window', async () => {
    let nowMs = 1_700_000_000_000
    const vault = createMemoryCredentialVault()
    const seenGrants: string[] = []

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input)
      if (url.endsWith('/api/v1/descriptor')) {
        return new Response(
          JSON.stringify({
            environmentId: 'env-mac-studio',
            label: 'Mac Studio',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            platform: { os: 'macos', arch: 'aarch64' },
            capabilities: { wsAckWindow: 16 },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/oauth/token')) {
        const body = JSON.parse(String(init?.body ?? '{}')) as { grant_type: string }
        seenGrants.push(body.grant_type)
        const token =
          body.grant_type === OAUTH_DPOP_RENEWAL_GRANT ? 'dpop_renewed_tok' : 'dpop_initial_tok'
        return new Response(
          JSON.stringify({
            access_token: token,
            token_type: 'DPoP',
            expires_in: 300,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      throw new Error(`Unexpected URL: ${url}`)
    }) as unknown as typeof fetch

    const auth = new EnvironmentAuthorizationService({
      vault,
      fetchImpl: fetchMock,
      now: () => nowMs,
      clientLabel: 'Test iPad',
      clientDeviceType: 'tablet',
    })

    const exchanged = await auth.exchangeDirectPairingCode({
      httpBaseUrl: 'https://studio.tailnet.ts.net:8443',
      pairingCode: 'PAIR-1234',
      expectedEnvironmentId: 'env-mac-studio',
    })
    expect(exchanged.credential.accessToken).toBe('dpop_initial_tok')
    expect(seenGrants).toEqual([OAUTH_TOKEN_EXCHANGE_GRANT])

    await vault.putDirect('conn-1', exchanged.credential)

    // 120s remaining (> 60s skew): reuses existing token without network call
    nowMs += 180_000
    const reused = await auth.ensureFreshDirectDpopToken(
      { connectionId: 'conn-1', httpBaseUrl: 'https://studio.tailnet.ts.net:8443' },
      'env-mac-studio',
    )
    expect(reused.accessToken).toBe('dpop_initial_tok')
    expect(seenGrants).toHaveLength(1)

    // 45s remaining (< 60s skew): triggers in-place DPoP renewal grant
    nowMs += 75_000
    const renewed = await auth.ensureFreshDirectDpopToken(
      { connectionId: 'conn-1', httpBaseUrl: 'https://studio.tailnet.ts.net:8443' },
      'env-mac-studio',
    )
    expect(renewed.accessToken).toBe('dpop_renewed_tok')
    expect(seenGrants).toEqual([OAUTH_TOKEN_EXCHANGE_GRANT, OAUTH_DPOP_RENEWAL_GRANT])
  })

  it('maps 403 approval_pending with short verification code and 401 clock_skew with server clock offset', async () => {
    const nowMs = 1_700_000_000_000
    const vault = createMemoryCredentialVault()
    const key = await loadOrCreateDpopProofKey()

    let mode: 'approval' | 'skew' = 'approval'
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      if (url.endsWith('/api/v1/descriptor')) {
        return new Response(
          JSON.stringify({
            environmentId: 'env-linux',
            label: 'Linux Rig',
            serverVersion: '4.1.0',
            protocolVersion: 1,
            platform: { os: 'linux', arch: 'x86_64' },
            capabilities: {},
          }),
          { status: 200 },
        )
      }
      if (mode === 'approval') {
        return new Response(
          JSON.stringify({
            error: 'approval_pending',
            traceId: 'tr-approve-1',
          }),
          { status: 403 },
        )
      }
      return new Response(
        JSON.stringify({
          error: 'invalid_dpop_proof',
          dpopFailureReason: 'clock_skew',
          serverTimeMs: nowMs + 420_000,
          traceId: 'tr-skew-1',
        }),
        { status: 401 },
      )
    }) as unknown as typeof fetch

    const auth = new EnvironmentAuthorizationService({
      vault,
      fetchImpl: fetchMock,
      now: () => nowMs,
    })

    await expect(
      auth.exchangeDirectPairingCode({
        httpBaseUrl: 'https://linux.example.com',
        pairingCode: 'PAIR-APPROVE',
      }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionTransientError',
      reason: 'approval-pending',
      verificationCode: key.verificationCode,
      failureCause: 'approval_pending',
    } satisfies Partial<ConnectionTransientError>)

    mode = 'skew'
    await expect(
      auth.exchangeDirectPairingCode({
        httpBaseUrl: 'https://linux.example.com',
        pairingCode: 'PAIR-SKEW',
      }),
    ).rejects.toMatchObject({
      _tag: 'ConnectionBlockedError',
      reason: 'authentication',
      failureCause: 'clock_skew',
    } satisfies Partial<ConnectionBlockedError>)

    expect(getServerClockOffset('env-linux')).toBe(420_000)
  })

  it('handles OAuth Device Flow status, startDeviceAuth, pollDeviceToken, and registry.setCloudSession', async () => {
    expect(
      buildKivioLinkOAuthStartUrl({
        relayUrl: 'https://api.eastforceglobal.com/kivio-link/',
        provider: 'google',
        userCode: 'ABCD-1234',
      }),
    ).toBe(
      'https://api.eastforceglobal.com/kivio-link/api/v1/auth/google/start?user_code=ABCD-1234',
    )

    let pollStep = 0
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = String(input)
      if (url.endsWith('/api/v1/status')) {
        return new Response(
          JSON.stringify({
            ok: true,
            passwordAuthEnabled: false,
            oauthProviders: [
              { id: 'google', enabled: true },
              { id: 'github', enabled: false },
            ],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/oauth/device')) {
        return new Response(
          JSON.stringify({
            device_code: 'dc-unit-1',
            user_code: 'ZXCV-9876',
            verification_uri: 'https://api.eastforceglobal.com/kivio-link/device',
            verification_uri_complete:
              'https://api.eastforceglobal.com/kivio-link/device?user_code=ZXCV-9876',
            expires_in: 600,
            interval: 4,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/oauth/token')) {
        pollStep += 1
        if (pollStep === 1) {
          return new Response(
            JSON.stringify({
              code: 'authorization_pending',
              error: 'authorization_pending',
              message: 'Waiting for user approval.',
            }),
            { status: 400, headers: { 'Content-Type': 'application/json' } },
          )
        }
        if (pollStep === 2) {
          return new Response(
            JSON.stringify({
              access_token: 'oauth-session-tok-1',
              token_type: 'Bearer',
              expires_in: 3600,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          )
        }
        return new Response(
          JSON.stringify({
            code: 'expired_token',
            error: 'expired_token',
            message: 'Device code expired.',
          }),
          { status: 400, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (url.endsWith('/api/v1/environments')) {
        return new Response(
          JSON.stringify([
            {
              environmentId: 'env-oauth-adopted',
              label: 'OAuth Adopted Host',
              status: 'online',
            },
          ]),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      throw new Error(`Unexpected fetch URL: ${url}`)
    })

    const status = await kivioLinkCloudApi.status('https://api.eastforceglobal.com/kivio-link')
    expect(status.passwordAuthEnabled).toBe(false)
    expect(status.oauthProviders).toEqual([
      { id: 'google', enabled: true },
      { id: 'github', enabled: false },
    ])

    const deviceGrant = await kivioLinkCloudApi.startDeviceAuth({
      relayUrl: 'https://api.eastforceglobal.com/kivio-link',
    })
    expect(deviceGrant.deviceCode).toBe('dc-unit-1')
    expect(deviceGrant.userCode).toBe('ZXCV-9876')

    const firstPoll = await kivioLinkCloudApi.pollDeviceToken({
      relayUrl: 'https://api.eastforceglobal.com/kivio-link',
      deviceCode: deviceGrant.deviceCode,
    })
    expect(firstPoll).toEqual({ status: 'pending' })

    const secondPoll = await kivioLinkCloudApi.pollDeviceToken({
      relayUrl: 'https://api.eastforceglobal.com/kivio-link',
      deviceCode: deviceGrant.deviceCode,
    })
    expect(secondPoll).toMatchObject({
      status: 'approved',
      accessToken: 'oauth-session-tok-1',
      expiresIn: 3600,
    })

    await expect(
      kivioLinkCloudApi.pollDeviceToken({
        relayUrl: 'https://api.eastforceglobal.com/kivio-link',
        deviceCode: deviceGrant.deviceCode,
      }),
    ).rejects.toBeInstanceOf(KivioLinkHttpError)

    const registry = new EnvironmentRegistry({ vault: createMemoryCredentialVault() })
    await registry.setCloudSession({
      user: { id: 'u-oauth-1', email: 'oauth@eastforce.io', displayName: 'OAuth User' },
      accessToken: 'oauth-session-tok-1',
      relayUrl: 'https://api.eastforceglobal.com/kivio-link',
      expiresAt: Date.now() + 3_600_000,
    })
    expect(registry.getCloudAccessToken()).toBe('oauth-session-tok-1')
    expect(
      registry.getSnapshot().entries.some((e) => e.target.environmentId === 'env-oauth-adopted'),
    ).toBe(true)
    registry.dispose()
  })
})
