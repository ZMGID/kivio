import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react'
import { LogOut } from 'lucide-react'
import {
  checkRemoteSession, installRemoteTauriBridge, loginRemote, logoutRemote,
  RemoteHttpError, takeRemotePairingCode, type RemoteConnectionStatus,
} from './api/remoteBridge'
import { Button, IconButton } from './components/Button'
import { Input } from './settings/public/controls'

const labels = {
  zh: {
    heading: '远程访问', description: '使用宿主机上的主口令或一次性配对码登录。',
    credential: '访问口令', device: '设备名称（可选）', defaultDevice: '浏览器', signIn: '登录',
    signOut: '退出远程会话', verify: '正在检查会话…', signingIn: '正在登录…',
    denied: '口令或配对码无效，配对码也可能已过期。',
    limited: '尝试次数过多，请稍后重试。', unavailable: '无法连接宿主机，请稍后重试。',
    loading: '正在打开工作台…', failed: '无法加载工作台。请确认宿主机上的应用窗口已打开。',
    retry: '重新加载', logoutFailed: '退出失败，请重试。',
    connecting: '正在连接', connected: '已连接', reconnecting: '正在重连',
  },
  en: {
    heading: 'Remote access', description: 'Sign in with the master token or a one-time pairing code from the host.',
    credential: 'Access credential', device: 'Device name (optional)', defaultDevice: 'Browser', signIn: 'Sign in',
    signOut: 'Sign out of Remote Web', verify: 'Checking your session…', signingIn: 'Signing in…',
    denied: 'The token or pairing code is invalid, or the code has expired.',
    limited: 'Too many attempts. Try again later.', unavailable: 'Could not reach the host. Try again shortly.',
    loading: 'Opening the workbench…', failed: 'Could not load the workbench. Check that a Kivio window is open on the host.',
    retry: 'Reload', logoutFailed: 'Could not sign out. Try again.',
    connecting: 'Connecting', connected: 'Connected', reconnecting: 'Reconnecting',
  },
}

type Stage = 'verify' | 'sign-in' | 'loading' | 'ready' | 'failed' | 'ended'

export function RemoteWebGate({ onAuthenticated, children }: {
  onAuthenticated: () => Promise<void>
  children: ReactNode
}) {
  const lang = navigator.language.startsWith('zh') ? 'zh' : 'en'
  const t = labels[lang]
  const [pair] = useState(takeRemotePairingCode)
  const [stage, setStage] = useState<Stage>('verify')
  const [status, setStatus] = useState<RemoteConnectionStatus>('connecting')
  const [credential, setCredential] = useState('')
  const [device, setDevice] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const lifecycle = useRef<AbortController>()

  useEffect(() => {
    const lifetime = new AbortController()
    lifecycle.current = lifetime
    const signal = lifetime.signal
    void (async () => {
      try {
        const valid = await checkRemoteSession(signal)
        if (signal.aborted) return
        if (!valid && pair) await loginRemote(pair, t.defaultDevice, signal)
        if (!signal.aborted) setStage(valid || pair ? 'loading' : 'sign-in')
      } catch (cause) {
        if (!signal.aborted) {
          setError(cause instanceof RemoteHttpError && cause.status === 401 ? t.denied
            : cause instanceof RemoteHttpError && cause.status === 429 ? t.limited : t.unavailable)
          setStage('sign-in')
        }
      }
    })()
    return () => lifetime.abort()
  }, [pair, t])

  const authenticated = stage === 'loading' || stage === 'ready' || stage === 'failed'
  useEffect(() => {
    if (!authenticated) return
    let active = true
    const stopBridge = installRemoteTauriBridge({
      onStatusChange: setStatus,
      onRevoked: () => {
        // A fresh document also clears the workbench's module-level caches.
        setStage('ended')
        window.location.reload()
      },
    })
    void onAuthenticated().then(
      () => { if (active) setStage('ready') },
      () => { if (active) setStage('failed') },
    )
    return () => {
      active = false
      queueMicrotask(stopBridge)
    }
  }, [authenticated, onAuthenticated])

  async function signIn(event: FormEvent) {
    event.preventDefault()
    if (busy || !credential.trim()) return
    setBusy(true)
    setError('')
    try {
      await loginRemote(credential.trim(), device.trim() || t.defaultDevice, lifecycle.current?.signal)
      setCredential('')
      setStage('loading')
    } catch (cause) {
      setError(cause instanceof RemoteHttpError && cause.status === 401 ? t.denied
        : cause instanceof RemoteHttpError && cause.status === 429 ? t.limited : t.unavailable)
    } finally {
      setBusy(false)
    }
  }

  async function signOut() {
    setBusy(true)
    setError('')
    try {
      await logoutRemote()
      setStage('ended')
      window.location.reload()
    } catch {
      setError(t.logoutFailed)
      setBusy(false)
    }
  }

  return <>
    {stage === 'ready' ? children : (
      <div className="remote-web-login custom-scrollbar" lang={lang}>
        <main className="remote-web-login-card">
          <header>
            <img alt="" src="/icon.png" width={36} height={36} />
            <h1>Kivio · {t.heading}</h1>
          </header>
          {stage === 'sign-in' ? (
            <form onSubmit={signIn}>
              <p>{t.description}</p>
              <label>
                {t.credential}
                <Input type="password" autoComplete="current-password" required
                  value={credential} onChange={setCredential} disabled={busy} />
              </label>
              <label>
                {t.device}
                <Input autoComplete="off" maxLength={120} value={device} onChange={setDevice} disabled={busy} />
              </label>
              {error && <p role="alert" className="remote-web-error">{error}</p>}
              <Button type="submit" variant="primary" fullWidth disabled={busy || !credential.trim()}>
                {busy ? t.signingIn : t.signIn}
              </Button>
            </form>
          ) : stage === 'failed' ? (
            <div className="remote-web-login-retry">
              <p role="alert">{t.failed}</p>
              <Button onClick={() => window.location.reload()}>{t.retry}</Button>
            </div>
          ) : <p role="status">{stage === 'loading' ? t.loading : t.verify}</p>}
        </main>
      </div>
    )}
    {authenticated && (
      <aside className="remote-web-status" aria-label={t.heading} lang={lang}>
        {error && <span role="alert" className="remote-web-error">{error}</span>}
        <span role="status">
          <i data-status={status} aria-hidden="true" />
          <span className="remote-web-status-label">{t[status]}</span>
        </span>
        <IconButton label={t.signOut} variant="ghost" size="sm" disabled={busy} onClick={() => { void signOut() }}>
          <LogOut size={14} aria-hidden="true" />
        </IconButton>
      </aside>
    )}
  </>
}
