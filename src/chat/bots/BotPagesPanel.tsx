import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { ExternalLink, LayoutDashboard, RefreshCw, Sparkles, Trash2 } from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import type { BotPagePreview, BotPageSummary } from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { HtmlFrame } from '../HtmlFrame'
import { htmlThemeCss } from '../htmlPreviewTheme'
import { botErrorMessage } from './botsStore'

function formatUpdatedAt(tsSeconds: number, zh: boolean): string {
  if (!Number.isFinite(tsSeconds) || tsSeconds <= 0) return ''
  const diffSec = Math.max(0, Math.floor(Date.now() / 1000) - tsSeconds)
  if (diffSec < 60) return zh ? '刚刚更新' : 'Just now'
  if (diffSec < 3600) {
    const mins = Math.floor(diffSec / 60)
    return zh ? `${mins} 分钟前` : `${mins}m ago`
  }
  if (diffSec < 86400) {
    const hours = Math.floor(diffSec / 3600)
    return zh ? `${hours} 小时前` : `${hours}h ago`
  }
  return new Date(tsSeconds * 1000).toLocaleDateString()
}

export function BotPagesPanel({
  botId,
  active,
  lang,
  onSendPrompt,
}: {
  botId: string
  active: boolean
  lang: Lang
  onSendPrompt?: (prompt: string) => void
}) {
  const zh = lang === 'zh'
  const [pages, setPages] = useState<BotPageSummary[]>([])
  const [selectedSlug, setSelectedSlug] = useState<string | null>(null)
  const [preview, setPreview] = useState<BotPagePreview | null>(null)
  const [loadingList, setLoadingList] = useState(false)
  const [loadingPreview, setLoadingPreview] = useState(false)
  const [previewError, setPreviewError] = useState('')
  const previewIdRef = useRef<string | null>(null)
  const mountedRef = useRef(true)
  const listReqGenRef = useRef(0)
  const previewReqGenRef = useRef(0)

  const releaseCurrentPreview = useCallback(() => {
    const currentId = previewIdRef.current
    previewIdRef.current = null
    if (currentId && isTauriRuntime()) {
      void api.releaseHtmlPreview(currentId).catch(() => {})
    }
  }, [])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
      previewReqGenRef.current += 1
      listReqGenRef.current += 1
      releaseCurrentPreview()
    }
  }, [releaseCurrentPreview])

  useEffect(() => {
    previewReqGenRef.current += 1
    listReqGenRef.current += 1
    releaseCurrentPreview()
    setPages([])
    setSelectedSlug(null)
    setPreview(null)
    setPreviewError('')
  }, [botId, releaseCurrentPreview])

  const loadPages = useCallback(async () => {
    if (!isTauriRuntime()) return
    const reqGen = ++listReqGenRef.current
    setLoadingList(true)
    try {
      const list = await api.botsListPages(botId)
      if (!mountedRef.current || listReqGenRef.current !== reqGen) return
      setPages(list)
      setSelectedSlug((prev) => {
        if (prev && list.some((p) => p.slug === prev)) return prev
        return list[0]?.slug ?? null
      })
    } catch (err) {
      if (!mountedRef.current || listReqGenRef.current !== reqGen) return
      notifyError(botErrorMessage(err))
    } finally {
      if (mountedRef.current && listReqGenRef.current === reqGen) {
        setLoadingList(false)
      }
    }
  }, [botId])

  useEffect(() => {
    if (!active || !isTauriRuntime()) return
    void loadPages()
    let unlisten: (() => void) | undefined
    let disposed = false
    void api
      .onBotsChanged(() => {
        if (!disposed) void loadPages()
      })
      .then((fn) => {
        if (disposed) fn()
        else unlisten = fn
      })
      .catch(() => {})
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [active, botId, loadPages])

  const selectedPage = useMemo(
    () => pages.find((p) => p.slug === selectedSlug) ?? pages[0] ?? null,
    [pages, selectedSlug],
  )

  const openSelectedPreview = useCallback(
    async (slug: string) => {
      if (!isTauriRuntime()) return
      const reqGen = ++previewReqGenRef.current
      setLoadingPreview(true)
      setPreviewError('')
      try {
        const next = await api.botsOpenPagePreview(botId, slug)
        if (!mountedRef.current || previewReqGenRef.current !== reqGen) {
          void api.releaseHtmlPreview(next.id).catch(() => {})
          return
        }
        releaseCurrentPreview()
        previewIdRef.current = next.id
        setPreview(next)
      } catch (err) {
        if (!mountedRef.current || previewReqGenRef.current !== reqGen) return
        setPreviewError(botErrorMessage(err))
        setPreview(null)
      } finally {
        if (mountedRef.current && previewReqGenRef.current === reqGen) {
          setLoadingPreview(false)
        }
      }
    },
    [botId, releaseCurrentPreview],
  )

  const selectedPageSlug = selectedPage?.slug ?? null
  const selectedPageRevision = selectedPage?.revision ?? null

  useEffect(() => {
    if (!active || !selectedPageSlug) {
      return
    }
    void openSelectedPreview(selectedPageSlug)
  }, [active, selectedPageSlug, selectedPageRevision, openSelectedPreview])

  const handleDelete = async (page: BotPageSummary) => {
    const ok = await confirmDialog({
      title: zh ? `删除看板「${page.title}」？` : `Delete page "${page.title}"?`,
      message: zh
        ? '将永久删除该活看板文件；对话历史中的文字摘要不受影响。'
        : 'This removes the saved page file from this Bot home directory.',
      confirmLabel: zh ? '删除' : 'Delete',
      cancelLabel: zh ? '取消' : 'Cancel',
      danger: true,
    })
    if (!ok) return
    try {
      await api.botsDeletePage(botId, page.slug)
      releaseCurrentPreview()
      setPreview(null)
      await loadPages()
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleOpenInBrowser = async (themeCss: string) => {
    if (!selectedPage) return
    try {
      await api.botsOpenPageInBrowser(botId, selectedPage.slug, themeCss)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div
        className="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-2"
        style={{ borderColor: 'color-mix(in srgb, var(--text) 7%, transparent)' }}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          <LayoutDashboard size={13.5} strokeWidth={1.8} className="shrink-0 text-[var(--text-muted)]" />
          <span className="truncate text-[12.5px] font-semibold text-[var(--text)]">
            {zh ? '常驻活看板' : 'Bot Pages'}
          </span>
          {pages.length > 0 && (
            <span className="kv-bot-meta-chip tabular-nums">{pages.length}</span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          <IconButton
            size="sm"
            variant="ghost"
            label={zh ? '刷新看板' : 'Refresh pages'}
            disabled={loadingList || loadingPreview}
            onClick={() => {
              void loadPages().then(() => {
                if (selectedPage) void openSelectedPreview(selectedPage.slug)
              })
            }}
          >
            <RefreshCw size={12.5} className={loadingList || loadingPreview ? 'animate-spin' : ''} />
          </IconButton>
          {selectedPage && preview && (
            <IconButton
              size="sm"
              variant="ghost"
              label={zh ? '在浏览器打开' : 'Open in browser'}
              onClick={() => void handleOpenInBrowser(htmlThemeCss())}
            >
              <ExternalLink size={12.5} />
            </IconButton>
          )}
          {selectedPage && (
            <IconButton
              size="sm"
              variant="ghost"
              label={zh ? '删除当前看板' : 'Delete page'}
              onClick={() => void handleDelete(selectedPage)}
            >
              <Trash2 size={12.5} />
            </IconButton>
          )}
        </div>
      </div>

      {pages.length === 0 ? (
        <div className="flex flex-1 flex-col items-center justify-center px-5 text-center">
          <div
            className="mb-3 flex h-10 w-10 items-center justify-center rounded-xl"
            style={{ background: 'color-mix(in srgb, var(--accent) 10%, transparent)' }}
          >
            <Sparkles size={18} className="text-[var(--accent)]" aria-hidden="true" />
          </div>
          <p className="text-[13px] font-medium text-[var(--text)]">
            {loadingList
              ? zh ? '正在加载看板…' : 'Loading pages…'
              : zh ? '还没有常驻活看板' : 'No saved Bot pages yet'}
          </p>
          <p className="mt-1.5 max-w-[260px] text-[11.5px] leading-relaxed text-[var(--text-muted)]">
            {zh
              ? '让此 Bot 用 html_render 生成看板时指定 page_id，页面就会固定在这里，每次定时任务或对话可原地刷新。'
              : 'Ask this Bot to publish with html_render(page_id="...") to pin live dashboards here and update them in place.'}
          </p>
          {onSendPrompt && !loadingList && (
            <div className="mt-3">
              <Button
                size="sm"
                variant="ghost"
                onClick={() =>
                  onSendPrompt(
                    zh
                      ? '请把当前工作进展整理成一份清爽亮色主题的常驻状态看板，并使用 html_render(page_id="overview") 发布到我的 Bot 活看板。'
                      : 'Build a clean light-theme status dashboard and publish it with html_render(page_id="overview").',
                  )
                }
              >
                <Sparkles size={12} />
                <span>{zh ? '让 Bot 生成首张看板' : 'Create first dashboard'}</span>
              </Button>
            </div>
          )}
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col">
          {/* 页面切换条 */}
          <div
            className="custom-scrollbar flex shrink-0 items-center gap-1 overflow-x-auto border-b px-2.5 py-1.5"
            style={{ borderColor: 'color-mix(in srgb, var(--text) 6%, transparent)' }}
            role="tablist"
            aria-label={zh ? '活看板列表' : 'Bot pages'}
          >
            {pages.map((page) => {
              const isSelected = selectedPage?.slug === page.slug
              return (
                <button
                  key={page.slug}
                  type="button"
                  role="tab"
                  aria-selected={isSelected}
                  onClick={() => setSelectedSlug(page.slug)}
                  className={`kv-bot-ghost-hover inline-flex shrink-0 items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11.5px] ${
                    isSelected
                      ? 'is-selected font-medium text-[var(--text)]'
                      : 'text-[var(--text-muted)] hover:text-[var(--text)]'
                  }`}
                >
                  <span className="max-w-[140px] truncate">{page.title}</span>
                  <span className="font-mono text-[10px] opacity-65">v{page.revision}</span>
                </button>
              )
            })}
          </div>

          {/* 选中页元信息 */}
          {selectedPage && (
            <div
              className="flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1.5 text-[11px] text-[var(--text-muted)]"
              style={{ borderColor: 'color-mix(in srgb, var(--text) 5%, transparent)' }}
            >
              <span className="truncate font-mono">{selectedPage.slug}</span>
              <span className="shrink-0 tabular-nums">
                v{selectedPage.revision} · {formatUpdatedAt(selectedPage.updatedAt, zh)}
              </span>
            </div>
          )}

          {/* 沙箱渲染主体 */}
          <div className="custom-scrollbar min-h-0 flex-1 overflow-y-auto px-2.5 py-2.5">
            {previewError ? (
              <p className="px-1 py-2 text-[12px] text-[var(--danger)]" role="alert">
                {previewError}
              </p>
            ) : (
              <HtmlFrame
                key={preview ? `${preview.id}:${preview.revision}` : selectedPage?.slug ?? 'empty'}
                published
                src={preview?.url ?? null}
                title={preview?.title ?? selectedPage?.title}
                initialHeight={preview?.height ?? selectedPage?.height ?? 360}
                onSendPrompt={onSendPrompt}
                onOpenInBrowser={(themeCss) => void handleOpenInBrowser(themeCss)}
                fallback={
                  <div className="py-6 text-center text-[12px] text-[var(--text-muted)]">
                    {loadingPreview
                      ? zh ? '正在渲染活看板…' : 'Rendering page…'
                      : zh ? '看板内容暂不可用' : 'Page preview unavailable'}
                  </div>
                }
              />
            )}
          </div>
        </div>
      )}
    </div>
  )
}
