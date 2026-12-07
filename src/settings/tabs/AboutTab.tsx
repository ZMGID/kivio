import { RefreshCw, Download, ExternalLink } from 'lucide-react'
import { Toggle, SettingRow, SettingsGroup } from '../components'
import { Button } from '../../components/Button'
import { useEffect, useRef, useState, type ReactNode } from 'react'
import { useModelDatabase } from '../../data/useModelDatabase'
import { updateModelDatabase } from '../../data/modelDatabaseSync'
import { useLang, type I18n, type Lang } from '../../components/i18n'
import type { Settings as SettingsData, UpdateInfo } from '../../api/tauri'

/** 应用信息：图标 / 名称 / 版本 / 开发者。 */
export function AppInfoGroup({
  t,
  lang,
  appVersion,
  onOpenReleaseHighlights,
  releaseHighlightsLabel,
}: {
  t: I18n
  lang: Lang
  appVersion: string
  onOpenReleaseHighlights?: () => void
  releaseHighlightsLabel?: string
}) {
  return (
    <SettingsGroup title={lang === 'zh' ? '应用' : 'Application'}>
      <div className="kv-row">
        <div className="h-10 w-10 shrink-0 overflow-hidden rounded-[10px]">
          <img src="/icon.png" alt="Kivio Desktop" className="h-full w-full object-contain" />
        </div>
        <div className="kv-row-text">
          <span className="kv-row-label !font-semibold">Kivio Desktop</span>
          <p className="kv-row-desc">{lang === 'zh' ? '屏幕级 AI 助手' : 'Screen-level AI Assistant'}</p>
        </div>
        <div className="kv-row-control">
          <span className="kv-row-desc !mt-0">{t.currentVersion}</span>
          <span className="kv-tag tabular-nums">v{appVersion}</span>
        </div>
      </div>
      {onOpenReleaseHighlights && releaseHighlightsLabel && (
        <SettingRow
          label={lang === 'zh' ? '版本导览' : 'Release spotlight'}
          description={lang === 'zh' ? '查看重要版本的专题功能介绍。' : 'View curated highlights for major releases.'}
        >
          <Button
            size="sm"
            onClick={onOpenReleaseHighlights}
            data-tauri-drag-region="false"
          >
            {releaseHighlightsLabel}
          </Button>
        </SettingRow>
      )}
      <SettingRow label={lang === 'zh' ? '开发者' : 'Developer'}>
        <span className="text-[13px] text-[var(--text-muted)]">ZM</span>
      </SettingRow>
    </SettingsGroup>
  )
}

/**
 * 更新检查的两段式状态（检查 → 下载 → 安装）。
 *
 * 打包成一个对象而不是 6 个平铺 props：它们是同一个状态机的分量，
 * 从来一起变化，拆开传只会让调用点更长而不更清晰。
 */
export interface UpdateFlowState {
  status: string
  info: UpdateInfo | null
  downloadState: string
  downloadPercent: number
  downloadError: string
}

/** 更新检查与下载安装。 */
export function UpdateGroup({
  settings,
  t,
  update,
  onUpdateSettings,
  onCheck,
  onDownloadAndInstall,
  onInstall,
  onOpenReleasePage,
  onOpenGithubReleases,
  onDismiss,
  renderReleaseNotes,
}: {
  settings: SettingsData | null
  t: I18n
  update: UpdateFlowState
  onUpdateSettings: (updates: Partial<SettingsData>) => void
  onCheck: () => void
  onDownloadAndInstall: () => void
  onInstall: () => void
  onOpenReleasePage: () => void
  onOpenGithubReleases: () => void
  onDismiss: () => void
  renderReleaseNotes: (markdown: string) => ReactNode
}) {
  const { status, info, downloadState, downloadPercent, downloadError } = update

  return (
    <SettingsGroup title={t.updatesGroupTitle}>
      <SettingRow label={t.autoCheckUpdate}>
        <Toggle
          checked={settings?.autoCheckUpdate ?? true}
          onChange={(v) => onUpdateSettings({ autoCheckUpdate: v })}
        />
      </SettingRow>
      <SettingRow
        label={t.checkUpdate}
        description={status === 'up-to-date' ? t.upToDate : undefined}
      >
        <Button
          size="sm"
          onClick={onCheck}
          disabled={status === 'checking'}
          data-tauri-drag-region="false"
        >
          <RefreshCw size={11} className={status === 'checking' ? 'animate-spin' : ''} />
          {status === 'checking' ? t.checkingUpdate : t.checkUpdate}
        </Button>
      </SettingRow>

      <ModelDatabaseUpdateRow />

      {status === 'check-failed' && (
        <div className="kv-panel my-3">
          <div className="kv-panel-body mb-2 text-warning">
            {t.updateCheckFailed}
          </div>
          <Button
            size="sm"
            onClick={onOpenGithubReleases}
            data-tauri-drag-region="false"
          >
            {t.downloadFromGithub}
          </Button>
        </div>
      )}

      {status === 'available' && info && (
        <div className="kv-panel info my-3">
          <div className="kv-panel-title">
            {t.updateAvailable}
            <span className="kv-tag accent ml-auto">v{info.version}</span>
          </div>
          {info.body && (
            <div className="custom-scrollbar mb-3 max-h-40 overflow-y-auto text-[12px] leading-relaxed">
              {renderReleaseNotes(info.body)}
            </div>
          )}

          {downloadState === 'downloading' && (
            <div className="mb-3">
              <div className="flex items-center justify-between kv-panel-body mb-1">
                <span>{t.downloading}</span>
                <span className="font-mono tabular-nums">{downloadPercent}%</span>
              </div>
              <div className="kv-progress">
                <div style={{ width: `${downloadPercent}%` }} />
              </div>
            </div>
          )}

          {downloadError && (
            <div className="kv-inline-error mb-3">
              {t.downloadFailed}: {downloadError}
            </div>
          )}

          <div className="flex gap-2 flex-wrap">
            {downloadState === 'idle' && (
              <>
                <Button
                  variant="primary"
                  onClick={onDownloadAndInstall}
                  data-tauri-drag-region="false"
                >
                  <Download size={12} />
                  {t.downloadAndInstall}
                </Button>
                <Button
                  onClick={onOpenReleasePage}
                  data-tauri-drag-region="false"
                >
                  <ExternalLink size={12} />
                  {t.downloadFromGithub}
                </Button>
              </>
            )}
            {downloadState === 'downloading' && (
              <Button disabled>
                <RefreshCw size={12} className="animate-spin" />
                {t.downloading}
              </Button>
            )}
            {downloadState === 'downloaded' && (
              <Button
                variant="primary"
                onClick={onInstall}
                data-tauri-drag-region="false"
              >
                <Download size={12} />
                {t.installAndRestart}
              </Button>
            )}
            {downloadState === 'installing' && (
              <Button disabled>
                <RefreshCw size={12} className="animate-spin" />
                {t.installingUpdate}
              </Button>
            )}
            {downloadState === 'failed' && (
              <>
                <Button
                  variant="primary"
                  onClick={onDownloadAndInstall}
                  data-tauri-drag-region="false"
                >
                  <RefreshCw size={12} />
                  {t.retryDownload}
                </Button>
                <Button
                  onClick={onOpenReleasePage}
                  data-tauri-drag-region="false"
                >
                  <ExternalLink size={12} />
                  {t.downloadFromGithub}
                </Button>
              </>
            )}
            <Button
              variant="ghost"
              onClick={onDismiss}
              data-tauri-drag-region="false"
            >
              {t.updateLater}
            </Button>
          </div>
        </div>
      )}
    </SettingsGroup>
  )
}

function ModelDatabaseUpdateRow() {
  const lang = useLang()
  const database = useModelDatabase()
  const [status, setStatus] = useState<'idle' | 'updating' | 'updated' | 'current' | 'failed'>('idle')
  const [error, setError] = useState('')
  const live = useRef(false)
  const flight = useRef(false)
  useEffect(() => {
    live.current = true
    return () => { live.current = false }
  }, [])
  const zh = lang === 'zh'
  const update = async () => {
    if (flight.current) return
    flight.current = true
    setStatus('updating')
    setError('')
    try {
      const next = await updateModelDatabase()
      if (live.current) setStatus(next.version === database.version ? 'current' : 'updated')
    } catch (error) {
      if (live.current) {
        setStatus('failed')
        setError(String(error))
      }
    } finally {
      flight.current = false
    }
  }
  const feedback = status === 'updated'
    ? (zh ? '模型库已更新，后续请求将使用新数据。' : 'Updated. Future requests will use the new data.')
    : status === 'current'
      ? (zh ? '模型库已是最新版本。' : 'Model database is up to date.')
      : (zh ? '手动更新模型资料，保留你的自定义设置。' : 'Update model metadata while keeping your custom settings.')
  return <>
    <SettingRow label={zh ? '模型库' : 'Model database'} description={`${database.version} · ${feedback}`}>
      <Button size="sm" onClick={() => { void update() }} disabled={status === 'updating'} data-tauri-drag-region="false">
        <RefreshCw size={11} className={status === 'updating' ? 'animate-spin' : ''} />
        {status === 'updating' ? (zh ? '正在更新…' : 'Updating…') : (zh ? '更新模型库' : 'Update model database')}
      </Button>
    </SettingRow>
    {status === 'failed' && <div className="kv-inline-error mb-3" role="alert">
      {zh ? '更新失败，已保留原模型库。请重试。' : 'Update failed. Your current database is unchanged. Please retry.'}
      <div>{error}</div>
    </div>}
    {(status === 'updated' || status === 'current') && <span className="sr-only" role="status">{feedback}</span>}
  </>
}
