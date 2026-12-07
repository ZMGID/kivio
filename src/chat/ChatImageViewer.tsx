import { notifyError } from '../components/appNoticeStore'
import { useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { save } from '@tauri-apps/plugin-dialog'
import { ArrowLeft, Check, Clipboard, Download, Minus, Plus, RotateCcw } from 'lucide-react'
import type { ChatImageViewerItem } from './imageViewer'
import { loadArtifactOriginalDataUrl } from './attachmentPreview'
import { base64FromDataUrl, imageExtension } from './imageData'
import { api } from '../api/tauri'
import { Button, IconButton } from '../components/Button'
import { useT } from '../components/i18n'

type ChatImageViewerProps = {
  item: ChatImageViewerItem
  onClose: () => void
  /** Windows / Linux：工具栏并入顶层 ChatTitlebar，不叠第二条顶栏。 */
  toolbarInTitlebar?: boolean
  toolbarHost?: HTMLDivElement | null
  usesNativeTitlebar?: boolean
  sidebarCollapsed?: boolean
  titlebarMacInsetClass?: string
}

const MIN_ZOOM = 0.5
const MAX_ZOOM = 3
const ZOOM_STEP = 0.25

function clampZoom(next: number) {
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, Number(next.toFixed(2))))
}

export function ChatImageViewer({
  item,
  onClose,
  toolbarInTitlebar = false,
  toolbarHost = null,
  usesNativeTitlebar = false,
  sidebarCollapsed = false,
  titlebarMacInsetClass = '',
}: ChatImageViewerProps) {
  const t = useT()
  const [zoom, setZoom] = useState(1)
  // 先显示缩略图(item.src),若有 path 则懒加载全分辨率原图并替换。
  const [original, setOriginal] = useState<{ key: string; src: string | null; failed: boolean } | null>(null)
  const [retryOriginal, setRetryOriginal] = useState(0)
  const [copied, setCopied] = useState(false)
  const copiedTimerRef = useRef<number | null>(null)
  useEffect(() => () => {
    if (copiedTimerRef.current !== null) window.clearTimeout(copiedTimerRef.current)
  }, [])
  const title = item.name || item.alt || t.chatImageAttachment
  const imageKey = `${item.conversationId ?? ''}\u0000${item.path ?? ''}\u0000${item.src.length}:${item.src.slice(-64)}`
  const fullSrc = original?.key === imageKey ? original.src : null
  const originalFailed = original?.key === imageKey && original.failed
  // 有原图路径时，复制和另存必须等原图读取成功。
  const activeSrc = fullSrc ?? item.src
  const base64 = item.path && !fullSrc ? null : base64FromDataUrl(activeSrc)

  const handleCopy = async () => {
    if (!base64) return
    try {
      const result = await api.lensCopyImageToClipboard(base64)
      if (!result.success) {
        void notifyError(t.chatImageCopyFailed.replace('{error}', () => result.error ?? t.chatUnknownError))
        return
      }
      setCopied(true)
      if (copiedTimerRef.current !== null) window.clearTimeout(copiedTimerRef.current)
      copiedTimerRef.current = window.setTimeout(() => {
        copiedTimerRef.current = null
        setCopied(false)
      }, 1200)
    } catch (error) {
      void notifyError(t.chatImageCopyFailed.replace('{error}', () => String(error)))
    }
  }

  const handleSave = async () => {
    if (!base64) return
    try {
      const ext = imageExtension(activeSrc, item.name)
      const path = await save({
        defaultPath: item.name || `image.${ext}`,
        filters: [{ name: 'Image', extensions: [ext] }],
      })
      if (!path) return
      const result = await api.lensSaveAnnotatedPng(base64, path)
      if (!result.success) void notifyError(t.chatImageSaveFailed.replace('{error}', () => result.error ?? t.chatUnknownError))
    } catch (error) {
      void notifyError(t.chatImageSaveFailed.replace('{error}', () => String(error)))
    }
  }

  useEffect(() => {
    setZoom(1)
  }, [item.src])

  useEffect(() => {
    setOriginal({ key: imageKey, src: null, failed: false })
    if (!item.path) return
    let cancelled = false
    void loadArtifactOriginalDataUrl(
      { path: item.path },
      item.conversationId,
    ).then((src) => {
      if (!cancelled) setOriginal({ key: imageKey, src, failed: !src })
    })
    return () => {
      cancelled = true
    }
  }, [item.path, item.conversationId, item.src, imageKey, retryOriginal])

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        onClose()
        return
      }
      if (event.metaKey || event.ctrlKey || event.altKey) return
      const target = event.target as HTMLElement | null
      if (target?.closest('input, textarea, [contenteditable]')) return
      if (event.key === '+' || event.key === '=') {
        event.preventDefault()
        setZoom((value) => clampZoom(value + ZOOM_STEP))
      } else if (event.key === '-') {
        event.preventDefault()
        setZoom((value) => clampZoom(value - ZOOM_STEP))
      } else if (event.key === '0') {
        event.preventDefault()
        setZoom(1)
      }
    }
    window.addEventListener('keydown', handleKeyDown)
    return () => window.removeEventListener('keydown', handleKeyDown)
  }, [onClose])

  const toolbarContent = (
    <div
      className="flex min-w-0 flex-1 items-center gap-2"
      data-tauri-drag-region
    >
      <div className="flex min-w-0 flex-1 items-center gap-1.5" data-tauri-drag-region>
        <IconButton
          size="sm"
          variant="ghost"
          onClick={onClose}
          data-tauri-drag-region="false"
          label={t.chatImageBack}
        >
          <ArrowLeft size={15} strokeWidth={1.9} />
        </IconButton>
        <span
          className="truncate text-[13px] font-medium text-[var(--text)]"
          title={title}
        >
          {title}
        </span>
        {originalFailed ? (
          <span
            className="inline-flex shrink-0 items-center gap-1 rounded-md bg-[var(--theme-surface-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--warning)]"
            data-tauri-drag-region="false"
          >
            <span>{t.chatImageOriginalFailed}</span>
            <IconButton
              size="xs"
              variant="ghost"
              label={t.chatImageRetryOriginal}
              onClick={() => setRetryOriginal((value) => value + 1)}
            >
              <RotateCcw size={12} />
            </IconButton>
          </span>
        ) : item.path && !fullSrc ? (
          <span className="shrink-0 text-[11px] text-[var(--text-faint)]">
            {t.chatImageOriginalLoading}
          </span>
        ) : (
          <kbd
            className="hidden shrink-0 select-none rounded border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] px-1.5 py-0.5 font-sans text-[10px] leading-none text-[var(--text-faint)] sm:inline-block"
            title={t.chatImageEscBack}
          >
            Esc
          </kbd>
        )}
      </div>

      <div
        className="flex shrink-0 items-center gap-1"
        data-tauri-drag-region="false"
      >
        <div
          className="flex items-center gap-0.5 rounded-lg bg-[var(--theme-surface-soft)] p-0.5 ring-1 ring-inset ring-[var(--theme-surface-border)]/70"
          role="group"
          aria-label={t.chatImageViewerLabel}
        >
          <IconButton
            size="sm"
            variant="ghost"
            disabled={zoom <= MIN_ZOOM}
            onClick={() => setZoom((value) => clampZoom(value - ZOOM_STEP))}
            label={t.chatImageZoomOut}
          >
            <Minus size={14} strokeWidth={1.9} />
          </IconButton>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => setZoom(1)}
            aria-label={t.chatImageZoomReset}
            title={t.chatImageZoomReset}
            className="tabular-nums"
          >
            {Math.round(zoom * 100)}%
          </Button>
          <IconButton
            size="sm"
            variant="ghost"
            disabled={zoom >= MAX_ZOOM}
            onClick={() => setZoom((value) => clampZoom(value + ZOOM_STEP))}
            label={t.chatImageZoomIn}
          >
            <Plus size={14} strokeWidth={1.9} />
          </IconButton>
        </div>

        <span aria-hidden="true" className="mx-0.5 h-4 w-px bg-[var(--theme-surface-border)]" />

        <IconButton
          size="sm"
          variant="ghost"
          onClick={() => void handleCopy()}
          disabled={!base64}
          label={t.chatImageCopy}
        >
          {copied ? (
            <Check size={15} strokeWidth={2} className="chat-motion-pop text-[var(--success)]" />
          ) : (
            <Clipboard size={15} strokeWidth={1.85} />
          )}
        </IconButton>
        <IconButton
          size="sm"
          variant="ghost"
          onClick={() => void handleSave()}
          disabled={!base64}
          label={t.chatImageSaveAsButton}
        >
          <Download size={15} strokeWidth={1.85} />
        </IconButton>
      </div>
    </div>
  )

  const inlineHeaderClass = usesNativeTitlebar
    ? `chat-titlebar-row flex shrink-0 items-center border-b border-[var(--theme-surface-border)]/70 bg-[var(--theme-surface)] ${
      sidebarCollapsed
        ? `${titlebarMacInsetClass} chat-titlebar-row--collapsed-mac pr-3`
        : 'pl-4 pr-3'
    }`
    : 'flex h-12 shrink-0 items-center border-b border-[var(--theme-surface-border)]/70 bg-[var(--theme-surface)] px-3'

  return (
    <section
      className={`kv-modal-scrim chat-motion-pane-in flex min-h-0 flex-1 flex-col${
        toolbarInTitlebar ? ' border-t border-[var(--theme-surface-border)]/70' : ''
      }`}
      aria-label={t.chatImageViewerLabel}
    >
      {toolbarInTitlebar
        ? (toolbarHost ? createPortal(toolbarContent, toolbarHost) : null)
        : (
          <header className={inlineHeaderClass} data-tauri-drag-region>
            {toolbarContent}
          </header>
        )}
      <div
        className="custom-scrollbar min-h-0 flex-1 cursor-pointer overflow-auto px-6 py-6"
        onClick={(event) => {
          if (!(event.target instanceof HTMLImageElement)) onClose()
        }}
      >
        <div className="flex min-h-full items-center justify-center">
          <img
            src={fullSrc ?? item.src}
            alt={item.alt ?? ''}
            className="block cursor-default rounded-lg bg-[var(--theme-surface)] shadow-md ring-1 ring-black/8 dark:ring-white/10"
            style={{
              width: zoom <= 1 ? 'auto' : `${zoom * 100}%`,
              maxWidth: zoom <= 1 ? '100%' : 'none',
              maxHeight: zoom <= 1 ? 'calc(100vh - 6.5rem)' : 'none',
              // 连续放大/缩小步进（%↔%）平滑过渡；auto↔% 边界为 width 模型固有限制，瞬跳。
              transition: 'width var(--kv-dur-fast) var(--kv-ease-out)',
            }}
          />
        </div>
      </div>
    </section>
  )
}
