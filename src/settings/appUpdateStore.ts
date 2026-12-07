import { api, type UpdateInfo } from '../api/tauri'
import { notifyError } from '../components/appNoticeStore'

export type SettingsUpdatePort = Pick<
  typeof api,
  | 'checkUpdate'
  | 'onUpdateAvailable'
  | 'onUpdateDownloadProgress'
  | 'downloadUpdate'
  | 'installUpdate'
  | 'openExternal'
>

export type AppUpdateStatus = 'idle' | 'checking' | 'up-to-date' | 'available' | 'check-failed'
export type AppUpdateDownloadState = 'idle' | 'downloading' | 'downloaded' | 'installing' | 'failed'

export interface AppUpdateSnapshot {
  status: AppUpdateStatus
  info: UpdateInfo | null
  downloadState: AppUpdateDownloadState
  downloadPercent: number
  downloadedPath: string
  downloadError: string
  autoCheckEnabled: boolean
  /** 本次打开页面期间点击右上角 × 关闭了浮卡；重新打开页面时自动恢复显示。 */
  cardDismissedForSession: boolean
  /** 下载或待安装期间点击右上角 — 收起了浮卡；重开页面或点侧栏图标可再次展开。 */
  cardCollapsed: boolean
}

export function isUpdateCardVisible(snapshot: AppUpdateSnapshot): boolean {
  if (
    snapshot.downloadState === 'downloading'
    || snapshot.downloadState === 'downloaded'
    || snapshot.downloadState === 'installing'
  ) {
    return !snapshot.cardCollapsed
  }
  if (snapshot.downloadState === 'failed') {
    return !snapshot.cardDismissedForSession
  }
  if (snapshot.status === 'available' && Boolean(snapshot.info?.available) && !snapshot.info?.checkFailed) {
    return snapshot.autoCheckEnabled && !snapshot.cardDismissedForSession && !snapshot.cardCollapsed
  }
  return false
}

export interface AppUpdateStore {
  getSnapshot: () => AppUpdateSnapshot
  subscribe: (listener: () => void) => () => void
  syncAutoCheck: (autoCheckUpdate: boolean | null | undefined) => void
  notifyPageOpened: (autoCheckUpdate?: boolean | null) => void
  check: () => Promise<void>
  downloadAndInstall: () => Promise<void>
  install: () => Promise<void>
  openReleasePage: () => Promise<void>
  openGithubReleases: () => Promise<void>
  dismiss: () => void
  dismissCard: () => void
  collapseCard: () => void
  revealCard: () => void
  dispose: () => void
}

const INITIAL_SNAPSHOT: AppUpdateSnapshot = {
  status: 'idle',
  info: null,
  downloadState: 'idle',
  downloadPercent: 0,
  downloadedPath: '',
  downloadError: '',
  autoCheckEnabled: true,
  cardDismissedForSession: false,
  cardCollapsed: false,
}

export function createAppUpdateStore(port: SettingsUpdatePort = api): AppUpdateStore {
  let state: AppUpdateSnapshot = { ...INITIAL_SNAPSHOT }
  const listeners = new Set<() => void>()
  let live = true
  let checkSequence = 0
  let downloadFlight = false
  let downloadSequence = 0
  let upToDateTimer: ReturnType<typeof setTimeout> | null = null
  let eventDispose: (() => void) | null = null
  let eventSubscribing = false
  let wantEventSubscription = false
  let hasAutoCheckedOnce = false

  const emit = () => {
    for (const listener of [...listeners]) {
      listener()
    }
  }

  const patch = (next: Partial<AppUpdateSnapshot>) => {
    let changed = false
    for (const key of Object.keys(next) as Array<keyof AppUpdateSnapshot>) {
      if (!Object.is(state[key], next[key])) {
        changed = true
        break
      }
    }
    if (!changed) return
    state = { ...state, ...next }
    emit()
  }

  const ensureEventSubscription = () => {
    if (!live) return
    wantEventSubscription = true
    if (eventDispose || eventSubscribing) return
    eventSubscribing = true
    void port
      .onUpdateAvailable((available) => {
        if (!live || !wantEventSubscription) return
        if (downloadFlight || state.downloadState === 'installing') return
        checkSequence += 1
        if (available.available && !available.checkFailed) {
          patch({
            info: available,
            status: 'available',
          })
        } else if (state.downloadState === 'idle') {
          patch({
            info: null,
            status: 'idle',
          })
        }
      })
      .then((dispose) => {
        eventSubscribing = false
        if (!live || !wantEventSubscription) {
          dispose()
        } else {
          eventDispose = dispose
        }
      })
      .catch(() => {
        eventSubscribing = false
      })
  }

  const releaseIdleWhenUnsubscribed = () => {
    if (listeners.size > 0 || !live) return
    wantEventSubscription = false
    if (eventDispose) {
      const disposeFn = eventDispose
      eventDispose = null
      disposeFn()
    }
    if (!downloadFlight && state.downloadState === 'idle') {
      checkSequence += 1
      hasAutoCheckedOnce = false
      if (upToDateTimer) {
        clearTimeout(upToDateTimer)
        upToDateTimer = null
      }
      state = { ...INITIAL_SNAPSHOT }
    }
  }

  const runSilentCheck = () => {
    if (!live) return
    if (state.status === 'checking' || state.downloadState === 'downloading' || state.downloadState === 'installing') return
    const sequence = ++checkSequence
    void port
      .checkUpdate()
      .then((available) => {
        if (!live || sequence !== checkSequence) return
        if (available.available && !available.checkFailed) {
          patch({
            info: available,
            status: 'available',
          })
        } else if (!available.checkFailed && state.downloadState === 'idle' && state.status === 'available') {
          patch({
            info: null,
            status: 'idle',
          })
        }
      })
      .catch(() => {})
  }

  const syncAutoCheck = (autoCheckUpdate: boolean | null | undefined) => {
    ensureEventSubscription()
    if (autoCheckUpdate === null || autoCheckUpdate === undefined) return
    const prevEnabled = state.autoCheckEnabled
    patch({ autoCheckEnabled: autoCheckUpdate })
    if (!autoCheckUpdate) return
    if (!hasAutoCheckedOnce || !prevEnabled) {
      hasAutoCheckedOnce = true
      if (state.status !== 'available' && state.status !== 'checking') {
        runSilentCheck()
      }
    }
  }

  const notifyPageOpened = (autoCheckUpdate?: boolean | null) => {
    ensureEventSubscription()
    const nextAuto = autoCheckUpdate === null || autoCheckUpdate === undefined
      ? state.autoCheckEnabled
      : autoCheckUpdate
    hasAutoCheckedOnce = hasAutoCheckedOnce || nextAuto
    patch({
      autoCheckEnabled: nextAuto,
      cardDismissedForSession: false,
      cardCollapsed: false,
    })
    if (nextAuto) {
      runSilentCheck()
    }
  }

  const check = async () => {
    if (downloadFlight || state.downloadState === 'installing') return
    ensureEventSubscription()
    const sequence = ++checkSequence
    patch({ status: 'checking' })
    try {
      const available = await port.checkUpdate()
      if (!live || sequence !== checkSequence) return
      if (available.checkFailed) {
        patch({ status: 'check-failed' })
      } else if (available.available) {
        patch({
          info: available,
          status: 'available',
          cardDismissedForSession: false,
          cardCollapsed: false,
        })
      } else {
        patch({ status: 'up-to-date' })
        if (upToDateTimer) clearTimeout(upToDateTimer)
        upToDateTimer = setTimeout(() => {
          if (live && sequence === checkSequence && state.status === 'up-to-date') {
            patch({ status: 'idle' })
          }
          upToDateTimer = null
        }, 5000)
      }
    } catch (error) {
      if (!live || sequence !== checkSequence) return
      console.error('Check update failed:', error)
      patch({ status: 'check-failed' })
    }
  }

  const openGithubReleases = async () => {
    try {
      await port.openExternal('https://github.com/ZMGID/kivio/releases')
    } catch (error) {
      console.error('Open GitHub releases failed:', error)
      notifyError(error instanceof Error ? error.message : String(error))
    }
  }

  const openReleasePage = async () => {
    const targetUrl = state.info?.htmlUrl || 'https://github.com/ZMGID/kivio/releases'
    try {
      await port.openExternal(targetUrl)
    } catch (error) {
      console.error('Open release page failed:', error)
      notifyError(error instanceof Error ? error.message : String(error))
    }
  }

  const installPath = async (path: string) => {
    if (!live || state.downloadState === 'installing') return
    const sequence = downloadSequence
    patch({ downloadedPath: path, downloadState: 'installing', downloadPercent: 100, downloadError: '' })
    try {
      await port.installUpdate(path)
    } catch (error) {
      console.error('Install update failed:', error)
      if (live && sequence === downloadSequence) {
        patch({
          downloadError: error instanceof Error ? error.message : String(error),
          downloadState: 'downloaded',
          cardCollapsed: false,
        })
      }
    }
  }

  const downloadAndInstall = async () => {
    const version = state.info?.version
    if (!version || downloadFlight || state.downloadState === 'installing') return
    downloadFlight = true
    const sequence = ++downloadSequence
    patch({
      downloadState: 'downloading',
      downloadPercent: 0,
      downloadedPath: '',
      downloadError: '',
      cardDismissedForSession: false,
      cardCollapsed: false,
    })
    let unlisten: (() => void) | undefined
    try {
      unlisten = await port.onUpdateDownloadProgress((progress) => {
        if (live && sequence === downloadSequence) {
          patch({
            downloadPercent: Math.max(0, Math.min(100, Math.round(progress.percent))),
          })
        }
      })
      const path = await port.downloadUpdate(version)
      if (!live || sequence !== downloadSequence) return
      await installPath(path)
    } catch (error) {
      console.error('Download update failed:', error)
      if (live && sequence === downloadSequence) {
        patch({
          downloadError: error instanceof Error ? error.message : String(error),
          downloadState: 'failed',
          cardCollapsed: false,
        })
      }
    } finally {
      unlisten?.()
      downloadFlight = false
    }
  }

  const install = async () => {
    if (state.downloadState !== 'downloaded' || !state.downloadedPath) return
    await installPath(state.downloadedPath)
  }

  const dismiss = () => {
    if (state.downloadState === 'installing') return
    checkSequence += 1
    downloadSequence += 1
    if (upToDateTimer) clearTimeout(upToDateTimer)
    upToDateTimer = null
    patch({
      status: 'idle',
      downloadState: 'idle',
      downloadPercent: 0,
      downloadError: '',
      cardDismissedForSession: true,
    })
  }

  const dismissCard = () => {
    if (state.downloadState === 'failed') {
      patch({
        downloadState: 'idle',
        downloadPercent: 0,
        downloadError: '',
        cardDismissedForSession: true,
      })
      return
    }
    patch({ cardDismissedForSession: true })
  }

  const collapseCard = () => {
    patch({ cardCollapsed: true })
  }

  const revealCard = () => {
    patch({
      cardDismissedForSession: false,
      cardCollapsed: false,
    })
  }

  const dispose = () => {
    live = false
    wantEventSubscription = false
    checkSequence += 1
    downloadSequence += 1
    if (upToDateTimer) {
      clearTimeout(upToDateTimer)
      upToDateTimer = null
    }
    if (eventDispose) {
      eventDispose()
      eventDispose = null
    }
    listeners.clear()
  }

  return {
    getSnapshot: () => state,
    subscribe: (listener) => {
      listeners.add(listener)
      ensureEventSubscription()
      return () => {
        listeners.delete(listener)
        releaseIdleWhenUnsubscribed()
      }
    },
    syncAutoCheck,
    notifyPageOpened,
    check,
    downloadAndInstall,
    install,
    openReleasePage,
    openGithubReleases,
    dismiss,
    dismissCard,
    collapseCard,
    revealCard,
    dispose,
  }
}

let sharedStore: AppUpdateStore | null = null

export function getSharedAppUpdateStore(): AppUpdateStore {
  if (!sharedStore) {
    sharedStore = createAppUpdateStore(api)
  }
  return sharedStore
}

export function __resetSharedAppUpdateStoreForTest(): void {
  if (sharedStore) {
    sharedStore.dispose()
    sharedStore = null
  }
}
