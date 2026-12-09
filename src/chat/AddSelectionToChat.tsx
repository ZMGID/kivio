import { useCallback, useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { insertIntoComposer } from './composerInsert'
import { requestDockSideAsk } from './dock/dockPreview'
import { isMac } from './platform'
import { i18n, type Lang } from '../components/i18n'

const BAR_FALLBACK_WIDTH = 228
const BAR_HEIGHT = 36
const VIEWPORT_MARGIN = 8
const SELECTION_GAP = 8

type SelectionAnchor = {
  text: string
  sourceMessageId?: string
  anchorX: number
  top: number
  bottom: number
}

function resolveSelectionRect(range: Range): DOMRect | null {
  if (typeof range.getClientRects === 'function') {
    const rects = Array.from(range.getClientRects()).filter((r) => r.width > 0 || r.height > 0)
    if (rects.length > 0) return rects[rects.length - 1]
  }
  const rect = range.getBoundingClientRect()
  if (rect.width === 0 && rect.height === 0) return null
  return rect
}

/**
 * 划词浮动胶囊：在消息区选中文字后，于选区下方浮出「引用 / 旁路提问」双按钮胶囊，
 * 并支持 Cmd/Ctrl+L 引用、Cmd/Ctrl+E 旁路提问。仅对落在消息气泡（[data-message-id]）内的选区生效。
 */
export function AddSelectionToChat({ containerEl, lang }: { containerEl: HTMLElement | null; lang: Lang }) {
  const [state, setState] = useState<SelectionAnchor | null>(null)
  const stateRef = useRef(state)
  stateRef.current = state
  const barRef = useRef<HTMLDivElement>(null)
  const t = i18n[lang]

  const clearSelectionAndHide = useCallback(() => {
    window.getSelection()?.removeAllRanges()
    setState(null)
  }, [])

  const handleQuote = useCallback(() => {
    const current = stateRef.current
    if (!current?.text) return
    insertIntoComposer(current.text)
    clearSelectionAndHide()
  }, [clearSelectionAndHide])

  const handleSideAsk = useCallback(() => {
    const current = stateRef.current
    if (!current?.text) return
    requestDockSideAsk({
      quote: current.text,
      sourceMessageId: current.sourceMessageId,
    })
    clearSelectionAndHide()
  }, [clearSelectionAndHide])

  useEffect(() => {
    setState(null)
    if (!containerEl) return
    let frame: number | null = null
    let selecting = false

    const resolveFromSelection = () => {
      const sel = window.getSelection()
      const text = sel?.toString().trim() ?? ''
      if (!text || !sel || sel.rangeCount === 0 || sel.isCollapsed) {
        setState(null)
        return
      }
      const anchor = sel.anchorNode
      const el = anchor instanceof Element ? anchor : anchor?.parentElement ?? null
      const inMessage = el?.closest('[data-message-id]')
      if (!inMessage || !containerEl.contains(inMessage)) {
        setState(null)
        return
      }
      const rect = resolveSelectionRect(sel.getRangeAt(0))
      if (!rect) {
        setState(null)
        return
      }
      const sourceMessageId = inMessage.getAttribute('data-message-id') ?? undefined
      setState({
        text,
        sourceMessageId,
        anchorX: rect.right,
        top: rect.top,
        bottom: rect.bottom,
      })
    }

    const cancelResolve = () => {
      if (frame !== null) cancelAnimationFrame(frame)
      frame = null
    }
    const hide = () => {
      cancelResolve()
      setState(null)
    }
    // 浏览器可能在 mouseup 之后才提交选区；键盘选区则根本没有 mouseup。
    // 两个入口共用下一帧读取，拖选过程中不让胶囊挡住鼠标。
    const scheduleResolve = () => {
      cancelResolve()
      frame = requestAnimationFrame(() => {
        frame = null
        resolveFromSelection()
      })
    }
    const onMouseDown = (event: MouseEvent) => {
      if (event.target instanceof Node && barRef.current?.contains(event.target)) return
      selecting = true
      hide()
    }
    const onMouseUp = () => {
      selecting = false
      scheduleResolve()
    }
    const onSelectionChange = () => {
      if (!selecting) scheduleResolve()
    }
    const onBlur = () => {
      selecting = false
      hide()
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (!stateRef.current) return
      if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey) return
      const key = event.key.toLowerCase()
      if (key === 'l') {
        event.preventDefault()
        event.stopPropagation()
        handleQuote()
      } else if (key === 'e') {
        event.preventDefault()
        event.stopPropagation()
        handleSideAsk()
      }
    }

    document.addEventListener('mousedown', onMouseDown, true)
    document.addEventListener('mouseup', onMouseUp, true)
    document.addEventListener('selectionchange', onSelectionChange)
    // 捕获阶段优先拦截：有消息选区时 Cmd/Ctrl+E 带着选区进旁路提问，避免冒泡给无选区全局切换。
    window.addEventListener('keydown', onKeyDown, true)
    window.addEventListener('blur', onBlur)
    // 滚动/切换会话时选区位置失效，直接隐藏。
    containerEl.addEventListener('scroll', hide, true)
    return () => {
      cancelResolve()
      document.removeEventListener('mousedown', onMouseDown, true)
      document.removeEventListener('mouseup', onMouseUp, true)
      document.removeEventListener('selectionchange', onSelectionChange)
      window.removeEventListener('keydown', onKeyDown, true)
      window.removeEventListener('blur', onBlur)
      containerEl.removeEventListener('scroll', hide, true)
    }
  }, [containerEl, handleQuote, handleSideAsk])

  if (!state) return null

  const barWidth = barRef.current?.offsetWidth || BAR_FALLBACK_WIDTH
  const preferredLeft = state.anchorX - 18
  const maxLeft = Math.max(VIEWPORT_MARGIN, window.innerWidth - barWidth - VIEWPORT_MARGIN)
  const left = Math.min(Math.max(VIEWPORT_MARGIN, preferredLeft), maxLeft)

  const belowTop = state.bottom + SELECTION_GAP
  const fitsBelow = belowTop + BAR_HEIGHT <= window.innerHeight - VIEWPORT_MARGIN
  const top = fitsBelow ? belowTop : Math.max(VIEWPORT_MARGIN, state.top - BAR_HEIGHT - SELECTION_GAP)

  const modPrefix = isMac ? '⌘' : 'Ctrl+'
  const quoteShortcut = `${modPrefix}L`
  const sideAskShortcut = `${modPrefix}E`

  return createPortal(
    <div
      ref={barRef}
      role="toolbar"
      aria-label={t.chatSelectionActionsLabel}
      className="kv-selection-bar"
      style={{ position: 'fixed', left, top, zIndex: 60 }}
      // 保住选区：mousedown 默认会清选区并夺焦，阻止它。
      onMouseDown={(e) => e.preventDefault()}
    >
      <button
        type="button"
        className="kv-selection-bar__btn"
        aria-keyshortcuts={isMac ? 'Meta+L' : 'Control+L'}
        onClick={handleQuote}
      >
        <span className="kv-selection-bar__label">{t.chatSelectionQuote}</span>
        <kbd className="kv-selection-bar__kbd">{quoteShortcut}</kbd>
      </button>
      <span className="kv-selection-bar__divider" aria-hidden="true" />
      <button
        type="button"
        className="kv-selection-bar__btn"
        aria-keyshortcuts={isMac ? 'Meta+E' : 'Control+E'}
        onClick={handleSideAsk}
      >
        <span className="kv-selection-bar__label">{t.chatSelectionSideAsk}</span>
        <kbd className="kv-selection-bar__kbd">{sideAskShortcut}</kbd>
      </button>
    </div>,
    document.body,
  )
}
