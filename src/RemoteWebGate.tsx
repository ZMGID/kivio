import { useEffect, useMemo, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { Cloud, KeyRound, LogOut } from 'lucide-react'
import {
  checkRemoteSession,
  installRemoteTauriBridge,
  logoutRemote,
  RemoteHttpError,
  type RemoteConnectionStatus,
} from './api/remoteBridge'
import { Button, IconButton } from './components/Button'
import {
  ConnectionBlockedError,
  ConnectionDiagnosisPanel,
  consumeWindowPairingFragment,
  createRegistrySessionSource,
  getSharedEnvironmentRegistry,
  isConnectionAttemptError,
  presentConnectionDiagnosis,
  useEnvironmentRuntimeSnapshot,
} from './environment-runtime/public/index'
import { Input } from './settings/public/controls'

const labels = {
  zh: {
    heading: '远程访问',
    description: '使用宿主机上的主口令、一次性配对码，或登录 Kivio Link 云账号连接远端主机。',
    modeDirect: '口令 / 配对码直连',
    modeCloud: 'Kivio Link 账号',
    credential: '访问口令或配对码',
    hostUrl: '目标主机地址（跨源选填）',
    device: '设备名称（可选）',
    defaultDevice: '浏览器',
    email: '邮箱',
    password: '密码',
    signIn: '登录',
    signInCloud: '登录 Kivio Link',
    signOut: '退出远程会话',
    verify: '正在检查会话…',
    signingIn: '正在连接…',
    denied: '口令、配对码或账号凭据无效，配对码也可能已过期。',
    limited: '尝试次数过多，请稍后重试。',
    unavailable: '无法连接宿主机，请检查下方诊断或稍后重试。',
    loading: '正在打开工作台…',
    failed: '无法加载工作台。请确认宿主机上的 Kivio 服务正在运行。',
    retry: '重新加载',
    logoutFailed: '退出失败，请重试。',
    connecting: '正在连接',
    connected: '已连接',
    reconnecting: '正在重连',
    pickHost: '选择要连接的远程主机：',
    connectHost: '进入工作台',
  },
  en: {
    heading: 'Remote access',
    description: 'Sign in with a host token, a 5-minute pairing code, or your Kivio Link account.',
    modeDirect: 'Direct token / code',
    modeCloud: 'Kivio Link account',
    credential: 'Access credential or pairing code',
    hostUrl: 'Host URL (optional for cross-origin)',
    device: 'Device name (optional)',
    defaultDevice: 'Browser',
    email: 'Email',
    password: 'Password',
    signIn: 'Sign in',
    signInCloud: 'Sign in to Kivio Link',
    signOut: 'Sign out of Remote Web',
    verify: 'Checking your session…',
    signingIn: 'Connecting…',
    denied: 'The credential or pairing code is invalid, or the code has expired.',
    limited: 'Too many attempts. Try again later.',
    unavailable: 'Could not reach the host. Check diagnostics below or try again shortly.',
    loading: 'Opening the workbench…',
    failed: 'Could not load the workbench. Check that Kivio is running on the host.',
    retry: 'Reload',
    logoutFailed: 'Could not sign out. Try again.',
    connecting: 'Connecting',
    connected: 'Connected',
    reconnecting: 'Reconnecting',
    pickHost: 'Choose an environment to open:',
    connectHost: 'Open workbench',
  },
}

type Stage = 'verify' | 'sign-in' | 'pick-env' | 'loading' | 'ready' | 'failed' | 'ended'

function describePairingError(cause: unknown, t: (typeof labels)['en']): string {
  if (cause instanceof RemoteHttpError) {
    return cause.status === 401 ? t.denied : cause.status === 429 ? t.limited : t.unavailable
  }
  if (isConnectionAttemptError(cause) && cause instanceof ConnectionBlockedError) {
    return cause.reason === 'authentication' || cause.httpStatus === 401 ? t.denied : cause.detail
  }
  return t.unavailable
}

export function RemoteWebGate({
  onAuthenticated,
  children,
}: {
  onAuthenticated: () => Promise<void>
  children: ReactNode
}) {
  const lang = navigator.language.startsWith('zh') ? 'zh' : 'en'
  const zh = lang === 'zh'
  const t = labels[lang]
  const registry = getSharedEnvironmentRegistry()
  const runtimeSnap = useEnvironmentRuntimeSnapshot(registry)

  const [pairedFragment] = useState(() => consumeWindowPairingFragment())
  const [stage, setStage] = useState<Stage>('verify')
  const [authTab, setAuthTab] = useState<'direct' | 'cloud'>('direct')
  const [status, setStatus] = useState<RemoteConnectionStatus>('connecting')
  const [credential, setCredential] = useState('')
  const [hostUrl, setHostUrl] = useState(() =>
    pairedFragment?.hostUrl && pairedFragment.hostUrl !== window.location.origin
      ? pairedFragment.hostUrl
      : '',
  )
  const [device, setDevice] = useState('')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [useRegistryTransport, setUseRegistryTransport] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const lifecycle = useRef<AbortController>()
  const sessionSource = useMemo(
    () => (useRegistryTransport ? createRegistrySessionSource(registry) : undefined),
    [registry, useRegistryTransport],
  )

  useEffect(() => {
    const lifetime = new AbortController()
    lifecycle.current = lifetime
    const signal = lifetime.signal
    void (async () => {
      try {
        await registry.start()
        if (signal.aborted) return

        if (pairedFragment?.secret) {
          const targetHost = pairedFragment.hostUrl || window.location.origin
          const entry = await registry.pairDirectEnvironment({
            httpBaseUrl: targetHost,
            pairingCode: pairedFragment.secret,
          })
          if (signal.aborted) return
          registry.setActiveEnvironment(entry.target.environmentId)
          setUseRegistryTransport(true)
          setStage('loading')
          return
        }

        if (registry.getSnapshot().entries.length > 0) {
          setUseRegistryTransport(true)
          setStage('loading')
          return
        }

        const valid = await checkRemoteSession(signal)
        if (signal.aborted) return
        setUseRegistryTransport(false)
        setStage(valid ? 'loading' : 'sign-in')
      } catch (cause) {
        if (!signal.aborted) {
          setError(describePairingError(cause, t))
          setStage('sign-in')
        }
      }
    })()
    return () => lifetime.abort()
  }, [pairedFragment, registry, t])

  const authenticated = stage === 'loading' || stage === 'ready' || stage === 'failed'
  useEffect(() => {
    if (!authenticated) return
    let active = true
    const stopBridge = installRemoteTauriBridge({
      onStatusChange: setStatus,
      onRevoked: () => {
        setStage('ended')
        window.location.reload()
      },
      ...(sessionSource ? { sessionSource } : {}),
    })
    void onAuthenticated().then(
      () => {
        if (active) setStage('ready')
      },
      (cause) => {
        if (!active) return
        if (isConnectionAttemptError(cause) && cause instanceof ConnectionBlockedError) {
          setError(describePairingError(cause, t))
          setStage(registry.getSnapshot().entries.length > 1 ? 'pick-env' : 'sign-in')
          return
        }
        setStage('failed')
      },
    )
    return () => {
      active = false
      queueMicrotask(stopBridge)
    }
  }, [authenticated, onAuthenticated, registry, sessionSource, t])

  async function signInDirect(event: FormEvent) {
    event.preventDefault()
    if (busy || !credential.trim()) return
    setBusy(true)
    setError('')
    try {
      const targetOrigin = hostUrl.trim() || window.location.origin
      const entry = await registry.pairDirectEnvironment({
        httpBaseUrl: targetOrigin,
        pairingCode: credential.trim(),
      })
      registry.setActiveEnvironment(entry.target.environmentId)
      setUseRegistryTransport(true)
      setCredential('')
      setStage('loading')
    } catch (cause) {
      setError(describePairingError(cause, t))
    } finally {
      setBusy(false)
    }
  }

  async function signInCloud(event: FormEvent) {
    event.preventDefault()
    if (busy || !email.trim() || !password) return
    setBusy(true)
    setError('')
    try {
      await registry.signInKivioLink({ email: email.trim(), password })
      setPassword('')
      setStage('pick-env')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : t.denied)
    } finally {
      setBusy(false)
    }
  }

  function openEnvironmentFromPicker(environmentId: string) {
    registry.setActiveEnvironment(environmentId)
    const supState = registry.getSupervisor(environmentId)?.getState()
    if (supState?.phase !== 'connected' && supState?.phase !== 'connecting') {
      registry.retryEnvironment(environmentId)
    }
    setUseRegistryTransport(true)
    setStage('loading')
  }

  async function signOut() {
    setBusy(true)
    setError('')
    try {
      if (useRegistryTransport) {
        for (const entry of [...registry.getSnapshot().entries]) {
          await registry.removeEnvironment(entry.target.environmentId).catch(() => {})
        }
        await registry.signOutKivioLink().catch(() => {})
      } else {
        await logoutRemote()
      }
      setStage('ended')
      window.location.reload()
    } catch {
      setError(t.logoutFailed)
      setBusy(false)
    }
  }

  return (
    <>
      {stage === 'ready' ? (
        children
      ) : (
        <div className="remote-web-login custom-scrollbar" lang={lang}>
          <main className="remote-web-login-card">
            <header>
              <img alt="" src="/icon.png" width={36} height={36} />
              <h1>
                Kivio · {t.heading}
              </h1>
            </header>

            {stage === 'sign-in' ? (
              <div className="space-y-3">
                <div className="flex gap-2" role="tablist">
                  <Button
                    size="sm"
                    variant={authTab === 'direct' ? 'primary' : 'default'}
                    onClick={() => {
                      setAuthTab('direct')
                      setError('')
                    }}
                  >
                    <KeyRound size={13} aria-hidden="true" />
                    {t.modeDirect}
                  </Button>
                  <Button
                    size="sm"
                    variant={authTab === 'cloud' ? 'primary' : 'default'}
                    onClick={() => {
                      setAuthTab('cloud')
                      setError('')
                    }}
                  >
                    <Cloud size={13} aria-hidden="true" />
                    {t.modeCloud}
                  </Button>
                </div>

                {authTab === 'direct' ? (
                  <form onSubmit={signInDirect}>
                    <p>{t.description}</p>
                    <label>
                      {t.credential}
                      <Input
                        type="password"
                        autoComplete="current-password"
                        required
                        value={credential}
                        onChange={setCredential}
                        disabled={busy}
                      />
                    </label>
                    <label>
                      {t.hostUrl}
                      <Input
                        autoComplete="url"
                        placeholder="https://..."
                        value={hostUrl}
                        onChange={setHostUrl}
                        disabled={busy}
                      />
                    </label>
                    <label>
                      {t.device}
                      <Input
                        autoComplete="off"
                        maxLength={120}
                        value={device}
                        onChange={setDevice}
                        disabled={busy}
                      />
                    </label>
                    {error && (
                      <p role="alert" className="remote-web-error">
                        {error}
                      </p>
                    )}
                    <Button
                      type="submit"
                      variant="primary"
                      fullWidth
                      disabled={busy || !credential.trim()}
                    >
                      {busy ? t.signingIn : t.signIn}
                    </Button>
                  </form>
                ) : (
                  <form onSubmit={signInCloud}>
                    <p>{t.description}</p>
                    <label>
                      {t.email}
                      <Input
                        type="email"
                        autoComplete="email"
                        required
                        value={email}
                        onChange={setEmail}
                        disabled={busy}
                      />
                    </label>
                    <label>
                      {t.password}
                      <Input
                        type="password"
                        autoComplete="current-password"
                        required
                        value={password}
                        onChange={setPassword}
                        disabled={busy}
                      />
                    </label>
                    {error && (
                      <p role="alert" className="remote-web-error">
                        {error}
                      </p>
                    )}
                    <Button
                      type="submit"
                      variant="primary"
                      fullWidth
                      disabled={busy || !email.trim() || !password}
                    >
                      {busy ? t.signingIn : t.signInCloud}
                    </Button>
                  </form>
                )}
              </div>
            ) : stage === 'pick-env' ? (
              <div className="space-y-3">
                <p className="text-xs text-[var(--text-muted)]">{t.pickHost}</p>
                {runtimeSnap.entries.map((entry) => {
                  const envId = entry.target.environmentId
                  const envState = runtimeSnap.states[envId]
                  const cloudStatus = runtimeSnap.cloudEnvironments.find(
                    (c) => c.environmentId === envId,
                  )
                  const diagnosis = envState
                    ? presentConnectionDiagnosis({
                        hostLabel: entry.target.label,
                        state: envState,
                        via: entry.target.kind === 'KivioLink' ? 'relay' : 'direct',
                        relayStatus: cloudStatus,
                        zh,
                      })
                    : null
                  return (
                    <div
                      key={envId}
                      className="space-y-2 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-medium text-[var(--text)]">{entry.target.label}</span>
                        <Button
                          size="sm"
                          variant="primary"
                          onClick={() => openEnvironmentFromPicker(envId)}
                        >
                          {t.connectHost}
                        </Button>
                      </div>
                      {diagnosis && (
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
              </div>
            ) : stage === 'failed' ? (
              <div className="remote-web-login-retry">
                <p role="alert">{t.failed}</p>
                <div className="flex flex-wrap gap-2">
                  <Button onClick={() => window.location.reload()}>{t.retry}</Button>
                  {useRegistryTransport && (
                    <Button variant="ghost" onClick={() => void signOut()}>
                      {t.signOut}
                    </Button>
                  )}
                </div>
              </div>
            ) : (
              <div className="space-y-3">
                <p role="status">{stage === 'loading' ? t.loading : t.verify}</p>
                {stage === 'loading' && useRegistryTransport && (() => {
                  const activeEntry = runtimeSnap.entries.find(
                    (e) => e.target.environmentId === runtimeSnap.activeEnvironmentId,
                  )
                  const activeState = runtimeSnap.states[runtimeSnap.activeEnvironmentId]
                  if (!activeEntry || !activeState || activeState.phase === 'connected') return null
                  const cloudStatus = runtimeSnap.cloudEnvironments.find(
                    (c) => c.environmentId === activeEntry.target.environmentId,
                  )
                  const diagnosis = presentConnectionDiagnosis({
                    hostLabel: activeEntry.target.label,
                    state: activeState,
                    via: activeEntry.target.kind === 'KivioLink' ? 'relay' : 'direct',
                    relayStatus: cloudStatus,
                    zh,
                  })
                  return (
                    <div className="space-y-2">
                      {diagnosis && (
                        <ConnectionDiagnosisPanel
                          hostLabel={activeEntry.target.label}
                          diagnosis={diagnosis}
                          zh={zh}
                          onRetry={() => registry.retryEnvironment(activeEntry.target.environmentId)}
                        />
                      )}
                      {runtimeSnap.entries.length > 1 && (
                        <Button size="sm" variant="ghost" onClick={() => setStage('pick-env')}>
                          {t.pickHost}
                        </Button>
                      )}
                    </div>
                  )
                })()}
              </div>
            )}
          </main>
        </div>
      )}
      {authenticated && (
        <aside className="remote-web-status" aria-label={t.heading} lang={lang}>
          {error && (
            <span role="alert" className="remote-web-error">
              {error}
            </span>
          )}
          <span role="status">
            <i data-status={status} aria-hidden="true" />
            <span className="remote-web-status-label">{t[status]}</span>
          </span>
          <IconButton
            label={t.signOut}
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => {
              void signOut()
            }}
          >
            <LogOut size={14} aria-hidden="true" />
          </IconButton>
        </aside>
      )}
    </>
  )
}
