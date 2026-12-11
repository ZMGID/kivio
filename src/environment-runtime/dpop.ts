import {
  clientPrivateStoreRead,
  clientPrivateStoreWrite,
  safeIsTauriRuntime,
} from '../api/environmentContracts'

export interface DpopPublicJwk {
  readonly kty: 'EC'
  readonly crv: 'P-256'
  readonly x: string
  readonly y: string
}

export interface DpopProofKey {
  readonly publicJwk: DpopPublicJwk
  readonly thumbprint: string
  readonly verificationCode: string
  readonly sign: (signingInput: Uint8Array) => Promise<Uint8Array>
}

export const PAIRING_CODE_ALPHABET = '23456789ABCDEFGHJKLMNPQRSTUVWXYZ'
const BASE64URL_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_'

const DPOP_IDB_NAME = 'kivio:cloud-auth'
const DPOP_IDB_VERSION = 1
const DPOP_IDB_STORE = 'keys'
const DPOP_IDB_KEY_ID = 'relay-dpop-proof-key'

export function base64UrlEncode(bytes: Uint8Array): string {
  let binary = ''
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]!)
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
}

function utf8Bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text)
}

export async function sha256Base64Url(input: string | Uint8Array): Promise<string> {
  const data = typeof input === 'string' ? utf8Bytes(input) : input
  const copy = new Uint8Array(data.byteLength)
  copy.set(data)
  const digest = await crypto.subtle.digest('SHA-256', copy)
  return base64UrlEncode(new Uint8Array(digest))
}

/**
 * RFC 7638 JWK SHA-256 thumbprint over required EC members in lexicographic order.
 */
export async function computeDpopJwkThumbprint(jwk: DpopPublicJwk): Promise<string> {
  const canonical = JSON.stringify({
    crv: jwk.crv,
    kty: jwk.kty,
    x: jwk.x,
    y: jwk.y,
  })
  return sha256Base64Url(canonical)
}

/**
 * Derives an 8-character short verification code (`XXXX-XXXX`) from the DPoP JWK thumbprint.
 * Matches `kivio-link-proto` `connect_device_verification_code` byte-for-byte.
 */
export function connectDeviceVerificationCode(proofKeyThumbprint: string): string {
  let code = ''
  for (const ch of proofKeyThumbprint.slice(0, 8)) {
    const idx = Math.max(0, BASE64URL_ALPHABET.indexOf(ch))
    code += PAIRING_CODE_ALPHABET[idx % PAIRING_CODE_ALPHABET.length]!
  }
  return `${code.slice(0, 4)}-${code.slice(4)}`
}

export function normalizeDpopHtu(rawUrl: string): string | null {
  try {
    const parsed = new URL(rawUrl)
    parsed.hash = ''
    parsed.search = ''
    return parsed.toString()
  } catch {
    return null
  }
}

function randomUuidV4(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  const bytes = new Uint8Array(16)
  crypto.getRandomValues(bytes)
  bytes[6] = (bytes[6]! & 0x0f) | 0x40
  bytes[8] = (bytes[8]! & 0x3f) | 0x80
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

export async function createDpopProof(input: {
  readonly method: string
  readonly url: string
  readonly accessToken?: string
  readonly key: DpopProofKey
  readonly nowMs?: number
}): Promise<string> {
  const htu = normalizeDpopHtu(input.url)
  if (htu === null) {
    throw new Error(`Invalid DPoP target URL: ${input.url}`)
  }
  const headerSegment = base64UrlEncode(
    utf8Bytes(
      JSON.stringify({
        typ: 'dpop+jwt',
        alg: 'ES256',
        jwk: input.key.publicJwk,
      }),
    ),
  )
  const ath = input.accessToken ? await sha256Base64Url(input.accessToken) : undefined
  const payloadSegment = base64UrlEncode(
    utf8Bytes(
      JSON.stringify({
        htm: input.method.toUpperCase(),
        htu,
        jti: randomUuidV4(),
        iat: Math.floor((input.nowMs ?? Date.now()) / 1000),
        ...(ath ? { ath } : {}),
      }),
    ),
  )
  const signingInput = utf8Bytes(`${headerSegment}.${payloadSegment}`)
  const signature = await input.key.sign(signingInput)
  return `${headerSegment}.${payloadSegment}.${base64UrlEncode(signature)}`
}

interface StoredBrowserDpopRecord {
  readonly privateKey: CryptoKey
  readonly publicJwk: DpopPublicJwk
  readonly thumbprint: string
}

interface StoredDesktopDpopJwkRecord {
  readonly privateJwk: JsonWebKey
  readonly publicJwk: DpopPublicJwk
  readonly thumbprint: string
}

function isValidPublicJwk(value: unknown): value is DpopPublicJwk {
  if (typeof value !== 'object' || value === null) return false
  const rec = value as Record<string, unknown>
  return (
    rec.kty === 'EC' &&
    rec.crv === 'P-256' &&
    typeof rec.x === 'string' &&
    rec.x.length > 0 &&
    typeof rec.y === 'string' &&
    rec.y.length > 0
  )
}

function openDpopIndexedDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(DPOP_IDB_NAME, DPOP_IDB_VERSION)
    req.addEventListener('error', () => reject(req.error ?? new Error('IndexedDB open failed')))
    req.addEventListener('upgradeneeded', () => {
      if (!req.result.objectStoreNames.contains(DPOP_IDB_STORE)) {
        req.result.createObjectStore(DPOP_IDB_STORE)
      }
    })
    req.addEventListener('success', () => resolve(req.result))
  })
}

async function readIndexedDbDpopRecord(): Promise<StoredBrowserDpopRecord | null> {
  if (typeof indexedDB === 'undefined') return null
  let db: IDBDatabase | null = null
  try {
    db = await openDpopIndexedDb()
    const result = await new Promise<unknown>((resolve, reject) => {
      const tx = db!.transaction(DPOP_IDB_STORE, 'readonly')
      const req = tx.objectStore(DPOP_IDB_STORE).get(DPOP_IDB_KEY_ID)
      req.addEventListener('error', () => reject(req.error))
      req.addEventListener('success', () => resolve(req.result))
    })
    if (
      typeof result === 'object' &&
      result !== null &&
      'privateKey' in result &&
      'publicJwk' in result &&
      'thumbprint' in result
    ) {
      const rec = result as StoredBrowserDpopRecord
      if (isValidPublicJwk(rec.publicJwk) && typeof rec.thumbprint === 'string') {
        return rec
      }
    }
    return null
  } catch {
    return null
  } finally {
    db?.close()
  }
}

async function writeIndexedDbDpopRecord(record: StoredBrowserDpopRecord): Promise<void> {
  if (typeof indexedDB === 'undefined') return
  let db: IDBDatabase | null = null
  try {
    db = await openDpopIndexedDb()
    await new Promise<void>((resolve, reject) => {
      const tx = db!.transaction(DPOP_IDB_STORE, 'readwrite')
      tx.addEventListener('error', () => reject(tx.error))
      tx.addEventListener('complete', () => resolve())
      tx.objectStore(DPOP_IDB_STORE).put(record, DPOP_IDB_KEY_ID)
    })
  } catch {
    // Keep in-memory non-extractable key when IndexedDB is unavailable (e.g. private browsing / jsdom)
  } finally {
    db?.close()
  }
}

function makeProofKey(privateKey: CryptoKey, publicJwk: DpopPublicJwk, thumbprint: string): DpopProofKey {
  return {
    publicJwk,
    thumbprint,
    verificationCode: connectDeviceVerificationCode(thumbprint),
    sign: async (signingInput: Uint8Array) => {
      const copy = new Uint8Array(signingInput.byteLength)
      copy.set(signingInput)
      const sig = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, privateKey, copy)
      return new Uint8Array(sig)
    },
  }
}

async function generateFreshKeyMaterial(): Promise<{
  privateKeyNonExtractable: CryptoKey
  privateJwk: JsonWebKey
  publicJwk: DpopPublicJwk
  thumbprint: string
}> {
  const generated = (await crypto.subtle.generateKey(
    { name: 'ECDSA', namedCurve: 'P-256' },
    true,
    ['sign', 'verify'],
  )) as CryptoKeyPair
  const privateJwk = await crypto.subtle.exportKey('jwk', generated.privateKey)
  const exportedPub = await crypto.subtle.exportKey('jwk', generated.publicKey)
  if (!isValidPublicJwk({ kty: exportedPub.kty, crv: exportedPub.crv, x: exportedPub.x, y: exportedPub.y })) {
    throw new Error('Generated P-256 JWK is invalid')
  }
  const publicJwk: DpopPublicJwk = {
    kty: 'EC',
    crv: 'P-256',
    x: exportedPub.x!,
    y: exportedPub.y!,
  }
  const privateKeyNonExtractable = await crypto.subtle.importKey(
    'jwk',
    privateJwk,
    { name: 'ECDSA', namedCurve: 'P-256' },
    false,
    ['sign'],
  )
  const thumbprint = await computeDpopJwkThumbprint(publicJwk)
  return { privateKeyNonExtractable, privateJwk, publicJwk, thumbprint }
}

let cachedKeyPromise: Promise<DpopProofKey> | null = null

/**
 * Loads or creates the device's persistent ES256 DPoP keypair:
 * - Desktop (`isTauriRuntime()`): persisted in `app_data_dir()/kivio_link/client_dpop_key.json`
 *   (0700/0600 atomic JSON via Desktop IPC, ZERO OS Keychain!).
 * - Web/PWA: stored as a non-extractable (`extractable: false`) WebCrypto `CryptoKey` in IndexedDB.
 */
export function loadOrCreateDpopProofKey(): Promise<DpopProofKey> {
  if (cachedKeyPromise) return cachedKeyPromise
  cachedKeyPromise = (async () => {
    if (safeIsTauriRuntime()) {
      const raw = await clientPrivateStoreRead('dpop_key')
      if (raw) {
        try {
          const parsed = JSON.parse(raw) as StoredDesktopDpopJwkRecord
          if (parsed && isValidPublicJwk(parsed.publicJwk) && parsed.privateJwk) {
            const imported = await crypto.subtle.importKey(
              'jwk',
              parsed.privateJwk,
              { name: 'ECDSA', namedCurve: 'P-256' },
              false,
              ['sign'],
            )
            const thumbprint = parsed.thumbprint || (await computeDpopJwkThumbprint(parsed.publicJwk))
            return makeProofKey(imported, parsed.publicJwk, thumbprint)
          }
        } catch {
          // Regenerate if corrupt
        }
      }
      const fresh = await generateFreshKeyMaterial()
      const record: StoredDesktopDpopJwkRecord = {
        privateJwk: fresh.privateJwk,
        publicJwk: fresh.publicJwk,
        thumbprint: fresh.thumbprint,
      }
      await clientPrivateStoreWrite('dpop_key', JSON.stringify(record))
      return makeProofKey(fresh.privateKeyNonExtractable, fresh.publicJwk, fresh.thumbprint)
    }

    const existing = await readIndexedDbDpopRecord()
    if (existing) {
      return makeProofKey(existing.privateKey, existing.publicJwk, existing.thumbprint)
    }
    const fresh = await generateFreshKeyMaterial()
    await writeIndexedDbDpopRecord({
      privateKey: fresh.privateKeyNonExtractable,
      publicJwk: fresh.publicJwk,
      thumbprint: fresh.thumbprint,
    })
    return makeProofKey(fresh.privateKeyNonExtractable, fresh.publicJwk, fresh.thumbprint)
  })().catch((error) => {
    cachedKeyPromise = null
    throw error
  })
  return cachedKeyPromise
}

export function resetDpopKeyCacheForTest(): void {
  cachedKeyPromise = null
}

export interface ParsedPairingUrlFragment {
  readonly secret: string
  readonly hostUrl: string | null
  readonly label: string | null
}

/**
 * Parses a pairing secret from a URL string (either `#pair=<secret>` or a full
 * pairing link `https://.../pair?host=<url>&label=<name>#pair=<secret>`) without mutating history.
 */
export function parsePairingInput(rawInput: string, defaultOrigin?: string): ParsedPairingUrlFragment | null {
  const trimmed = rawInput.trim()
  if (!trimmed) return null

  if (/^#pair(?:=|$)/.test(trimmed)) {
    const secret = new URLSearchParams(trimmed.slice(1)).get('pair')?.trim() ?? ''
    if (!secret) return null
    return { secret, hostUrl: defaultOrigin ?? null, label: null }
  }

  try {
    const parsed = new URL(trimmed)
    const hashParams = new URLSearchParams(parsed.hash.replace(/^#/, ''))
    const secret = (hashParams.get('pair') ?? parsed.searchParams.get('pair') ?? '').trim()
    if (!secret) return null
    const explicitHost = parsed.searchParams.get('host')?.trim() || null
    const label = parsed.searchParams.get('label')?.trim() || null
    const hostUrl = explicitHost ?? `${parsed.origin}${parsed.pathname.replace(/\/pair\/?$/, '/')}`
    return { secret, hostUrl, label }
  } catch {
    return null
  }
}

/**
 * Extracts `#pair=<secret>` (and optional `?host=` / `?label=`) from `window.location`
 * and IMMEDIATELY scrubs the secret from the URL bar using `history.replaceState`
 * so the pairing secret never leaks via Referer, history, or screenshots.
 */
export function consumeWindowPairingFragment(
  win: Pick<Window, 'location' | 'history'> | undefined = typeof window !== 'undefined' ? window : undefined,
): ParsedPairingUrlFragment | null {
  if (!win) return null
  const rawHash = win.location.hash
  if (!rawHash || !rawHash.includes('pair=')) return null
  const params = new URLSearchParams(rawHash.slice(1))
  const secret = params.get('pair')?.trim() ?? ''
  if (!secret) return null

  params.delete('pair')
  const remainingHash = params.toString()
  const searchParams = new URLSearchParams(win.location.search)
  const hostParam = searchParams.get('host')?.trim() || null
  const labelParam = searchParams.get('label')?.trim() || null
  if (hostParam) {
    searchParams.delete('host')
    searchParams.delete('label')
  }
  const nextSearch = searchParams.toString()
  const cleanUrl =
    win.location.pathname +
    (nextSearch ? `?${nextSearch}` : '') +
    (remainingHash ? `#${remainingHash}` : '')
  win.history.replaceState(win.history.state, '', cleanUrl)

  return {
    secret,
    hostUrl: hostParam ?? win.location.origin,
    label: labelParam,
  }
}
