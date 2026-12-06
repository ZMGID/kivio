import { Component, Suspense, type ReactNode } from 'react'
import { useLang } from '../components/i18n'
import { Button } from '../components/Button'
import { ErrorNotice } from '../components/AppNotice'
import { Toggle } from '../settings/public/controls'
import { ExtensionsIcon, StudyIcon } from '../settings/public/icons'
import type { ExtensionPageProps } from '../../extensions/sdk'
import { bindExtensionHost, catalog, clearExtensionError, extensionPage, setExtensionEnabled, useExtensions } from './runtime'

class ExtensionBoundary extends Component<{ children: ReactNode; zh: boolean }, { error: string }> {
  state = { error: '' }
  static getDerivedStateFromError(error: unknown) { return { error: String(error) } }
  render() {
    if (!this.state.error) return this.props.children
    return (
      <div className="p-6">
        <p>{this.props.zh ? '扩展运行失败，请返回扩展管理关闭后重试。' : 'Extension crashed. Return to Extensions to disable it and try again.'}</p>
        <ErrorNotice message={this.state.error} />
      </div>
    )
  }
}

export function ExtensionCenter({ id, host, onOpen, heading }: { heading: ReactNode; id: string | null; host?: ExtensionPageProps; onOpen: (id: string) => void }) {
  const zh = useLang() === 'zh'
  const state = useExtensions()
  const Page = id && host && state.enabled.includes(id) ? extensionPage(id) : undefined
  if (Page && host) return <ExtensionBoundary key={id} zh={zh}><Suspense fallback={null}><Page {...host} {...bindExtensionHost(id!, host)} /></Suspense></ExtensionBoundary>
  return <>{host?.headerControls}<section className="kv-market" data-tauri-drag-region="false">
    <div className="kv-market-scroll custom-scrollbar">
      <div>
        <header className="kv-market-heading">
          <div className="kv-market-heading-title">{heading}</div>
        </header>
        <ErrorNotice message={state.error} />
        {!state.ready && <p className="mt-4 text-[13px] text-[var(--text-muted)]" role="status">{zh ? '正在读取扩展…' : 'Loading extensions…'}</p>}
        <div className="flex flex-col gap-2.5">
          {catalog.map(({ manifest }) => {
            const enabled = state.enabled.includes(manifest.id)
            const Icon = manifest.id === 'study' ? StudyIcon : ExtensionsIcon
            return <div
              key={manifest.id}
              className="flex flex-wrap items-center gap-3.5 rounded-[14px] border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-4 py-3.5 transition-colors hover:border-[var(--theme-surface-border-strong)]"
            >
              <span className="flex h-[42px] w-[42px] shrink-0 items-center justify-center rounded-[11px] border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] text-[var(--text-muted)]" aria-hidden="true">
                <Icon size={20} strokeWidth={1.75} />
              </span>
              <div className="min-w-48 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <h2 className="!m-0 text-[14px] font-semibold text-[var(--text)]">{manifest.name}</h2>
                  <span className="rounded-full bg-[var(--theme-surface-muted)] px-2 py-0.5 font-mono text-[11px] text-[var(--text-faint)]">v{manifest.version}</span>
                </div>
                <p className="mt-1 mb-0 text-[12.5px] leading-relaxed text-[var(--text-muted)]">{manifest.description}</p>
              </div>
              <div className="flex shrink-0 items-center gap-2.5">
                <span className={`rounded-full px-2.5 py-0.5 text-[11px] font-medium ${enabled ? 'bg-[color-mix(in_srgb,var(--accent)_12%,var(--theme-surface))] text-[var(--accent)]' : 'bg-[var(--theme-surface-muted)] text-[var(--text-muted)]'}`}>
                  {enabled ? (zh ? '已启用' : 'Enabled') : (zh ? '未启用' : 'Disabled')}
                </span>
                {enabled && extensionPage(manifest.id) && <Button size="sm" variant="ghost" disabled={state.busy} onClick={() => { clearExtensionError(); onOpen(manifest.id) }}>{zh ? '打开' : 'Open'}</Button>}
                <Toggle checked={enabled} disabled={!state.ready || state.busy} onChange={() => { void setExtensionEnabled(manifest.id, !enabled).catch(() => {}) }} ariaLabel={`${enabled ? (zh ? '关闭' : 'Disable') : (zh ? '启用' : 'Enable')} ${manifest.name}`} />
              </div>
            </div>
          })}
        </div>
      </div>
    </div>
  </section></>
}
