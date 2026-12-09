import { isValidElement, memo, useLayoutEffect, useMemo, useRef, useState, type ReactElement } from 'react'

// Keep one continuous conversation scrollbar. Offscreen process rows reserve their
// measured height so scrolling back to a tool doesn't require opening a new page.
const rowsPerBlock = 16

type SharedViewportObserver = {
  observer: IntersectionObserver
  callbacks: Map<Element, (entry: IntersectionObserverEntry) => void>
}
const sharedViewportObservers = new WeakMap<HTMLElement, SharedViewportObserver>()

function observeInViewport(
  viewport: HTMLElement,
  element: HTMLElement,
  callback: (entry: IntersectionObserverEntry) => void,
): () => void {
  let shared = sharedViewportObservers.get(viewport)
  if (!shared) {
    const callbacks = new Map<Element, (entry: IntersectionObserverEntry) => void>()
    const observer = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        callbacks.get(entry.target)?.(entry)
      }
    }, { root: viewport, rootMargin: '100% 0px' })
    shared = { observer, callbacks }
    sharedViewportObservers.set(viewport, shared)
  }
  shared.callbacks.set(element, callback)
  shared.observer.observe(element)
  return () => {
    shared.callbacks.delete(element)
    shared.observer.unobserve(element)
    if (shared.callbacks.size === 0) {
      shared.observer.disconnect()
      sharedViewportObservers.delete(viewport)
    }
  }
}

const WorkBlock = memo(function WorkBlock({ rows, estimatedHeight, liveTail }: {
  rows: ReactElement[]
  estimatedHeight: number
  liveTail: boolean
}) {
  const block = useRef<HTMLDivElement>(null)
  const measured = useRef<number | undefined>(undefined)
  const [visible, setVisible] = useState(liveTail || typeof IntersectionObserver === 'undefined')
  const [focused, setFocused] = useState(false)
  const anchor = useRef<{ viewport: HTMLElement; height: number } | null>(null)
  useLayoutEffect(() => {
    const element = block.current
    if (!element || liveTail || typeof IntersectionObserver === 'undefined') return
    const viewport = element.closest<HTMLElement>('[data-work-scroll], .chat-message-group-col-body, .chat-scroll-viewport')
    if (!viewport) {
      setVisible(true)
      return
    }
    return observeInViewport(viewport, element, (entry) => {
      if (!entry.isIntersecting && element.firstElementChild) {
        const height = element.getBoundingClientRect().height
        if (height > 0) measured.current = height
      }
      if (entry.isIntersecting && !element.firstElementChild
        && entry.boundingClientRect.bottom <= viewport.getBoundingClientRect().top) {
        anchor.current = { viewport, height: entry.boundingClientRect.height }
      }
      setVisible(entry.isIntersecting)
    })
  }, [liveTail])
  useLayoutEffect(() => {
    const saved = anchor.current
    anchor.current = null
    if (saved && visible && block.current) {
      saved.viewport.scrollTop += block.current.getBoundingClientRect().height - saved.height
    }
  }, [visible])
  const workSources = useMemo(() => {
    const encoded: string[] = []
    for (const row of rows) {
      const source = (row.props as { 'data-chat-work-source'?: string })['data-chat-work-source']
      if (source) encoded.push(encodeURIComponent(source))
    }
    return encoded.length > 0 ? encoded.join(' ') : undefined
  }, [rows])
  const mounted = liveTail || visible || focused
  return <div ref={block} className="space-y-1.5" data-chat-work-block={String(rows[0].key)}
    data-chat-work-sources={workSources}
    onFocusCapture={() => setFocused(true)}
    onBlurCapture={event => {
      if (event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return
      if (!visible) {
        const height = event.currentTarget.getBoundingClientRect().height
        if (height > 0) measured.current = height
      }
      setFocused(false)
    }}
    style={mounted ? undefined : { height: measured.current ?? estimatedHeight }}>
    {mounted && rows}
  </div>
}, (prev, next) => (
  prev.liveTail === next.liveTail
  && prev.estimatedHeight === next.estimatedHeight
  && (prev.rows === next.rows || (
    prev.rows.length === next.rows.length
    && prev.rows.every((row, index) => row === next.rows[index])
  ))
))

function sameElementProps(a: Record<string, unknown>, b: Record<string, unknown>): boolean {
  if (a === b) return true
  let countA = 0
  for (const key in a) {
    countA++
    if (key === 'children') {
      const childA = a.children
      const childB = b.children
      if (Object.is(childA, childB)) continue
      if (isValidElement(childA) && isValidElement(childB) && sameRowElement(childA, childB)) continue
      return false
    }
    if (!Object.is(a[key], b[key]) || !(key in b)) return false
  }
  let countB = 0
  for (const key in b) {
    void key
    countB++
  }
  return countA === countB
}

function sameRowElement(prev: ReactElement, next: ReactElement): boolean {
  if (prev === next) return true
  return prev.type === next.type
    && prev.key === next.key
    && sameElementProps(prev.props as Record<string, unknown>, next.props as Record<string, unknown>)
}

// Batch consecutive deferrable rows. Interactive deliveries and the live tail stay mounted.
export function WorkTimelineWindow({ rows, canDefer, rowHeight }: {
  rows: ReactElement[]
  canDefer?: (row: ReactElement) => boolean
  rowHeight: number
}) {
  const prevRowsRef = useRef<Map<string, ReactElement>>(new Map())
  const prevBlocksRef = useRef<Map<string, ReactElement[]>>(new Map())
  const nextRowCache = new Map<string, ReactElement>()
  const stabilized = new Array<ReactElement>(rows.length)
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i]
    const rowKey = row.key != null ? String(row.key) : `__idx_${i}`
    const prev = prevRowsRef.current.get(rowKey)
    const chosen = prev && sameRowElement(prev, row) ? prev : row
    stabilized[i] = chosen
    nextRowCache.set(rowKey, chosen)
  }
  prevRowsRef.current = nextRowCache

  if (stabilized.length <= rowsPerBlock) return stabilized
  const nextBlockCache = new Map<string, ReactElement[]>()
  const result: ReactElement[] = []
  let start = 0
  while (start < stabilized.length) {
    if (canDefer && !canDefer(stabilized[start])) {
      result.push(stabilized[start++])
      continue
    }
    let end = start + 1
    while (end < stabilized.length && (!canDefer || canDefer(stabilized[end]))) end++
    for (let index = start; index < end; index += rowsPerBlock) {
      const slice = stabilized.slice(index, Math.min(index + rowsPerBlock, end))
      const blockKey = 'work-block-' + slice[0].key
      const prevBlock = prevBlocksRef.current.get(blockKey)
      const block = prevBlock
        && prevBlock.length === slice.length
        && prevBlock.every((item, idx) => item === slice[idx])
        ? prevBlock
        : slice
      nextBlockCache.set(blockKey, block)
      result.push(<WorkBlock key={blockKey} rows={block}
        estimatedHeight={rowHeight * block.length} liveTail={end - start <= rowsPerBlock * 3 || index + rowsPerBlock >= end} />)
    }
    start = end
  }
  prevBlocksRef.current = nextBlockCache
  return result
}
