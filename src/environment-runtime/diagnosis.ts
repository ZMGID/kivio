import type {
  ConnectionAttemptError,
  ConnectionFailureCause,
  ConnectionHop,
  SupervisorConnectionState,
} from './model'

export type ConnectionHopResult = 'ok' | 'failed' | 'unchecked'

export interface ConnectionDiagnosisHop {
  readonly hop: ConnectionHop
  readonly label: string
  readonly result: ConnectionHopResult
}

export interface ConnectionDiagnosis {
  readonly headline: string
  readonly causeCode: string | null
  readonly hops: ReadonlyArray<ConnectionDiagnosisHop>
  readonly steps: ReadonlyArray<string>
  readonly facts: ReadonlyArray<readonly [label: string, value: string]>
  readonly isClockSkew: boolean
  readonly verificationCode?: string
}

export interface RelayHealthHint {
  readonly status: 'online' | 'offline'
  readonly offlineReason?: 'tunnel_released' | string | null
  readonly endpointFailure?: string | null
  readonly endpointStatus?: number | null
}

export interface ConnectionDiagnosisInput {
  readonly hostLabel: string
  readonly state: SupervisorConnectionState
  readonly via: 'relay' | 'direct'
  readonly relayStatus?: RelayHealthHint | null
  readonly clientVersion?: string
  readonly serverVersion?: string | null
  readonly zh?: boolean
}

type LocatedCause =
  | ConnectionFailureCause
  | 'offline'
  | 'outdated'
  | 'released'
  | 'session_pending'
  | null

interface LocatedFailure {
  readonly hop: ConnectionHop
  readonly cause: LocatedCause
  readonly guessed?: true
}

const NOT_ANSWERING = new Set<string>(['origin_unreachable', 'invalid_response'])

function locate(input: ConnectionDiagnosisInput): LocatedFailure | null {
  const failure = input.state.lastFailure
  if (input.state.network === 'offline' || input.state.phase === 'offline') {
    return { hop: 'device', cause: 'offline' }
  }
  if (failure?._tag === 'ConnectionBlockedError' && failure.serverUpdateRequired) {
    return { hop: 'server', cause: 'outdated' }
  }
  if (failure?.reason === 'session-pending') {
    return { hop: 'device', cause: 'session_pending' }
  }
  if (failure?.hop !== undefined) {
    return { hop: failure.hop, cause: failure.failureCause ?? null }
  }
  if (failure !== null) {
    const unreachable =
      failure.reason === 'network' ||
      failure.reason === 'timeout' ||
      failure.reason === 'transport' ||
      failure.reason === 'endpoint-unavailable'
    const via = failure.via ?? input.via
    return {
      hop: unreachable && via === 'relay' ? 'tunnel' : 'server',
      cause: null,
      guessed: true,
    }
  }
  const status = input.relayStatus
  if (status?.status !== 'offline') return null
  if (status.offlineReason === 'tunnel_released') {
    return { hop: 'tunnel', cause: 'released' }
  }
  const cause = (status.endpointFailure as ConnectionFailureCause | undefined) ?? null
  return {
    hop: cause !== null && NOT_ANSWERING.has(cause) ? 'server' : 'tunnel',
    cause,
  }
}

function hopLabel(hop: ConnectionHop, host: string, zh: boolean): string {
  switch (hop) {
    case 'device':
      return zh ? '本设备' : 'This device'
    case 'relay':
      return 'Kivio Link'
    case 'tunnel':
      return zh ? `${host} 隧道` : `${host} tunnel`
    case 'server':
      return zh ? `${host} 上的 Kivio` : `Kivio on ${host}`
  }
}

function buildHeadline(
  host: string,
  located: LocatedFailure,
  failure: ConnectionAttemptError | null,
  zh: boolean,
): string {
  switch (located.cause) {
    case 'offline':
      return zh ? '本设备当前处于离线状态' : 'This device is offline'
    case 'session_pending':
      return zh ? '正在加载 Kivio Link 登录状态' : 'This device is still loading Kivio Link sign-in'
    case 'approval_pending':
      return zh ? `${host} 正在等待批准本设备接入` : `${host} is waiting to approve this device`
    case 'outdated':
      return zh ? `${host} 上的 Kivio 版本过旧` : `${host} runs an older Kivio version`
    case 'clock_skew':
      return zh ? '本设备与宿主机系统时钟偏差过大' : "This device's clock is skewed"
    case 'session_expired':
      return zh ? `在 ${host} 上的会话已过期` : `Session on ${host} expired`
    case 'session_revoked':
      return zh ? `对 ${host} 的访问已被吊销` : `Access to ${host} was revoked`
    case 'missing_credential':
      return zh ? `缺少访问 ${host} 的本地凭据` : `Missing saved credential for ${host}`
    case 'dpop_proof_rejected':
      return located.hop === 'relay'
        ? zh
          ? 'Kivio Link 拒绝了本设备的 DPoP 签名证明'
          : "Kivio Link rejected this device's DPoP proof"
        : zh
          ? `${host} 拒绝了本设备的 DPoP 签名证明`
          : `Kivio on ${host} rejected this device's DPoP proof`
    case 'not_linked':
      return zh
        ? `${host} 未绑定到当前 Kivio Link 账号`
        : `${host} is not linked to your Kivio Link account`
    case 'relay_error':
      return zh ? 'Kivio Link 服务返回了错误' : 'Kivio Link returned an error'
    case 'tunnel_pending':
      return zh ? `${host} 的反向隧道正在建立中` : `${host}'s tunnel is still being set up`
    case 'tunnel_not_enabled':
      return zh ? `${host} 未开启 Kivio Link 远程穿透` : `Kivio Link is not turned on for ${host}`
    case 'released':
    case 'tunnel_down':
      return zh ? `${host} 的隧道当前离线` : `${host}'s tunnel is offline`
    case 'origin_unreachable':
      return zh
        ? `隧道已连通，但 ${host} 上的 Kivio 服务未响应`
        : `Tunnel works, but Kivio on ${host} did not answer`
    case 'invalid_response':
      return zh ? `${host} 返回了非预期的响应` : `Kivio on ${host} sent an unexpected answer`
    case 'dns':
      return zh ? `${host} 的地址无法解析 (DNS)` : `${host}'s address did not resolve`
    case 'tls':
      return zh ? `与 ${host} 的 TLS 安全握手失败` : `Secure TLS connection to ${host} failed`
    case 'refused':
      return zh ? `${host} 拒绝了网络连接` : `${host} refused the connection`
    case 'timeout':
      return zh ? `连接 ${host} 超时` : `${host} did not answer in time`
    case 'unknown':
    case null:
      break
  }

  switch (located.hop) {
    case 'device':
      return zh ? '本设备无法准备连接' : 'This device could not prepare the connection'
    case 'relay':
      return failure?.reason === 'authentication'
        ? zh
          ? 'Kivio Link 拒绝了当前账号凭据'
          : "Kivio Link did not accept this device's sign-in"
        : zh
          ? '本设备无法连接 Kivio Link 云端控制面'
          : "This device can't reach Kivio Link"
    case 'tunnel':
      return zh ? `无法打通到 ${host} 的加密隧道` : `Could not reach ${host}'s tunnel`
    case 'server':
      if (failure?.reason === 'permission') {
        return zh ? `本设备无权访问 ${host}` : `This device does not have permission to access ${host}`
      }
      return failure?.reason === 'authentication'
        ? zh
          ? `${host} 未接受本设备的登录凭据`
          : `Kivio on ${host} did not accept this device`
        : zh
          ? `${host} 上的 Kivio 服务未响应`
          : `Kivio on ${host} did not answer`
  }
}

function buildSteps(
  host: string,
  located: LocatedFailure,
  failure: ConnectionAttemptError | null,
  relayPath: boolean,
  zh: boolean,
): string[] {
  const checkHostHint = zh
    ? `在 ${host} 上打开「设置 → 远程访问与多设备」或运行 \`kivio status\` 检查服务状态。`
    : `On ${host}, open Settings > Remote & Environments or run \`kivio status\`.`

  switch (located.cause) {
    case 'offline':
      return [
        zh
          ? '请检查本设备的网络连接，网络恢复后 Kivio 会自动重连。'
          : 'Connect this device to the network. Kivio reconnects automatically.',
      ]
    case 'session_pending':
      return [
        zh
          ? '请稍候，Kivio 正在加载登录会话并会自动重试。'
          : 'Wait a moment. Kivio retries automatically once sign-in finishes loading.',
      ]
    case 'approval_pending': {
      const code =
        failure?._tag === 'ConnectionTransientError' ? failure.verificationCode : undefined
      return [
        code
          ? zh
            ? `在已连接 ${host} 的设备上打开「设置 → 远程访问与多设备」，核对短码 ${code} 并点击「批准设备」。`
            : `On a device already connected to ${host}, open Settings > Remote & Environments and approve the device showing ${code}.`
          : zh
            ? `在 ${host} 上批准本设备的接入申请。`
            : `Approve this device on ${host}.`,
        zh
          ? `本设备每 4 秒自动轮询一次，批准后立即无感连通。`
          : `This device checks automatically every 4 seconds and connects as soon as approved.`,
      ]
    }
    case 'outdated':
      return [zh ? `请升级 ${host} 上的 Kivio 到最新版本。` : `Update Kivio on ${host}.`]
    case 'clock_skew':
      return [
        zh
          ? `请在本设备和 ${host} 的系统设置中开启「自动设置日期与时间 (NTP)」，校准后点击重试。`
          : `Turn on automatic date and time (NTP) on both this device and ${host}, then retry.`,
      ]
    case 'session_expired':
      return [
        relayPath
          ? zh
            ? '点击「立即重试」，或退出 Kivio Link 账号后重新登录。'
            : 'Retry now, or sign out of Kivio Link and sign in again.'
          : zh
            ? `直连会话已过期，请在 ${host} 上生成新的 5 分钟配对二维码或配对链接重新配对。`
            : `Pair again using a fresh 5-minute pairing link or QR code from ${host}.`,
      ]
    case 'session_revoked':
      return [
        relayPath
          ? zh
            ? `该设备的访问权限已被撤销，请在 ${host} 上重新批准本设备。`
            : `Access was revoked. Re-approve this device on ${host}.`
          : zh
            ? `请在 ${host} 上生成新的配对码重新配对。`
            : `Pair this device again with a new pairing link from ${host}.`,
      ]
    case 'dpop_proof_rejected':
    case 'missing_credential':
      return [
        relayPath
          ? zh
            ? '点击重试；若持续失败，请退出 Kivio Link 重新登录。'
            : 'Retry. If it persists, sign out of Kivio Link and sign in again.'
          : zh
            ? `请检查 ${host} 前置反向代理是否保留了 Authorization 与 DPoP 请求头，或重新扫码配对。`
            : `Check that no reverse proxy in front of ${host} strips Authorization/DPoP headers, or pair again.`,
      ]
    case 'not_linked':
      return [
        zh
          ? `确认本设备与 ${host} 登录的是同一个 Kivio Link 账号。`
          : `Verify this device is signed in to the same Kivio Link account as ${host}.`,
        zh
          ? `在 ${host} 上开启 Kivio Link 云端穿透开关。`
          : `Turn on Kivio Link exposure on ${host}.`,
      ]
    case 'released':
    case 'tunnel_down':
    case 'tunnel_pending':
    case 'tunnel_not_enabled':
      return [
        zh
          ? `确认 ${host} 未处于睡眠/关机状态，且 Kivio（或 \`kivio up --link\`）正在后台运行。`
          : `Make sure ${host} is awake and Kivio (or \`kivio up --link\`) is running.`,
        checkHostHint,
      ]
    case 'origin_unreachable':
    case 'invalid_response':
      return [
        zh ? `请在 ${host} 上重启 Kivio 服务。` : `Restart Kivio on ${host}.`,
        checkHostHint,
      ]
    case 'dns':
    case 'tls':
    case 'refused':
    case 'timeout':
    case 'relay_error':
    case 'unknown':
      return [
        zh ? `确认 ${host} 已开机并联网。` : `Make sure ${host} is awake and online.`,
        checkHostHint,
      ]
    case null:
      break
  }

  switch (located.hop) {
    case 'device':
      return [
        zh ? '尝试重新连接或重新添加该环境。' : 'Retry the connection or re-add this environment.',
      ]
    case 'relay':
      return [
        zh
          ? '检查本设备是否可访问互联网，以及代理/防火墙是否放行了 Kivio Link 服务。'
          : 'Check internet access and ensure no VPN or firewall blocks Kivio Link.',
      ]
    case 'tunnel':
      return [
        zh
          ? `确认 ${host} 在线，或在同一局域网 / Tailscale 下添加直连路由。`
          : `Make sure ${host} is online, or add a LAN / Tailscale direct route.`,
        checkHostHint,
      ]
    case 'server':
      return [
        zh ? `确认 ${host} 上的 Kivio 服务正在运行。` : `Make sure Kivio is running on ${host}.`,
        checkHostHint,
      ]
  }
}

const HOP_ORDERS = {
  relay: ['device', 'relay', 'tunnel', 'server'] as const,
  direct: ['device', 'server'] as const,
}

/**
 * Produces the 4-Hop Connection Diagnosis model (`This device → Kivio Link → Host tunnel → Kivio on host`)
 * from a supervisor state and optional relay health status. Returns `null` when healthy/idle.
 */
export function presentConnectionDiagnosis(
  input: ConnectionDiagnosisInput,
): ConnectionDiagnosis | null {
  const located = locate(input)
  if (located === null) return null

  const zh = input.zh ?? false
  const host = input.hostLabel
  const failure = input.state.lastFailure
  const relayPath =
    located.hop === 'relay' ||
    located.hop === 'tunnel' ||
    (failure === null && input.relayStatus?.status === 'offline') ||
    (failure?.via ?? input.via) === 'relay'

  const order: ReadonlyArray<ConnectionHop> = HOP_ORDERS[relayPath ? 'relay' : 'direct']
  const failedIndex = order.indexOf(located.hop)

  const hops: ConnectionDiagnosisHop[] = order.map((hop, index) => ({
    hop,
    label: hopLabel(hop, host, zh),
    result:
      index === failedIndex
        ? 'failed'
        : index < failedIndex && located.guessed !== true
          ? 'ok'
          : 'unchecked',
  }))

  const httpStatus = failure !== null ? failure.httpStatus : input.relayStatus?.endpointStatus
  const facts: Array<readonly [string, string]> = []
  const addFact = (label: string, value: string | number | null | undefined) => {
    if (value !== null && value !== undefined && value !== '') {
      facts.push([label, String(value)])
    }
  }

  const causeCode = located.cause ?? failure?.reason ?? null
  addFact(zh ? '故障原因' : 'Cause', causeCode)
  addFact(zh ? 'HTTP 状态码' : 'HTTP status', httpStatus)
  addFact(
    zh ? '尝试次数' : 'Attempts',
    input.state.attempt > 0 ? input.state.attempt : null,
  )
  addFact(
    zh ? '下次重试' : 'Next retry',
    input.state.retryAt === null ? null : new Date(input.state.retryAt).toISOString(),
  )
  addFact(
    zh ? '连接路径' : 'Route',
    relayPath ? 'Kivio Link' : zh ? '直连 (Direct)' : 'Direct',
  )
  addFact(zh ? '客户端版本' : 'Client version', input.clientVersion)
  addFact(zh ? '宿主机版本' : 'Host version', input.serverVersion)
  addFact(zh ? '错误详情' : 'Error', failure?.detail)
  addFact('Trace ID', failure?.traceId)

  const verificationCode =
    failure?._tag === 'ConnectionTransientError' ? failure.verificationCode : undefined

  return {
    headline: buildHeadline(host, located, failure, zh),
    causeCode,
    hops,
    steps: buildSteps(host, located, failure, relayPath, zh),
    facts,
    isClockSkew: located.cause === 'clock_skew',
    ...(verificationCode ? { verificationCode } : {}),
  }
}

const HOP_MARK: Record<ConnectionHopResult, string> = {
  ok: 'OK',
  failed: 'FAILED',
  unchecked: 'not checked',
}

export function connectionDiagnosisText(
  hostLabel: string,
  diagnosis: ConnectionDiagnosis,
): string {
  return [
    `Kivio connection to ${hostLabel}: ${diagnosis.headline}`,
    '',
    ...diagnosis.hops.map((hop) => `${hop.label}: ${HOP_MARK[hop.result]}`),
    '',
    ...diagnosis.facts.map(([label, value]) => `${label}: ${value}`),
    '',
    'Suggested steps:',
    ...diagnosis.steps.map((step, i) => `${i + 1}. ${step}`),
  ].join('\n')
}
