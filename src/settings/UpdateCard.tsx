import { useEffect, useState, useSyncExternalStore } from 'react'
import { createPortal } from 'react-dom'
import { Minus, X } from 'lucide-react'
import { Button, IconButton } from '../components/Button'
import type { Lang } from '../components/i18n'
import {
  getSharedAppUpdateStore,
  isUpdateCardVisible,
  type AppUpdateStore,
} from './appUpdateStore'

const CARD_EXIT_MS = 240

export function UpdateCard({
  lang = 'zh',
  suppressed = false,
  store: externalStore,
}: {
  lang?: Lang
  /** 新手引导或全屏阻断视图期间暂不浮出右下角卡片 */
  suppressed?: boolean
  store?: AppUpdateStore
}) {
  const store = externalStore ?? getSharedAppUpdateStore()
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot)
  const shouldShow = !suppressed && isUpdateCardVisible(snapshot)

  const [mounted, setMounted] = useState(shouldShow)
  const [leaving, setLeaving] = useState(false)

  if (shouldShow && (!mounted || leaving)) {
    setMounted(true)
    setLeaving(false)
  } else if (!shouldShow && mounted && !leaving) {
    setLeaving(true)
  }

  useEffect(() => {
    if (!leaving) return
    const timer = window.setTimeout(() => {
      setMounted(false)
      setLeaving(false)
    }, CARD_EXIT_MS)
    return () => window.clearTimeout(timer)
  }, [leaving])

  if (!mounted || typeof document === 'undefined') return null

  const zh = lang === 'zh'
  const version = snapshot.info?.version ?? ''
  const isDownloading = snapshot.downloadState === 'downloading'
  const isDownloaded = snapshot.downloadState === 'downloaded'
  const isInstalling = snapshot.downloadState === 'installing'
  const isFailed = Boolean(snapshot.downloadError) || snapshot.downloadState === 'failed'

  const title = isInstalling
    ? (zh ? '正在安装更新' : 'Installing Update')
    : isDownloading
      ? (zh ? '下载更新' : 'Downloading Update')
      : isFailed
        ? (zh ? '更新未完成' : 'Update Failed')
        : isDownloaded
          ? (zh ? '准备安装更新' : 'Ready to Install')
          : (zh ? '可用更新' : 'Update Available')

  const handleCloseOrMinimize = () => {
    if (isDownloading || isDownloaded || isInstalling) {
      store.collapseCard()
    } else {
      store.dismissCard()
    }
  }

  return createPortal(
    <aside
      className={`kv kv-update-card${leaving ? ' is-leaving' : ''}`}
      role="complementary"
      aria-label={title}
      aria-live="polite"
      aria-hidden={leaving || undefined}
      data-tauri-drag-region="false"
      tabIndex={-1}
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          event.preventDefault()
          handleCloseOrMinimize()
        }
      }}
      onAnimationEnd={(event) => {
        if (leaving && event.target === event.currentTarget) {
          setMounted(false)
          setLeaving(false)
        }
      }}
    >
      <div className="kv-update-card-head">
        <h3 className="kv-update-card-title">{title}</h3>
        {isDownloading || isDownloaded || isInstalling ? (
          <IconButton
            variant="ghost"
            size="xs"
            tabIndex={leaving ? -1 : undefined}
            label={zh ? '收起更新卡片' : 'Minimize update card'}
            onClick={() => store.collapseCard()}
          >
            <Minus size={15} />
          </IconButton>
        ) : (
          <IconButton
            variant="ghost"
            size="xs"
            tabIndex={leaving ? -1 : undefined}
            label={zh ? '关闭更新提示' : 'Dismiss update'}
            onClick={() => store.dismissCard()}
          >
            <X size={15} />
          </IconButton>
        )}
      </div>

      {isFailed ? (
        <p className="kv-update-card-error" role="alert">
          {snapshot.downloadError || (zh ? '下载或安装更新包失败，请重试。' : 'Failed to download or install the update.')}
        </p>
      ) : isInstalling ? null : (
        <p className="kv-update-card-summary">
          {isDownloading
            ? (zh ? `Kivio v${version} 正在下载` : `Kivio v${version} is downloading`)
            : isDownloaded
              ? (zh ? `Kivio v${version} 已下载就绪` : `Kivio v${version} is downloaded and ready`)
              : (zh ? `Kivio v${version} 已准备就绪` : `Kivio v${version} is ready`)}
        </p>
      )}

      <button
        type="button"
        tabIndex={leaving ? -1 : undefined}
        className="kv-update-card-link"
        onClick={() => { void store.openReleasePage() }}
      >
        {isFailed
          ? (zh ? '前往 GitHub 手动下载' : 'Download manually from GitHub')
          : (zh ? '发行说明' : 'Release notes')}
      </button>

      {isDownloading ? (
        <div className="kv-update-card-progress-wrap">
          <div
            className="kv-update-card-progress"
            role="progressbar"
            aria-label={zh ? '更新下载进度' : 'Update download progress'}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={snapshot.downloadPercent}
          >
            <div style={{ width: `${snapshot.downloadPercent}%` }} />
          </div>
          <p className="kv-update-card-progress-text tabular-nums">
            {zh ? `下载中... ${snapshot.downloadPercent}%` : `Downloading... ${snapshot.downloadPercent}%`}
          </p>
        </div>
      ) : isInstalling ? null : isDownloaded ? (
        <div className="kv-update-card-cta">
          <Button
            variant="primary"
            fullWidth
            tabIndex={leaving ? -1 : undefined}
            onClick={() => { void store.install() }}
          >
            {zh ? '重启并更新' : 'Restart to Update'}
          </Button>
        </div>
      ) : (
        <div className="kv-update-card-cta">
          <Button
            variant="primary"
            fullWidth
            tabIndex={leaving ? -1 : undefined}
            onClick={() => { void store.downloadAndInstall() }}
          >
            {isFailed ? (zh ? '重试下载' : 'Retry Download') : (zh ? '更新' : 'Update')}
          </Button>
        </div>
      )}
    </aside>,
    document.body,
  )
}
