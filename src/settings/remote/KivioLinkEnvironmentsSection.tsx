import { useEffect, useState, type FormEvent } from 'react'
import {
  ArrowDown,
  ArrowUp,
  Check,
  Cloud,
  Copy,
  GripVertical,
  Laptop,
  Link2,
  Network,
  Plus,
  RefreshCw,
  Server,
  ShieldCheck,
  Terminal,
  Trash2,
} from 'lucide-react'
import {
  DEFAULT_KIVIO_LINK_PUBLIC_URL,
  desktopPreviewTunnelApi,
  hostKivioLinkApi,
  kivioLinkCloudApi,
  safeIsTauriRuntime,
  type DesktopPreviewTunnelInfo,
  type KivioLinkHostRequest,
  type KivioLinkHostSnapshot,
} from '../../api/environmentContracts'
import { api } from '../../api/tauri'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import {
  canRemoveRoute,
  ConnectionDiagnosisPanel,
  connectionRouteAddress,
  connectionRouteId,
  connectionRouteLabelText,
  connectionRoutes,
  getSharedEnvironmentRegistry,
  isRelayLearnedRoute,
  joinBaseUrlPath,
  LOAD_BALANCING_PRESET_WEIGHTS,
  parsePairingInput,
  pendingRouteOrder,
  presentConnectionDiagnosis,
  routeWsBaseUrl,
  toWebSocketBaseUrl,
  useEnvironmentRuntimeSnapshot,
  weightPresetFromNumber,
  type ConnectionCatalogEntry,
  type LoadBalancingWeightPreset,
} from '../../environment-runtime/public/index'
import { SettingRow, SettingsGroup } from '../components'
import { Input, Select, Toggle } from '../public/controls'

function PillBadge({ active, children }: { active: boolean; children: string }) {
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-xs font-medium ${
        active
          ? 'bg-[var(--success-soft)] text-[var(--success)]'
          : 'bg-[var(--bg-pill)] text-[var(--text-muted)]'
      }`}
    >
      <span
        aria-hidden="true"
        className={`size-1.5 rounded-full ${active ? 'bg-[var(--success)]' : 'bg-[var(--text-faint)]'}`}
      />
      {children}
    </span>
  )
}

export function KivioLinkEnvironmentsSection({ lang }: { lang: Lang }) {
  const zh = lang === 'zh'
  const isDesktop = safeIsTauriRuntime()
  const registry = getSharedEnvironmentRegistry()
  const runtime = useEnvironmentRuntimeSnapshot(registry)

  const [busy, setBusy] = useState(false)
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [displayName, setDisplayName] = useState('')
  const [registerMode, setRegisterMode] = useState(false)
  const [relayUrlDraft, setRelayUrlDraft] = useState(
    runtime.cloudRelayUrl || DEFAULT_KIVIO_LINK_PUBLIC_URL,
  )

  const [hostSnap, setHostSnap] = useState<KivioLinkHostSnapshot | null>(null)
  const [hostRequests, setHostRequests] = useState<KivioLinkHostRequest[]>([])
  const [manualDeviceCode, setManualDeviceCode] = useState('')

  const [addMode, setAddMode] = useState<'none' | 'direct' | 'ssh'>('none')
  const [directInput, setDirectInput] = useState('')
  const [directCode, setDirectCode] = useState('')
  const [sshAlias, setSshAlias] = useState('')
  const [sshHostname, setSshHostname] = useState('')
  const [sshUsername, setSshUsername] = useState('')
  const [sshPort, setSshPort] = useState('22')

  const [draggingRoute, setDraggingRoute] = useState<{ envId: string; routeId: string } | null>(null)
  const [pendingOrders, setPendingOrders] = useState<Record<string, ReadonlyArray<string>>>({})

  const [tunnels, setTunnels] = useState<DesktopPreviewTunnelInfo[]>([])
  const [tunnelEnvId, setTunnelEnvId] = useState('')
  const [tunnelRemotePort, setTunnelRemotePort] = useState('3000')
  const [copiedTunnelId, setCopiedTunnelId] = useState<string | null>(null)

  useEffect(() => {
    if (!isDesktop) return
    let active = true
    let unsub: (() => void) | undefined
    void hostKivioLinkApi
      .subscribeChanged((next) => {
        if (active) setHostSnap(next)
      })
      .then((fn) => {
        unsub = fn
      })
      .catch(() => {})
    void hostKivioLinkApi
      .snapshot()
      .then((next) => {
        if (active) setHostSnap(next)
      })
      .catch(() => {})
    void desktopPreviewTunnelApi
      .list()
      .then((list) => {
        if (active) setTunnels(list)
      })
      .catch(() => {})
    return () => {
      active = false
      unsub?.()
    }
  }, [isDesktop])

  useEffect(() => {
    const token = registry.getCloudAccessToken()
    if (!runtime.cloudUser || !token) {
      setHostRequests([])
      return
    }
    let active = true
    void kivioLinkCloudApi
      .listHostRequests({ relayUrl: runtime.cloudRelayUrl, accessToken: token })
      .then((list) => {
        if (active) {
          setHostRequests(list.filter((item) => item.status === 'pending'))
        }
      })
      .catch(() => {})
    return () => {
      active = false
    }
  }, [registry, runtime.cloudRelayUrl, runtime.cloudUser])

  async function runAction(task: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    try {
      await task()
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function handleCloudAuth(e: FormEvent) {
    e.preventDefault()
    if (!email.trim() || !password) return
    await runAction(async () => {
      await registry.signInKivioLink({
        email: email.trim(),
        password,
        displayName: displayName.trim() || undefined,
        register: registerMode,
        relayUrl: relayUrlDraft.trim() || DEFAULT_KIVIO_LINK_PUBLIC_URL,
      })
      setPassword('')
    })
  }

  async function handleAddDirect(e: FormEvent) {
    e.preventDefault()
    const parsed = parsePairingInput(directInput)
    const hostUrl = parsed?.hostUrl ?? directInput.trim()
    const code = parsed?.secret ?? directCode.trim()
    if (!hostUrl || !code) return
    await runAction(async () => {
      await registry.pairDirectEnvironment({ httpBaseUrl: hostUrl, pairingCode: code })
      setDirectInput('')
      setDirectCode('')
      setAddMode('none')
    })
  }

  async function handleAddSsh(e: FormEvent) {
    e.preventDefault()
    if (!sshHostname.trim()) return
    const portNum = Number(sshPort) || 22
    await runAction(async () => {
      await registry.addSshEnvironment({
        alias: sshAlias.trim() || sshHostname.trim(),
        hostname: sshHostname.trim(),
        username: sshUsername.trim() || undefined,
        port: portNum,
      })
      setSshAlias('')
      setSshHostname('')
      setSshUsername('')
      setSshPort('22')
      setAddMode('none')
    })
  }

  async function handleMoveRoute(entry: ConnectionCatalogEntry, fromIndex: number, toIndex: number) {
    const envId = entry.target.environmentId
    const currentRoutes = connectionRoutes(entry)
    if (toIndex < 0 || toIndex >= currentRoutes.length || fromIndex === toIndex) return
    const ids = currentRoutes.map((r) => connectionRouteId(r.target))
    const [moved] = ids.splice(fromIndex, 1)
    if (!moved) return
    ids.splice(toIndex, 0, moved)
    setPendingOrders((prev) => ({ ...prev, [envId]: ids }))
    await runAction(async () => {
      await registry.reorderRoutes(envId, ids)
    })
  }

  const weightOptions: Array<{ value: LoadBalancingWeightPreset; label: string }> = [
    { value: 'prefer', label: zh ? '优先分配 (Prefer)' : 'Prefer' },
    { value: 'normal', label: zh ? '正常均衡 (Normal)' : 'Normal' },
    { value: 'less', label: zh ? '较少分配 (Less often)' : 'Less often' },
    { value: 'manual', label: zh ? '仅手动选择 (Manual only)' : 'Manual only' },
  ]

  const remoteEntries = runtime.entries.filter((e) => e.target.kind !== 'PrimaryLocal')

  return (
    <div className="space-y-4">
      {/* 1. Kivio Link 云账号与跨网穿透控制 */}
      <SettingsGroup title={zh ? 'Kivio Link 账号与外网穿透' : 'Kivio Link & Cloud Relay'}>
        {runtime.cloudUser ? (
          <>
            <SettingRow
              label={
                <span className="flex flex-wrap items-center gap-2">
                  <Cloud size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                  <span className="font-medium">{runtime.cloudUser.email}</span>
                  <PillBadge active>{zh ? '已登录' : 'Signed in'}</PillBadge>
                </span>
              }
              description={
                zh
                  ? `控制面：${runtime.cloudRelayUrl} · 已发现 ${runtime.cloudEnvironments.length} 台关联主机`
                  : `Broker: ${runtime.cloudRelayUrl} · ${runtime.cloudEnvironments.length} linked environments`
              }
            >
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  size="sm"
                  disabled={busy}
                  onClick={() =>
                    void runAction(async () => {
                      await registry.refreshCloudEnvironments()
                    })
                  }
                >
                  <RefreshCw size={13} aria-hidden="true" />
                  {zh ? '刷新设备' : 'Refresh'}
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={busy}
                  onClick={() => void runAction(() => registry.signOutKivioLink())}
                >
                  {zh ? '退出 Kivio Link' : 'Sign out'}
                </Button>
              </div>
            </SettingRow>

            {/* Unattended `kivio link --for <email>` host requests */}
            {hostRequests.map((req) => (
              <SettingRow
                key={req.requestId}
                label={
                  <span className="flex flex-wrap items-center gap-2">
                    <Server size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                    <span>
                      {zh ? `主机绑定申请：${req.label}` : `Host link request: ${req.label}`}
                    </span>
                    {req.verificationCode && (
                      <code className="rounded border border-[var(--border)] bg-[var(--bg)] px-1.5 py-0.5 font-mono text-xs">
                        {req.verificationCode}
                      </code>
                    )}
                  </span>
                }
                description={
                  zh
                    ? '无头主机通过 kivio link --for 发起绑定申请，核对机器码一致后批准。'
                    : 'Unattended host requested linking via kivio link --for. Verify the code before approving.'
                }
              >
                <div className="flex items-center gap-2">
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={busy}
                    onClick={() =>
                      void runAction(async () => {
                        const token = registry.getCloudAccessToken()
                        if (!token) return
                        await kivioLinkCloudApi.approveHostRequest({
                          relayUrl: runtime.cloudRelayUrl,
                          accessToken: token,
                          requestId: req.requestId,
                          hostKeyThumbprint: req.hostKeyThumbprint,
                        })
                        setHostRequests((prev) =>
                          prev.filter((item) => item.requestId !== req.requestId),
                        )
                        await registry.refreshCloudEnvironments()
                      })
                    }
                  >
                    {zh ? '批准绑定' : 'Approve host'}
                  </Button>
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() =>
                      void runAction(async () => {
                        const token = registry.getCloudAccessToken()
                        if (!token) return
                        await kivioLinkCloudApi.rejectHostRequest({
                          relayUrl: runtime.cloudRelayUrl,
                          accessToken: token,
                          requestId: req.requestId,
                        })
                        setHostRequests((prev) =>
                          prev.filter((item) => item.requestId !== req.requestId),
                        )
                      })
                    }
                  >
                    {zh ? '拒绝' : 'Reject'}
                  </Button>
                </div>
              </SettingRow>
            ))}
          </>
        ) : (
          <SettingRow
            stack
            label={zh ? '登录 Kivio Link' : 'Sign in to Kivio Link'}
            description={
              zh
                ? '使用同一账号自动发现家里台式机、随身笔记本或 Linux VPS，支持 ES256 DPoP 零信任穿透与回家自动切回局域网千兆直连。'
                : 'Automatically discover your desktop, laptop, or Linux VPS with zero-trust ES256 DPoP tunneling and seamless LAN hot-switching.'
            }
          >
            <form onSubmit={(e) => void handleCloudAuth(e)} className="space-y-2.5">
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  className="w-52 max-w-full"
                  type="email"
                  aria-label={zh ? 'Kivio Link 邮箱' : 'Kivio Link email'}
                  placeholder={zh ? '邮箱地址' : 'Email address'}
                  value={email}
                  onChange={setEmail}
                  disabled={busy}
                />
                <Input
                  className="w-44 max-w-full"
                  type="password"
                  aria-label={zh ? 'Kivio Link 密码' : 'Kivio Link password'}
                  placeholder={zh ? '密码' : 'Password'}
                  value={password}
                  onChange={setPassword}
                  disabled={busy}
                />
                {registerMode && (
                  <Input
                    className="w-36 max-w-full"
                    aria-label={zh ? '显示名称' : 'Display name'}
                    placeholder={zh ? '昵称（选填）' : 'Name (optional)'}
                    value={displayName}
                    onChange={setDisplayName}
                    disabled={busy}
                  />
                )}
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  className="w-72 max-w-full"
                  mono
                  aria-label={zh ? 'Kivio Link 服务地址' : 'Kivio Link server URL'}
                  value={relayUrlDraft}
                  onChange={setRelayUrlDraft}
                  disabled={busy}
                />
                <Button
                  type="submit"
                  variant="primary"
                  disabled={busy || !email.trim() || !password}
                >
                  {registerMode
                    ? zh
                      ? '注册并登录'
                      : 'Create account'
                    : zh
                      ? '登录 Kivio Link'
                      : 'Sign in to Kivio Link'}
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => setRegisterMode((v) => !v)}
                >
                  {registerMode
                    ? zh
                      ? '已有账号？去登录'
                      : 'Have an account? Sign in'
                    : zh
                      ? '注册新账号'
                      : 'Register'}
                </Button>
              </div>
            </form>
          </SettingRow>
        )}

        {/* Host Kivio Link Exposure & New Device Approval (when host snapshot is available) */}
        {hostSnap && (
          <>
            <SettingRow
              label={zh ? '允许通过 Kivio Link 远程连接本机' : 'Expose this host via Kivio Link'}
              description={
                hostSnap.tunnelConnected
                  ? zh
                    ? '出站加密反向隧道已在线，外网设备可通过 Kivio Link 直达本机。'
                    : 'Outbound multiplexed tunnel is online and reachable via Kivio Link.'
                  : zh
                    ? '开启后本机将建立纯出站加密反向隧道，无需公网 IP 或路由器端口映射。'
                    : 'Establishes an outbound-only multiplexed reverse tunnel without public IP or port forwarding.'
              }
            >
              <Toggle
                checked={hostSnap.config.enabled}
                ariaLabel={
                  zh ? '允许通过 Kivio Link 远程连接本机' : 'Expose this host via Kivio Link'
                }
                disabled={busy}
                onChange={(enabled) =>
                  void runAction(async () => {
                    const updated = await hostKivioLinkApi.update({
                      enabled,
                      relayUrl: runtime.cloudRelayUrl,
                      cloudToken: registry.getCloudAccessToken(),
                    })
                    setHostSnap(updated)
                  })
                }
              />
            </SettingRow>

            <SettingRow
              label={
                zh
                  ? '新设备接入需二次短码审批'
                  : 'Require approval for new Kivio Link devices'
              }
              description={
                zh
                  ? '开启后，即便登录了同一账号的新设备，首次兑换本机会话时也须核对 XXXX-XXXX 短核验码并批准。'
                  : 'New devices on your account must display a matching XXXX-XXXX code and be approved before connecting.'
              }
            >
              <Toggle
                checked={hostSnap.config.requireConnectDeviceApproval}
                ariaLabel={
                  zh
                    ? '新设备接入需二次短码审批'
                    : 'Require approval for new Kivio Link devices'
                }
                disabled={busy}
                onChange={(requireConnectDeviceApproval) =>
                  void runAction(async () => {
                    setHostSnap(
                      await hostKivioLinkApi.update({ requireConnectDeviceApproval }),
                    )
                  })
                }
              />
            </SettingRow>

            <SettingRow
              label={
                zh
                  ? '跨设备活动提醒（脱敏状态同步）'
                  : 'Agent awareness notifications (redacted)'
              }
              description={
                zh
                  ? '当回合开始、等待审批/输入、完成或异常时同步脱敏摘要；绝不上传提示词、代码或文件内容。'
                  : 'Publishes redacted run status (running, waiting, completed, failed); never sends prompts, code, or files.'
              }
            >
              <Toggle
                checked={hostSnap.config.notificationsEnabled ?? true}
                ariaLabel={
                  zh
                    ? '跨设备活动提醒（脱敏状态同步）'
                    : 'Agent awareness notifications (redacted)'
                }
                disabled={busy}
                onChange={(notificationsEnabled) =>
                  void runAction(async () => {
                    setHostSnap(
                      await hostKivioLinkApi.update({ notificationsEnabled }),
                    )
                  })
                }
              />
            </SettingRow>

            <SettingRow
              label={
                zh
                  ? '本机离线时暂存外部 Webhook'
                  : 'Hold inbound webhooks while offline'
              }
              description={
                zh
                  ? '当本机休眠或断网时由 Kivio Link 暂存 Webhook 请求（上限 64 条 / 24 小时），重连后自动唤醒投递。'
                  : 'Queues up to 64 inbound webhooks for 24h while this host is offline and drains automatically upon reconnect.'
              }
            >
              <Toggle
                checked={hostSnap.config.holdWebhooksWhileOffline ?? false}
                ariaLabel={
                  zh
                    ? '本机离线时暂存外部 Webhook'
                    : 'Hold inbound webhooks while offline'
                }
                disabled={busy}
                onChange={(holdWebhooksWhileOffline) =>
                  void runAction(async () => {
                    setHostSnap(
                      await hostKivioLinkApi.update({ holdWebhooksWhileOffline }),
                    )
                  })
                }
              />
            </SettingRow>

            {hostSnap.config.requireConnectDeviceApproval && (
              <SettingRow
                stack
                label={
                  <span className="inline-flex items-center gap-1.5">
                    <ShieldCheck size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                    {zh ? '设备短码审批与白名单' : 'Device approval & trusted keys'}
                  </span>
                }
              >
                <div className="space-y-2">
                  {hostSnap.pendingDevices.map((dev) => (
                    <div
                      key={dev.proofKeyThumbprint}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2 text-xs"
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-[var(--text)]">
                          {dev.label || (zh ? '待批准设备' : 'Pending device')}
                        </span>
                        <code className="rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-0.5 font-mono font-semibold text-[var(--text)]">
                          {dev.verificationCode}
                        </code>
                      </div>
                      <Button
                        size="sm"
                        variant="primary"
                        disabled={busy}
                        onClick={() =>
                          void runAction(async () => {
                            setHostSnap(
                              await hostKivioLinkApi.approveDevice(dev.proofKeyThumbprint),
                            )
                          })
                        }
                      >
                        {zh ? '批准设备' : 'Approve'}
                      </Button>
                    </div>
                  ))}

                  <form
                    onSubmit={(e) => {
                      e.preventDefault()
                      if (!manualDeviceCode.trim()) return
                      void runAction(async () => {
                        setHostSnap(
                          await hostKivioLinkApi.approveDevice(manualDeviceCode.trim()),
                        )
                        setManualDeviceCode('')
                      })
                    }}
                    className="flex flex-wrap items-center gap-2"
                  >
                    <Input
                      className="w-44"
                      mono
                      aria-label={zh ? '输入设备短核验码' : 'Device verification code'}
                      placeholder="XXXX-XXXX"
                      value={manualDeviceCode}
                      onChange={setManualDeviceCode}
                      disabled={busy}
                    />
                    <Button
                      type="submit"
                      size="sm"
                      disabled={busy || !manualDeviceCode.trim()}
                    >
                      {zh ? '按短码批准' : 'Approve code'}
                    </Button>
                  </form>

                  {hostSnap.approvedDevices.map((dev) => (
                    <div
                      key={dev.proofKeyThumbprint}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2 text-xs"
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium text-[var(--text)]">
                          {dev.label || (zh ? '已信任设备' : 'Trusted device')}
                        </span>
                        <code className="font-mono text-[var(--text-muted)]">
                          {dev.verificationCode}
                        </code>
                      </div>
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busy}
                        onClick={() =>
                          void runAction(async () => {
                            setHostSnap(
                              await hostKivioLinkApi.revokeDevice(dev.proofKeyThumbprint),
                            )
                          })
                        }
                      >
                        {zh ? '吊销信任' : 'Revoke'}
                      </Button>
                    </div>
                  ))}
                </div>
              </SettingRow>
            )}
          </>
        )}
      </SettingsGroup>

      {/* 2. 多环境注册表、路由拖拽排序、一键直连升级与算力负载均衡 */}
      <SettingsGroup title={zh ? '已挂载的计算环境与路由策略' : 'Environments, Routes & Load Balancing'}>
        <SettingRow
          label={zh ? '跨机器新建对话自动负载均衡' : 'Auto-balance new drafts across machines'}
          description={
            zh
              ? '开启后，在多台机器拥有同一 Git 仓库时，优先选常驻机器并按实时 CPU / 可用内存自动挑选最空闲宿主。'
              : 'Automatically routes new conversations for shared Git repositories to the healthiest always-on machine by live CPU and memory.'
          }
        >
          <div className="flex items-center gap-2">
            <Button
              size="sm"
              disabled={busy}
              onClick={() => void runAction(() => registry.refreshHostResources())}
            >
              <RefreshCw size={13} aria-hidden="true" />
              {zh ? '采样算力' : 'Sample load'}
            </Button>
            <Toggle
              checked={runtime.autoBalanceDrafts}
              ariaLabel={
                zh ? '跨机器新建对话自动负载均衡' : 'Auto-balance new drafts across machines'
              }
              disabled={busy}
              onChange={(enabled) => void runAction(() => registry.setAutoBalanceDrafts(enabled))}
            />
          </div>
        </SettingRow>

        <SettingRow
          stack
          label={zh ? '添加远程环境' : 'Add remote environment'}
          description={
            zh
              ? '支持通过 #pair= 配对链接直连局域网 / Tailscale / 公网主机，或由桌面端一键托管 SSH 远程机器。'
              : 'Connect via a #pair= pairing link (LAN / Tailscale / Public) or add a Desktop-managed SSH host.'
          }
        >
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              variant={addMode === 'direct' ? 'primary' : 'default'}
              onClick={() => setAddMode(addMode === 'direct' ? 'none' : 'direct')}
            >
              <Plus size={13} aria-hidden="true" />
              {zh ? '添加直连主机 / 配对链接' : 'Add Direct / Pairing Link'}
            </Button>
            {isDesktop && (
              <Button
                size="sm"
                variant={addMode === 'ssh' ? 'primary' : 'default'}
                onClick={() => setAddMode(addMode === 'ssh' ? 'none' : 'ssh')}
              >
                <Terminal size={13} aria-hidden="true" />
                {zh ? '添加 SSH 远程环境' : 'Add SSH Environment'}
              </Button>
            )}
          </div>

          {addMode === 'direct' && (
            <form
              onSubmit={(e) => void handleAddDirect(e)}
              className="mt-2.5 flex flex-wrap items-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3"
            >
              <Input
                className="w-72 max-w-full"
                mono
                aria-label={zh ? '配对链接或主机地址' : 'Pairing URL or host address'}
                placeholder="http://192.168.1.50:3773/#pair=..."
                value={directInput}
                onChange={setDirectInput}
                disabled={busy}
              />
              {!directInput.includes('pair=') && (
                <Input
                  className="w-40 max-w-full"
                  type="password"
                  aria-label={zh ? '一次性配对码' : 'One-time pairing code'}
                  placeholder={zh ? '配对码' : 'Pairing code'}
                  value={directCode}
                  onChange={setDirectCode}
                  disabled={busy}
                />
              )}
              <Button
                type="submit"
                variant="primary"
                size="sm"
                disabled={
                  busy ||
                  !directInput.trim() ||
                  (!directInput.includes('pair=') && !directCode.trim())
                }
              >
                {zh ? '验证并连接' : 'Verify & Connect'}
              </Button>
            </form>
          )}

          {addMode === 'ssh' && (
            <form
              onSubmit={(e) => void handleAddSsh(e)}
              className="mt-2.5 flex flex-wrap items-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3"
            >
              <Input
                className="w-36"
                aria-label={zh ? 'SSH 别名' : 'SSH alias'}
                placeholder={zh ? '显示名称' : 'Alias'}
                value={sshAlias}
                onChange={setSshAlias}
                disabled={busy}
              />
              <Input
                className="w-48"
                mono
                aria-label={zh ? 'SSH 主机名或 IP' : 'SSH hostname'}
                placeholder="dev-box.example.com"
                value={sshHostname}
                onChange={setSshHostname}
                disabled={busy}
              />
              <Input
                className="w-32"
                mono
                aria-label={zh ? 'SSH 用户名' : 'SSH username'}
                placeholder={zh ? '用户名' : 'Username'}
                value={sshUsername}
                onChange={setSshUsername}
                disabled={busy}
              />
              <Input
                className="w-20"
                type="number"
                min={1}
                max={65535}
                aria-label={zh ? 'SSH 端口' : 'SSH port'}
                value={sshPort}
                onChange={setSshPort}
                disabled={busy}
              />
              <Button
                type="submit"
                variant="primary"
                size="sm"
                disabled={busy || !sshHostname.trim()}
              >
                {zh ? '连接 SSH 主机' : 'Connect SSH'}
              </Button>
            </form>
          )}
        </SettingRow>

        {/* Registered environment cards */}
        {runtime.entries.map((entry) => {
          const envId = entry.target.environmentId
          const envState = runtime.states[envId]
          const isPrimary = entry.target.kind === 'PrimaryLocal'
          const isActive = runtime.activeEnvironmentId === envId
          const savedRoutes = connectionRoutes(entry)
          const savedIds = savedRoutes.map((r) => connectionRouteId(r.target))
          const pendingOrder = pendingRouteOrder(pendingOrders[envId] ?? null, savedIds)
          const orderedRoutes = pendingOrder
            ? pendingOrder
                .map((id) => savedRoutes.find((r) => connectionRouteId(r.target) === id))
                .filter((r): r is NonNullable<typeof r> => r !== undefined)
            : savedRoutes

          const cloudMeta = runtime.cloudEnvironments.find((c) => c.environmentId === envId)
          const diagnosis = envState
            ? presentConnectionDiagnosis({
                hostLabel: entry.target.label,
                state: envState,
                via: entry.target.kind === 'KivioLink' ? 'relay' : 'direct',
                relayStatus: cloudMeta,
                zh,
              })
            : null

          const currentPreset = weightPresetFromNumber(runtime.weights[envId])
          const resInfo = runtime.resources[envId]?.snapshot

          return (
            <div
              key={envId}
              className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3.5"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  <Laptop size={15} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
                  <span className="font-semibold text-[var(--text)]">{entry.target.label}</span>
                  <PillBadge active={envState?.phase === 'connected'}>
                    {envState?.phase === 'connected'
                      ? zh
                        ? '已连接'
                        : 'Connected'
                      : envState?.phase === 'connecting'
                        ? zh
                          ? '连接中'
                          : 'Connecting'
                        : envState?.quietOffline
                          ? zh
                            ? '休眠中 (笔记本)'
                            : 'Sleeping (Laptop)'
                          : zh
                            ? '未连接'
                            : 'Disconnected'}
                  </PillBadge>
                  {entry.alwaysOn === false && (
                    <span className="rounded-full bg-[var(--bg-pill)] px-2 py-0.5 text-[11px] text-[var(--text-muted)]">
                      {zh ? '随身设备' : 'Portable'}
                    </span>
                  )}
                  {resInfo && resInfo.cpuUtilization !== null && (
                    <span className="font-mono text-[11px] text-[var(--text-muted)]">
                      CPU {Math.round(resInfo.cpuUtilization * 100)}% · RAM{' '}
                      {Math.round(
                        (resInfo.availableMemoryBytes / Math.max(1, resInfo.totalMemoryBytes)) *
                          100,
                      )}
                      % {zh ? '空闲' : 'free'}
                    </span>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <Select
                    size="sm"
                    ariaLabel={
                      zh
                        ? `${entry.target.label} 负载均衡权重`
                        : `${entry.target.label} load balancing weight`
                    }
                    value={currentPreset}
                    options={weightOptions}
                    disabled={busy}
                    onChange={(preset) =>
                      void runAction(() =>
                        registry.setLoadBalancingWeight(
                          envId,
                          LOAD_BALANCING_PRESET_WEIGHTS[preset as LoadBalancingWeightPreset] ?? 1.0,
                        ),
                      )
                    }
                  />
                  <Button
                    size="sm"
                    variant={isActive ? 'primary' : 'default'}
                    onClick={() => registry.setActiveEnvironment(envId)}
                  >
                    {isActive
                      ? zh
                        ? '当前工作环境'
                        : 'Active'
                      : zh
                        ? '切换到此环境'
                        : 'Switch here'}
                  </Button>
                  {!isPrimary && (
                    <>
                      <Toggle
                        checked={entry.enabled}
                        ariaLabel={
                          zh ? `启用 ${entry.target.label}` : `Enable ${entry.target.label}`
                        }
                        disabled={busy}
                        onChange={(enabled) =>
                          void runAction(() => registry.setEnvironmentEnabled(envId, enabled))
                        }
                      />
                      <IconButton
                        size="sm"
                        variant="danger"
                        label={zh ? `移除 ${entry.target.label}` : `Remove ${entry.target.label}`}
                        disabled={busy}
                        onClick={() => void runAction(() => registry.removeEnvironment(envId))}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                      </IconButton>
                    </>
                  )}
                </div>
              </div>

              {/* Routes list with drag-reorder, keyboard/button reorder, and 1-click "Pair directly" */}
              <div className="space-y-1.5">
                <span className="text-[11px] font-medium text-[var(--text-muted)]">
                  {zh
                    ? '连接路由优先级（支持拖拽排序，连接在后备路由时每 60 秒自动探测并无感热切回高优直连）：'
                    : 'Route priority (drag to reorder; background preflight hot-switches to higher-priority routes every 60s):'}
                </span>
                <ul className="space-y-1.5" aria-label={`${entry.target.label} routes`}>
                  {orderedRoutes.map((route, idx) => {
                    const rId = connectionRouteId(route.target)
                    const isCurrentRoute =
                      envState?.phase === 'connected' && envState.activeRouteId === rId
                    const isRefused = envState?.refusedRouteIds.includes(rId) ?? false
                    const addr = connectionRouteAddress(route)
                    const canPairDirect =
                      isRelayLearnedRoute(route) && envState?.phase === 'connected'
                    const removable = !isPrimary && canRemoveRoute(orderedRoutes, route)

                    return (
                      <li
                        key={rId}
                        draggable={!isPrimary && orderedRoutes.length > 1}
                        onDragStart={() => setDraggingRoute({ envId, routeId: rId })}
                        onDragOver={(e) => {
                          if (draggingRoute?.envId === envId) e.preventDefault()
                        }}
                        onDrop={() => {
                          if (!draggingRoute || draggingRoute.envId !== envId) return
                          const fromIdx = orderedRoutes.findIndex(
                            (r) => connectionRouteId(r.target) === draggingRoute.routeId,
                          )
                          setDraggingRoute(null)
                          if (fromIdx !== -1 && fromIdx !== idx) {
                            void handleMoveRoute(entry, fromIdx, idx)
                          }
                        }}
                        className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-xs"
                      >
                        <div className="flex min-w-0 flex-wrap items-center gap-2">
                          {!isPrimary && orderedRoutes.length > 1 && (
                            <GripVertical
                              size={13}
                              className="shrink-0 cursor-grab text-[var(--text-faint)]"
                              aria-hidden="true"
                            />
                          )}
                          <span className="font-medium text-[var(--text)]">
                            {connectionRouteLabelText(route, zh)}
                          </span>
                          {addr && (
                            <code className="truncate font-mono text-[11px] text-[var(--text-muted)]">
                              {addr}
                            </code>
                          )}
                          {isCurrentRoute && (
                            <PillBadge active>{zh ? '当前生效' : 'In use'}</PillBadge>
                          )}
                          {isRefused && (
                            <span className="rounded bg-danger-soft px-1.5 py-0.5 text-[11px] text-danger">
                              {zh ? '凭据被拒' : 'Credential refused'}
                            </span>
                          )}
                        </div>

                        <div className="flex items-center gap-1.5">
                          {canPairDirect && (
                            <Button
                              size="sm"
                              disabled={busy}
                              onClick={() =>
                                void runAction(async () => {
                                  await registry.pairLearnedRouteDirectly(envId, rId)
                                })
                              }
                            >
                              <Link2 size={12} aria-hidden="true" />
                              {zh ? '直接配对' : 'Pair directly'}
                            </Button>
                          )}
                          {!isPrimary && orderedRoutes.length > 1 && (
                            <>
                              <IconButton
                                size="xs"
                                variant="ghost"
                                label={zh ? '上移路由' : 'Move route up'}
                                disabled={busy || idx === 0}
                                onClick={() => void handleMoveRoute(entry, idx, idx - 1)}
                              >
                                <ArrowUp size={12} aria-hidden="true" />
                              </IconButton>
                              <IconButton
                                size="xs"
                                variant="ghost"
                                label={zh ? '下移路由' : 'Move route down'}
                                disabled={busy || idx === orderedRoutes.length - 1}
                                onClick={() => void handleMoveRoute(entry, idx, idx + 1)}
                              >
                                <ArrowDown size={12} aria-hidden="true" />
                              </IconButton>
                            </>
                          )}
                          {removable && (
                            <IconButton
                              size="xs"
                              variant="danger"
                              label={zh ? '移除此路由' : 'Remove route'}
                              disabled={busy}
                              onClick={() =>
                                void runAction(() => registry.removeRoute(envId, rId))
                              }
                            >
                              <Trash2 size={12} aria-hidden="true" />
                            </IconButton>
                          )}
                        </div>
                      </li>
                    )
                  })}
                </ul>
              </div>

              {/* 4-Hop Connection Diagnostics Panel */}
              {diagnosis && !envState?.quietOffline && (
                <ConnectionDiagnosisPanel
                  hostLabel={entry.target.label}
                  diagnosis={diagnosis}
                  zh={zh}
                  onRetry={() => registry.retryEnvironment(envId)}
                />
              )}
            </div>
          )
        })}
      </SettingsGroup>

      {/* 3. 桌面端远程 localhost 预览回环隧道 (SOCKS5) */}
      {isDesktop && remoteEntries.length > 0 && (
        <SettingsGroup
          title={
            zh
              ? '远程 localhost 预览回环隧道 (SOCKS5)'
              : 'Remote localhost Preview Loopback Tunnels (SOCKS5)'
          }
        >
          <SettingRow
            stack
            label={
              <span className="inline-flex items-center gap-1.5">
                <Network size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                {zh ? '新建远程开发端口预览转发' : 'Forward remote localhost preview port'}
              </span>
            }
            description={
              zh
                ? '仅限当前操作系统登录用户 UID 访问，失败时直接报错，绝不静默回退到本机 localhost。'
                : 'Restricted to your local OS user UID; fails closed and never silently falls back to local localhost.'
            }
          >
            <form
              onSubmit={(e) => {
                e.preventDefault()
                const targetEnv = tunnelEnvId || remoteEntries[0]?.target.environmentId
                const port = Number(tunnelRemotePort)
                if (!targetEnv || !Number.isInteger(port) || port < 1 || port > 65535) return
                void runAction(async () => {
                  const targetEntry = remoteEntries.find((en) => en.target.environmentId === targetEnv)
                  const prepared = registry.getSupervisor(targetEnv)?.getPrepared() ?? null
                  let previewWsUrl: string | undefined
                  let bearerToken: string | undefined
                  let dpopToken: string | undefined
                  if (targetEntry?.target.kind !== 'Ssh') {
                    const wsBase = prepared
                      ? toWebSocketBaseUrl(prepared.httpBaseUrl)
                      : targetEntry
                        ? (connectionRoutes(targetEntry)
                            .map((r) => routeWsBaseUrl(r))
                            .find((u): u is string => Boolean(u)) ?? undefined)
                        : undefined
                    if (wsBase) {
                      previewWsUrl = joinBaseUrlPath(wsBase, '/api/v1/preview/tunnel')
                    }
                    if (prepared?.httpAuthorization.kind === 'Bearer') {
                      bearerToken = prepared.httpAuthorization.token
                    } else if (prepared?.httpAuthorization.kind === 'Dpop') {
                      dpopToken = prepared.httpAuthorization.accessToken
                    }
                  }
                  const created = await desktopPreviewTunnelApi.open({
                    environmentId: targetEnv,
                    remotePort: port,
                    ...(previewWsUrl ? { previewWsUrl } : {}),
                    ...(bearerToken ? { bearerToken } : {}),
                    ...(dpopToken ? { dpopToken } : {}),
                  })
                  setTunnels((prev) => [...prev.filter((t) => t.tunnelId !== created.tunnelId), created])
                })
              }}
              className="flex flex-wrap items-center gap-2"
            >
              <Select
                className="w-52 max-w-full"
                ariaLabel={zh ? '选择远程主机' : 'Select remote environment'}
                value={tunnelEnvId || remoteEntries[0]?.target.environmentId || ''}
                onChange={setTunnelEnvId}
                options={remoteEntries.map((e) => ({
                  value: e.target.environmentId,
                  label: e.target.label,
                }))}
                disabled={busy}
              />
              <Input
                className="w-28"
                type="number"
                min={1}
                max={65535}
                aria-label={zh ? '远程 localhost 端口' : 'Remote localhost port'}
                value={tunnelRemotePort}
                onChange={setTunnelRemotePort}
                disabled={busy}
              />
              <Button type="submit" size="sm" variant="primary" disabled={busy}>
                {zh ? '开启回环隧道' : 'Open preview tunnel'}
              </Button>
            </form>

            {tunnels.length > 0 && (
              <div className="mt-2.5 space-y-2">
                {tunnels.map((tunnel) => (
                  <div
                    key={tunnel.tunnelId}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2 text-xs"
                  >
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium text-[var(--text)]">
                        {tunnel.environmentLabel || tunnel.environmentId} : {tunnel.remotePort}
                      </span>
                      <code className="rounded bg-[var(--bg)] px-2 py-0.5 font-mono text-[11px] text-[var(--text)]">
                        SOCKS5 {tunnel.localSocksAddr}
                      </code>
                    </div>
                    <div className="flex items-center gap-2">
                      <Button
                        size="sm"
                        disabled={busy}
                        onClick={() =>
                          void runAction(async () => {
                            await api.chatWriteClipboardText(tunnel.localSocksAddr)
                            setCopiedTunnelId(tunnel.tunnelId)
                            window.setTimeout(() => setCopiedTunnelId(null), 1500)
                          })
                        }
                      >
                        {copiedTunnelId === tunnel.tunnelId ? (
                          <Check size={12} aria-hidden="true" />
                        ) : (
                          <Copy size={12} aria-hidden="true" />
                        )}
                        {zh ? '复制代理' : 'Copy SOCKS5'}
                      </Button>
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busy}
                        onClick={() =>
                          void runAction(async () => {
                            await desktopPreviewTunnelApi.close(tunnel.tunnelId)
                            setTunnels((prev) =>
                              prev.filter((t) => t.tunnelId !== tunnel.tunnelId),
                            )
                          })
                        }
                      >
                        {zh ? '关闭' : 'Close'}
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </SettingRow>
        </SettingsGroup>
      )}
    </div>
  )
}
