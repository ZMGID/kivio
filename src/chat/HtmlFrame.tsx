import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode, type Ref } from 'react'
import { useT } from '../components/i18n'
import { Code2, ExternalLink, Maximize2, X } from 'lucide-react'
import { api } from '../api/tauri'
import { IconButton } from '../components/Button'
import { notifyError } from '../components/appNoticeStore'
import { useThemeKey } from './chatTheme'
import { htmlThemeCss, themedFrameUrl } from './htmlPreviewTheme'

const MESSAGE = 'kivioHtmlPreview'
const MAX_PROMPT_CHARS = 4000
const LIVE_PATCH_INTERVAL_MS = 120
const clampInitialHeight = (height: number) => Math.min(2000, Math.max(80, Math.ceil(height)))
const clampMeasuredHeight = (height: number) => Math.min(20000, Math.max(80, Math.ceil(height)))
const MAX_PUBLISHED_FRAME_SIZES = 256
const publishedFrameSizes = new Map<string, { width: number; height: number }>()

function rememberPublishedFrameSize(src: string, width: number, height: number) {
  if (width <= 0) return
  publishedFrameSizes.delete(src)
  publishedFrameSizes.set(src, { width, height })
  if (publishedFrameSizes.size > MAX_PUBLISHED_FRAME_SIZES) {
    publishedFrameSizes.delete(publishedFrameSizes.keys().next().value!)
  }
}

function postTheme(target: Window | null | undefined) {
  target?.postMessage({ [MESSAGE]: 'theme', value: htmlThemeCss() }, '*')
}

function postPatch(target: Window | null | undefined, html: string) {
  target?.postMessage({ [MESSAGE]: 'patch', value: html }, '*')
}

export function HtmlFrame({
  src,
  title: titleProp,
  initialHeight = 160,
  published = false,
  onSource,
  onOpenInBrowser,
  onSendPrompt,
  fullscreenHtml,
  liveHtml,
  bordered = false,
  failed = false,
  fallback = null,
}: {
  src: string | null
  title?: string
  initialHeight?: number
  /** The source identifies a saved html_render attachment across mounts. */
  published?: boolean
  onSource?: () => void
  onOpenInBrowser: (themeCss: string) => void
  onSendPrompt?: (prompt: string) => void
  fullscreenHtml?: string
  /** When set, streams incremental DOM patches into the mounted iframe without reloading it. */
  liveHtml?: string
  bordered?: boolean
  failed?: boolean
  fallback?: ReactNode
}) {
  const t = useT()
  const title = titleProp ?? t.chatMsgHtmlPreview
  const [fullscreen, setFullscreen] = useState(false)
  const [height, setHeight] = useState(() => clampInitialHeight(initialHeight))
  const [measured, setMeasured] = useState(false)
  const [loadFailed, setLoadFailed] = useState(false)
  const [dialogPreviewUrl, setDialogPreviewUrl] = useState<string | null>(null)
  const [dialogFailed, setDialogFailed] = useState(false)
  const frameRef = useRef<HTMLIFrameElement | null>(null)
  const attachInlineFrame = useCallback((frame: HTMLIFrameElement | null) => {
    frameRef.current = frame
    if (!frame) return
    // The parent virtual row reads its geometry in the same commit as this ref.
    const saved = published && src ? publishedFrameSizes.get(src) : undefined
    const restored = saved && saved.width === frame.clientWidth ? saved.height : clampInitialHeight(initialHeight)
    if (frame.style.height !== `${restored}px`) {
      frame.style.height = `${restored}px`
      setHeight(restored)
    }
  }, [published, src, initialHeight])
  const dialogFrameRef = useRef<HTMLIFrameElement>(null)
  const dialogRef = useRef<HTMLDialogElement>(null)
  const liveLoadedRef = useRef(false)
  const lastPatchAtRef = useRef(0)
  const liveTimerRef = useRef<number | null>(null)
  const latestLiveHtmlRef = useRef(liveHtml)
  latestLiveHtmlRef.current = liveHtml
  const theme = useThemeKey()
  const inlineSrc = useMemo(() => src ? themedFrameUrl(src) : null, [src])
  const dialogSrc = fullscreenHtml === undefined ? src : dialogPreviewUrl
  const fullscreenSrc = useMemo(() => fullscreen && dialogSrc ? themedFrameUrl(dialogSrc) : null, [fullscreen, dialogSrc])

  useEffect(() => {
    setMeasured(false)
    setLoadFailed(false)
    liveLoadedRef.current = false
  }, [src, initialHeight])

  useEffect(() => {
    postTheme(frameRef.current?.contentWindow)
    postTheme(dialogFrameRef.current?.contentWindow)
  }, [theme])

  useEffect(() => {
    if (liveHtml === undefined || !liveLoadedRef.current) return
    const flush = () => {
      liveTimerRef.current = null
      lastPatchAtRef.current = Date.now()
      const current = latestLiveHtmlRef.current
      if (current !== undefined) {
        postPatch(frameRef.current?.contentWindow, current)
      }
    }
    const elapsed = Date.now() - lastPatchAtRef.current
    if (elapsed >= LIVE_PATCH_INTERVAL_MS) {
      if (liveTimerRef.current !== null) {
        window.clearTimeout(liveTimerRef.current)
        liveTimerRef.current = null
      }
      flush()
    } else if (liveTimerRef.current === null) {
      liveTimerRef.current = window.setTimeout(flush, LIVE_PATCH_INTERVAL_MS - elapsed)
    }
    return () => {
      if (liveTimerRef.current !== null) {
        window.clearTimeout(liveTimerRef.current)
        liveTimerRef.current = null
      }
    }
  }, [liveHtml])

  useEffect(() => {
    if (!fullscreen || fullscreenHtml === undefined) return
    let active = true
    let id: string | null = null
    void api.createHtmlPreview(fullscreenHtml).then((preview) => {
      id = preview.id
      if (active) setDialogPreviewUrl(preview.url)
      else void api.releaseHtmlPreview(preview.id).catch(() => {})
    }).catch(() => {
      if (active) setDialogFailed(true)
    })
    return () => {
      active = false
      if (id) void api.releaseHtmlPreview(id).catch(() => {})
    }
  }, [fullscreen, fullscreenHtml])

  useEffect(() => {
    if (!src) return
    const onMessage = (event: MessageEvent) => {
      const data = event.data as Record<string, unknown> | null
      if (!data || typeof data !== 'object') return
      const inline = frameRef.current
      const dialog = dialogFrameRef.current?.contentWindow
      const fromInline = inline !== null && event.source !== null && event.source === inline.contentWindow
      if (!fromInline && !(fullscreen && dialog && event.source === dialog)) return
      if (fromInline && data[MESSAGE] === 'height' && typeof data.value === 'number' && Number.isFinite(data.value)) {
        const measuredHeight = clampMeasuredHeight(data.value)
        if (published) rememberPublishedFrameSize(src, inline.clientWidth, measuredHeight)
        setHeight(measuredHeight)
        setMeasured(true)
      } else if (data[MESSAGE] === 'error') {
        if (fromInline) setLoadFailed(true)
        else setDialogFailed(true)
      } else if (data[MESSAGE] === 'open' && typeof data.value === 'string'
        && /^https?:\/\//i.test(data.value) && navigator.userActivation?.isActive) {
        void api.openExternal(data.value).catch((error) => notifyError(`${t.chatMsgOpenLinkFailed}${String(error)}`))
      } else if (data[MESSAGE] === 'prompt' && typeof data.value === 'string'
        && onSendPrompt && navigator.userActivation?.isActive) {
        const prompt = data.value.trim()
        if (prompt && prompt.length <= MAX_PROMPT_CHARS) {
          onSendPrompt(prompt)
        }
      }
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [src, published, fullscreen, onSendPrompt, t.chatMsgOpenLinkFailed])

  useEffect(() => {
    const dialog = dialogRef.current
    if (fullscreen && src && !failed && !loadFailed && dialog && !dialog.open) dialog.showModal()
  }, [fullscreen, src, failed, loadFailed])

  if (failed || loadFailed) return fallback

  const frame = (ref: Ref<HTMLIFrameElement>, frameSrc: string, className: string, isDialog: boolean) => (
    <iframe
      ref={ref}
      title={title}
      src={frameSrc}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      className={className}
      style={isDialog ? undefined : { height }}
      onLoad={(event) => {
        postTheme(event.currentTarget.contentWindow)
        if (!isDialog) {
          liveLoadedRef.current = true
          if (latestLiveHtmlRef.current !== undefined) {
            lastPatchAtRef.current = Date.now()
            postPatch(event.currentTarget.contentWindow, latestLiveHtmlRef.current)
          }
        }
      }}
      onError={() => isDialog ? setDialogFailed(true) : setLoadFailed(true)}
    />
  )

  return (
    <>
      <div
        className={`group/html not-prose relative my-3${bordered ? ' overflow-hidden rounded-[var(--radius-md)] border border-[var(--theme-surface-border)]' : ''}`}
        data-chat-async-pending={measured ? undefined : 'true'}
      >
        {inlineSrc
          ? frame(attachInlineFrame, inlineSrc, `block w-full border-0 bg-transparent${published ? ' chat-published-html-frame' : ''}`, false)
          : <div style={{ height: clampInitialHeight(initialHeight) }} />}
        <div className="absolute right-0 top-0 flex gap-0.5 rounded-md bg-[var(--theme-surface)] opacity-0 shadow-sm transition-opacity focus-within:opacity-100 group-hover/html:opacity-100">
          {/* 流式实时预览（liveHtml）只往 inline iframe patch DOM：src 是空占位文档，
              调用方也不传 fullscreenHtml，全屏只能拿到空白页，所以此期间禁用全屏按钮。 */}
          <IconButton size="sm" onClick={() => { setDialogPreviewUrl(null); setDialogFailed(false); setFullscreen(true) }} label={t.chatMsgFullscreen} disabled={!src || liveHtml !== undefined}>
            <Maximize2 size={14} strokeWidth={2} />
          </IconButton>
          {onSource && <IconButton size="sm" onClick={onSource} label={t.chatMsgViewSource}>
            <Code2 size={14} strokeWidth={2} />
          </IconButton>}
          <IconButton size="sm" onClick={() => onOpenInBrowser(htmlThemeCss())} label={t.chatMsgOpenInBrowser}>
            <ExternalLink size={14} strokeWidth={2} />
          </IconButton>
        </div>
      </div>
      {fullscreen && src ? (
        <dialog ref={dialogRef} className="kv-modal kv-html-preview-full" aria-label={title}
          onClose={() => setFullscreen(false)}
          onClick={(event) => { if (event.target === event.currentTarget) dialogRef.current?.close() }}>
          <div className="flex justify-end">
            <IconButton size="sm" onClick={() => dialogRef.current?.close()} label={t.chatMsgClose}>
              <X size={14} strokeWidth={2} />
            </IconButton>
          </div>
          {dialogFailed ? (
            <div role="status" className="p-4 text-[13px] text-[var(--text-muted)]">{t.chatMsgFullscreenUnavailable}</div>
          ) : fullscreenSrc ? frame(dialogFrameRef, fullscreenSrc, 'min-h-0 w-full flex-1 border-0 bg-transparent', true)
            : <div role="status" className="p-4 text-[13px] text-[var(--text-muted)]">{t.chatMsgPageLoading}</div>}
        </dialog>
      ) : null}
    </>
  )
}
