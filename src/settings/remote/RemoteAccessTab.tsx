import { useEffect, useId, useState } from 'react'
import { AlertTriangle, Check, Copy, Globe, KeyRound, Laptop, MonitorSmartphone, QrCode, RefreshCw, Terminal, Wifi } from 'lucide-react'
import {
  remoteWebCreatePairing,
  remoteWebResetMasterToken,
  remoteWebRevealMasterToken,
  remoteWebRevokeSession,
  remoteWebSnapshot,
  remoteWebUpdateConfig,
  subscribeRemoteWebChanged,
  type RemoteWebConfig,
  type RemoteWebPairingInfo,
  type RemoteWebSnapshot,
} from '../../api/remoteWebContracts'
import { api } from '../../api/tauri'
import { OperationNotice } from '../../components/AppNotice'
import { Button } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { SettingRow, SettingsGroup } from '../components'
import { Input, Select, Toggle } from '../public/controls'
import { KivioLinkEnvironmentsSection } from './KivioLinkEnvironmentsSection'

function StatusBadge({ active, children }: { active: boolean; children: string }) {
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

function CopyValue({
  value,
  copyLabel,
  copiedLabel,
  recentlyCopied,
  disabled,
  onCopy,
}: {
  value: string
  copyLabel: string
  copiedLabel: string
  recentlyCopied: boolean
  disabled: boolean
  onCopy: () => void
}) {
  return (
    <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2">
      <code className="min-w-0 grow basis-48 wrap-anywhere bg-transparent p-0 font-mono text-xs text-[var(--text)]">
        {value}
      </code>
      <Button size="sm" disabled={disabled} onClick={onCopy}>
        {recentlyCopied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
        {recentlyCopied ? copiedLabel : copyLabel}
      </Button>
    </div>
  )
}

function formatCountdown(remainingMs: number): string {
  const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000))
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  return `${minutes}:${String(seconds).padStart(2, '0')}`
}

export function RemoteAccessTab({ lang }: { lang: Lang }) {
  const zh = lang === 'zh'
  const [snapshot, setSnapshot] = useState<RemoteWebSnapshot | null>(null)
  const [loadFailed, setLoadFailed] = useState(false)
  const [loadAttempt, setLoadAttempt] = useState(0)
  const [busy, setBusy] = useState(false)
  const [copiedKey, setCopiedKey] = useState<string | null>(null)
  const [portDraft, setPortDraft] = useState<string | null>(null)
  const [hostDraft, setHostDraft] = useState<string | null>(null)
  const [preferredBase, setPreferredBase] = useState('')
  const [pairing, setPairing] = useState<{ info: RemoteWebPairingInfo; scope: string } | null>(null)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const portErrorId = useId()

  useEffect(() => {
    let active = true
    let receivedEvent = false
    let unsubscribe: (() => void) | undefined

    async function load() {
      try {
        unsubscribe = await subscribeRemoteWebChanged(next => {
          if (!active) return
          receivedEvent = true
          setSnapshot(next)
        })
        if (!active) {
          unsubscribe()
          return
        }
      } catch (error) {
        if (!active) return
        notifyError(String(error))
      }

      try {
        const next = await remoteWebSnapshot()
        if (active && !receivedEvent) setSnapshot(next)
      } catch (error) {
        if (!active || receivedEvent) return
        setLoadFailed(true)
        notifyError(String(error))
      }
    }

    void load()
    return () => {
      active = false
      unsubscribe?.()
    }
  }, [loadAttempt])

  useEffect(() => {
    if (!pairing) return
    const remaining = Math.max(0, pairing.info.expiresAt - Date.now())
    const expireTimer = window.setTimeout(() => setPairing(null), remaining)
    const tickTimer = window.setInterval(() => setNowMs(Date.now()), 1000)
    return () => {
      window.clearTimeout(expireTimer)
      window.clearInterval(tickTimer)
    }
  }, [pairing])

  useEffect(() => {
    if (!copiedKey) return
    const timer = window.setTimeout(() => setCopiedKey(null), 1800)
    return () => window.clearTimeout(timer)
  }, [copiedKey])

  async function run(action: () => Promise<void>) {
    if (busy) return
    setBusy(true)
    try {
      await action()
    } catch (error) {
      notifyError(String(error))
    } finally {
      setBusy(false)
    }
  }

  async function copy(key: string, value: string) {
    await api.chatWriteClipboardText(value)
    setCopiedKey(key)
  }

  if (!snapshot) {
    return loadFailed
      ? (
        <Button onClick={() => { setLoadFailed(false); setLoadAttempt(attempt => attempt + 1) }}>
          {zh ? '重新加载远程访问设置' : 'Reload remote access settings'}
        </Button>
      )
      : <p role="status" className="kv-row-desc">{zh ? '正在加载远程访问设置…' : 'Loading remote access settings…'}</p>
  }

  const { config, network } = snapshot
  const portValue = portDraft ?? String(config.port)
  const port = Number(portValue)
  const portInvalid = !Number.isInteger(port) || port < 1024 || port > 65535
  const hostHint = hostDraft ?? config.sshHostHint
  const enableLabel = zh ? '启用远程网页服务' : 'Enable Remote Web Service'
  const autoStartLabel = zh ? '应用启动时自动开启' : 'Auto-start on app launch'
  const bindLabel = zh ? '绑定模式' : 'Bind mode'
  const portLabel = zh ? '端口' : 'Port'
  const hostLabel = zh ? 'SSH 主机（选填）' : 'SSH host hint (optional)'
  const pairingLabel = zh ? '配对地址' : 'Pairing address'
  const resetLabel = zh ? '重置口令并让所有设备下线' : 'Reset Token & Sign Out All'
  const copiedText = zh ? '已复制' : 'Copied'
  const bindOptions = [
    { value: 'loopback', label: zh ? '仅本机与 SSH 隧道（推荐）' : 'Local and SSH tunnels (recommended)' },
    { value: 'lan', label: zh ? '局域网 / Tailscale' : 'LAN / Tailscale' },
  ]
  const lanPairingUrls = config.bindMode === 'lan' ? network.lanUrls : []
  const pairingBase = lanPairingUrls.includes(preferredBase) || preferredBase === network.localUrl ? preferredBase : ''
  const pairingScope = `${config.bindMode}:${config.port}:${snapshot.masterTokenMasked}`
  const activePairing = pairing?.scope === pairingScope ? pairing.info : null
  const dateTime = new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en', { dateStyle: 'medium', timeStyle: 'short' })
  const expiryTime = new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en', { timeStyle: 'medium' })
  const onlineCount = snapshot.sessions.filter(item => item.online).length

  async function updateConfig(patch: Partial<RemoteWebConfig>) {
    setSnapshot(await remoteWebUpdateConfig({ ...config, ...patch }))
  }

  return (
    <div className="space-y-4">
      <OperationNotice tone="success" duration={1800} message={copiedKey ? (zh ? '已复制到剪贴板' : 'Copied to clipboard') : null} />

      {/* 1. 服务总览卡片：一眼看懂运行态、连接数与主开关 */}
      <section className="rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex min-w-0 items-start gap-3">
            <div
              className={`mt-0.5 grid size-9 shrink-0 place-items-center rounded-lg border ${
                snapshot.running
                  ? 'border-[var(--success)]/25 bg-[var(--success-soft)] text-[var(--success)]'
                  : 'border-[var(--border)] bg-[var(--bg)] text-[var(--text-muted)]'
              }`}
              aria-hidden="true"
            >
              {config.bindMode === 'lan' ? <Wifi size={17} strokeWidth={1.8} /> : <Globe size={17} strokeWidth={1.8} />}
            </div>
            <div className="min-w-0 space-y-1">
              <div role="status" className="flex flex-wrap items-center gap-2">
                <span className="text-[14px] font-semibold text-[var(--text)]">{enableLabel}</span>
                <StatusBadge active={snapshot.running}>
                  {snapshot.running ? (zh ? '运行中' : 'Running') : (zh ? '已停止' : 'Stopped')}
                </StatusBadge>
              </div>
              <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-xs text-[var(--text-muted)]">
                {snapshot.running ? (
                  <>
                    {snapshot.boundAddr && (
                      <code className="rounded bg-[var(--bg)] px-1.5 py-0.5 font-mono text-[11.5px] text-[var(--text)]">
                        {snapshot.boundAddr}
                      </code>
                    )}
                    <span>
                      {zh ? `${snapshot.activeWsCount} 个 WebSocket 连接` : `${snapshot.activeWsCount} WebSocket connections`}
                    </span>
                    <span className="text-[var(--text-faint)]">·</span>
                    <span>{zh ? '关闭主窗口后网关会保持后台在线' : 'Stays active when the main window closes'}</span>
                  </>
                ) : (
                  <span>
                    {zh
                      ? '开启后可从手机、平板或其他电脑浏览器安全操作本机对话与工具。'
                      : 'Turn on to securely control chats and tools from a phone, tablet, or another browser.'}
                  </span>
                )}
              </div>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2.5">
            {config.enabled && !snapshot.running && (
              <Button size="sm" disabled={busy} onClick={() => void run(() => updateConfig({}))}>
                {zh ? '启动服务' : 'Start service'}
              </Button>
            )}
            <Toggle
              checked={config.enabled}
              ariaLabel={enableLabel}
              disabled={busy}
              onChange={enabled => void run(() => updateConfig({ enabled }))}
            />
          </div>
        </div>

        {snapshot.lastError && (
          <p role="alert" className="mt-3 wrap-anywhere rounded-lg bg-danger-soft px-3 py-2 text-xs text-danger">
            {snapshot.lastError}
          </p>
        )}
      </section>

      {/* 2. 手机快速配对前置：扫码即连 */}
      <SettingsGroup title={zh ? '快速配对（手机 / 浏览器）' : 'Quick pairing (Phone / Browser)'}>
        {config.bindMode === 'loopback' && network.lanUrls.length > 0 && (
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2 text-xs text-[var(--text-muted)]">
            <span>
              {zh
                ? '当前为仅本机/SSH 模式。如需同一 Wi-Fi 下的手机直接扫码访问，请切换到局域网 / Tailscale 模式。'
                : 'Currently local/SSH only. Switch to LAN / Tailscale to let a phone on the same Wi-Fi scan and connect directly.'}
            </span>
            <Button size="sm" disabled={busy} onClick={() => void run(() => updateConfig({ bindMode: 'lan' }))}>
              {zh ? '切换为局域网直连' : 'Switch to LAN'}
            </Button>
          </div>
        )}

        <SettingRow
          stack
          label={zh ? '一次性配对' : 'One-time pairing'}
          description={zh
            ? '生成 5 分钟有效的单次配对二维码或链接，扫码即可完成登录，无需手动输入主口令。'
            : 'Generate a single-use QR code or link valid for 5 minutes to sign in without typing the master token.'}
        >
          <div className="flex flex-wrap items-center gap-2">
            {lanPairingUrls.length > 0 && (
              <Select
                className="w-60 max-w-full"
                ariaLabel={pairingLabel}
                disabled={busy}
                value={pairingBase}
                onChange={setPreferredBase}
                options={[
                  { value: '', label: zh ? '自动选择地址' : 'Automatic address' },
                  ...lanPairingUrls.map(url => ({ value: url, label: url })),
                  { value: network.localUrl, label: `${zh ? '本机 / SSH' : 'Local / SSH'} · ${network.localUrl}` },
                ]}
              />
            )}
            <Button
              variant="primary"
              disabled={busy}
              onClick={() => void run(async () => {
                const info = await remoteWebCreatePairing(lanPairingUrls.length > 0 && pairingBase ? pairingBase : undefined)
                setNowMs(Date.now())
                setPairing({ info, scope: pairingScope })
              })}
            >
              {activePairing ? <RefreshCw size={14} aria-hidden="true" /> : <QrCode size={14} aria-hidden="true" />}
              {zh ? '生成配对二维码（5 分钟）' : 'Generate Pairing QR (5 min)'}
            </Button>
          </div>

          {activePairing && (
            <div className="mt-3 flex flex-wrap items-center gap-4 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3.5">
              <div className="shrink-0 rounded-lg border border-[var(--border)] bg-white p-2 shadow-2xs">
                <img
                  className="size-36 block"
                  width={144}
                  height={144}
                  alt={zh ? '配对二维码' : 'Pairing QR code'}
                  src={`data:image/svg+xml,${encodeURIComponent(activePairing.qrSvg)}`}
                />
              </div>
              <div className="min-w-0 grow basis-56 space-y-2.5">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="text-xs text-[var(--text-muted)]">{zh ? '配对码' : 'Pairing code'}</span>
                  <code className="rounded-md border border-[var(--border)] bg-[var(--bg)] px-2 py-0.5 font-mono text-xs font-semibold text-[var(--text)]">
                    {activePairing.code}
                  </code>
                  <span className="rounded-full bg-[var(--bg-pill)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-muted)]">
                    {formatCountdown(activePairing.expiresAt - nowMs)}
                  </span>
                </div>
                <p className="kv-row-desc">
                  {zh ? '到期时间' : 'Expires at'}{' '}
                  <time dateTime={new Date(activePairing.expiresAt).toISOString()}>
                    {expiryTime.format(activePairing.expiresAt)}
                  </time>
                </p>
                <CopyValue
                  value={activePairing.pairingUrl}
                  copyLabel={zh ? '复制配对链接' : 'Copy Pairing Link'}
                  copiedLabel={copiedText}
                  recentlyCopied={copiedKey === 'pairing-url'}
                  disabled={busy}
                  onCopy={() => void run(() => copy('pairing-url', activePairing.pairingUrl))}
                />
              </div>
            </div>
          )}
        </SettingRow>
      </SettingsGroup>

      {/* 3. 网络与绑定配置 */}
      <SettingsGroup title={zh ? '服务与绑定' : 'Service and binding'}>
        <SettingRow
          label={bindLabel}
          description={config.bindMode === 'loopback'
            ? (zh ? '监听 127.0.0.1，适用于本机和 SSH 端口转发。' : 'Listens on 127.0.0.1 for local access and SSH forwarding.')
            : (zh ? '监听 0.0.0.0，允许同一 Wi-Fi 局域网与 Tailscale 设备直连。' : 'Listens on 0.0.0.0 for LAN and Tailscale connections.')}
        >
          <Select
            className="w-60 max-w-full"
            ariaLabel={bindLabel}
            options={bindOptions}
            value={config.bindMode}
            disabled={busy}
            onChange={bindMode => {
              if ((bindMode === 'loopback' || bindMode === 'lan') && bindMode !== config.bindMode) {
                void run(() => updateConfig({ bindMode }))
              }
            }}
          />
        </SettingRow>
        {config.bindMode === 'lan' && (
          <div
            role="note"
            className="flex items-start gap-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-warning"
          >
            <AlertTriangle size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
            <span>
              {zh
                ? '安全提示：0.0.0.0 会以明文 HTTP 在局域网暴露服务，且已登录的远程网页会话可查看与修改应用设置（含模型密钥）。请仅在可信网络中使用，并优先通过 Tailscale、HTTPS 反向代理或 SSH 隧道加密访问。'
                : 'Security notice: 0.0.0.0 serves plaintext HTTP on your local network, and signed-in Remote Web sessions can view and edit app settings (including provider keys). Use only on trusted networks and prefer Tailscale, an HTTPS reverse proxy, or an SSH tunnel.'}
            </span>
          </div>
        )}
        <SettingRow label={portLabel} description={zh ? '默认端口 3773（1024–65535）' : 'Default port 3773 (1024–65535)'}>
          <form
            noValidate
            onSubmit={event => {
              event.preventDefault()
              if (portInvalid || port === config.port) return
              void run(async () => { await updateConfig({ port }); setPortDraft(null) })
            }}
            className="flex flex-col gap-1"
          >
            <div className="flex items-center gap-2">
              <Input
                className="w-24"
                aria-label={portLabel}
                aria-invalid={portInvalid || undefined}
                aria-describedby={portInvalid ? portErrorId : undefined}
                value={portValue}
                onChange={setPortDraft}
                type="number"
                min={1024}
                max={65535}
                disabled={busy}
              />
              <Button type="submit" variant="primary" disabled={busy || portInvalid || port === config.port}>
                {zh ? '应用端口' : 'Apply port'}
              </Button>
            </div>
            {portInvalid && (
              <p className="kv-inline-error" id={portErrorId} role="alert">
                {zh ? '请输入 1024–65535 之间的整数。' : 'Enter a whole number from 1024 to 65535.'}
              </p>
            )}
          </form>
        </SettingRow>
        <SettingRow
          label={autoStartLabel}
          description={zh ? '每次打开桌面应用时自动启动远程网页网关。' : 'Start the Remote Web gateway automatically when the desktop app opens.'}
        >
          <Toggle
            checked={config.autoStart}
            ariaLabel={autoStartLabel}
            disabled={busy}
            onChange={autoStart => void run(() => updateConfig({ autoStart }))}
          />
        </SettingRow>
      </SettingsGroup>

      {/* 4. 访问地址与 SSH 隧道 */}
      <SettingsGroup title={zh ? 'SSH 隧道与访问地址' : 'SSH tunnel and access URLs'}>
        {(config.bindMode === 'lan' || network.lanUrls.length > 0) && (
          <SettingRow
            stack
            label={
              <span className="inline-flex items-center gap-1.5">
                <Wifi size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
                {zh ? '局域网 / Tailscale 地址' : 'LAN / Tailscale URLs'}
              </span>
            }
            description={config.bindMode === 'loopback'
              ? (zh ? '直连需要切换到局域网 / Tailscale 绑定。' : 'Direct access requires LAN / Tailscale binding.')
              : (zh ? '手机或平板连接同一 Wi-Fi / Tailscale 后，在浏览器直接打开以下地址。' : 'Open any URL below from a phone or tablet on the same Wi-Fi or Tailscale network.')}
          >
            <div className="space-y-2">
              {network.lanUrls.map(url => (
                <CopyValue
                  key={url}
                  value={url}
                  copyLabel={zh ? '复制地址' : 'Copy URL'}
                  copiedLabel={copiedText}
                  recentlyCopied={copiedKey === `lan:${url}`}
                  disabled={busy}
                  onCopy={() => void run(() => copy(`lan:${url}`, url))}
                />
              ))}
              {network.lanUrls.length === 0 && (
                <p className="kv-row-desc">{zh ? '未检测到可用地址。' : 'No addresses detected.'}</p>
              )}
            </div>
          </SettingRow>
        )}

        <SettingRow
          stack
          label={
            <span className="inline-flex items-center gap-1.5">
              <Terminal size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
              {zh ? 'SSH 隧道命令' : 'SSH tunnel command'}
            </span>
          }
          description={zh
            ? '在要访问本机的远端电脑上运行此命令，然后打开下面的本机地址。'
            : 'Run this command on the device you are connecting from, then open the local URL below.'}
        >
          <CopyValue
            value={network.sshCommand}
            copyLabel={zh ? '复制命令' : 'Copy command'}
            copiedLabel={copiedText}
            recentlyCopied={copiedKey === 'ssh-cmd'}
            disabled={busy}
            onCopy={() => void run(() => copy('ssh-cmd', network.sshCommand))}
          />
        </SettingRow>

        <SettingRow
          stack
          label={
            <span className="inline-flex items-center gap-1.5">
              <Laptop size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
              {zh ? '本机与 SSH 隧道地址' : 'Local and SSH tunnel URL'}
            </span>
          }
        >
          <CopyValue
            value={network.localUrl}
            copyLabel={zh ? '复制地址' : 'Copy URL'}
            copiedLabel={copiedText}
            recentlyCopied={copiedKey === 'local-url'}
            disabled={busy}
            onCopy={() => void run(() => copy('local-url', network.localUrl))}
          />
        </SettingRow>

        <SettingRow label={hostLabel} description={zh ? '留空时自动选用本机的 SSH 目标。' : 'Leave blank to use the detected SSH destination.'}>
          <form
            onSubmit={event => {
              event.preventDefault()
              if (hostHint.trim() === config.sshHostHint) return
              void run(async () => { await updateConfig({ sshHostHint: hostHint }); setHostDraft(null) })
            }}
            className="flex min-w-0 flex-wrap items-center gap-2"
          >
            <Input
              className="w-44 max-w-full"
              aria-label={hostLabel}
              value={hostHint}
              onChange={setHostDraft}
              mono
              placeholder="my-mac"
              autoComplete="off"
              spellCheck={false}
              disabled={busy}
            />
            <Button type="submit" disabled={busy || hostHint.trim() === config.sshHostHint}>
              {zh ? '保存主机' : 'Save host'}
            </Button>
          </form>
        </SettingRow>
      </SettingsGroup>

      {/* 5. 已连接设备 */}
      <SettingsGroup
        title={
          snapshot.sessions.length > 0
            ? (zh ? `已连接设备（${onlineCount}/${snapshot.sessions.length} 在线）` : `Connected devices (${onlineCount}/${snapshot.sessions.length} online)`)
            : (zh ? '已连接设备' : 'Connected devices')
        }
      >
        {snapshot.sessions.length === 0 && (
          <div className="kv-group-empty">
            <MonitorSmartphone size={21} aria-hidden="true" />
            <p>{zh ? '还没有设备配对。' : 'No devices have paired yet.'}</p>
          </div>
        )}
        {snapshot.sessions.map(session => (
          <SettingRow
            key={session.sessionId}
            label={
              <span className="flex flex-wrap items-center gap-2">
                <MonitorSmartphone size={14} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
                <span className="font-medium wrap-anywhere">{session.deviceLabel}</span>
                <StatusBadge active={session.online}>
                  {session.online ? (zh ? '在线' : 'Online') : (zh ? '离线' : 'Offline')}
                </StatusBadge>
              </span>
            }
            description={[
              session.remoteAddr,
              `${zh ? '最近活跃' : 'Last active'} ${dateTime.format(session.lastSeenAt)}`,
              `${zh ? '到期' : 'Expires'} ${dateTime.format(session.expiresAt)}`,
            ].join(' · ')}
          >
            <Button
              size="sm"
              variant="danger"
              disabled={busy}
              aria-label={zh ? `踢出 ${session.deviceLabel}` : `Revoke ${session.deviceLabel}`}
              onClick={() => void run(async () => setSnapshot(await remoteWebRevokeSession(session.sessionId)))}
            >
              {zh ? '踢出' : 'Revoke'}
            </Button>
          </SettingRow>
        ))}
      </SettingsGroup>

      {/* 6. 主访问口令与安全操作 */}
      <SettingsGroup title={zh ? '安全与主访问口令' : 'Security and master token'}>
        <SettingRow
          stack
          label={
            <span className="inline-flex items-center gap-1.5">
              <KeyRound size={14} className="text-[var(--text-muted)]" aria-hidden="true" />
              {zh ? '主访问口令' : 'Master access token'}
            </span>
          }
          description={zh
            ? '仅在无法扫码时用于手动登录；重置后当前所有已登录设备会立即下线。'
            : 'Used for manual sign-in when QR pairing is unavailable. Resetting immediately signs out all devices.'}
        >
          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2">
            <code className="mr-auto bg-transparent p-0 font-mono text-xs text-[var(--text)]">
              {snapshot.masterTokenMasked}
            </code>
            <Button
              size="sm"
              disabled={busy}
              onClick={() => void run(async () => copy('master-token', await remoteWebRevealMasterToken()))}
            >
              {copiedKey === 'master-token' ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
              {zh ? '复制口令' : 'Copy Token'}
            </Button>
            <Button
              size="sm"
              variant="danger"
              disabled={busy}
              onClick={() => void run(async () => {
                if (!await confirmDialog({
                  title: resetLabel,
                  message: zh
                    ? '当前口令和配对链接将失效，所有设备都需要重新登录。'
                    : 'This invalidates the current token and pairing links. All devices will need to sign in again.',
                  confirmLabel: resetLabel,
                  danger: true,
                })) return
                setSnapshot(await remoteWebResetMasterToken())
                setPairing(null)
              })}
            >
              {resetLabel}
            </Button>
          </div>
        </SettingRow>
      </SettingsGroup>

      {/* 7. Kivio Link 云穿透、多环境路由管理、设备审批、负载均衡与四跳诊断 */}
      <KivioLinkEnvironmentsSection lang={lang} />
    </div>
  )
}
