import { forwardRef, useImperativeHandle, useRef, type ReactNode } from 'react'
import { observeElementRect as defaultObserveElementRect, useVirtualizer } from '@tanstack/react-virtual'

export type FixedVirtualListHandle = {
  readonly scrollOffset: number
  scrollToIndex: (index: number, options?: { align?: 'start' | 'center' | 'end' | 'auto' }) => void
}

type FixedVirtualListProps = {
  count: number
  rowHeight: number
  renderRow: (index: number) => ReactNode
  getItemKey?: (index: number) => string | number
  header?: ReactNode
  footer?: ReactNode
  className?: string
  overscan?: number
  /** 允许单视口内同时横向滚动（如不换行代码查看器），避免嵌套滚动容器冲突。 */
  horizontalScroll?: boolean
}

/**
 * 固定行高虚拟滚动列表，统一复用 `@tanstack/react-virtual`（替代独立的 `virtua` 依赖）。
 * 仅实例化可视区行节点，并支持 `scrollToIndex`。
 */
export const FixedVirtualList = forwardRef<FixedVirtualListHandle, FixedVirtualListProps>(
  function FixedVirtualList(
    {
      count,
      rowHeight,
      renderRow,
      getItemKey,
      header,
      footer,
      className = 'custom-scrollbar h-full',
      overscan = 8,
      horizontalScroll = false,
    },
    ref,
  ) {
    const scrollRef = useRef<HTMLDivElement>(null)
    const virtualizer = useVirtualizer({
      count,
      getScrollElement: () => scrollRef.current,
      estimateSize: () => rowHeight,
      getItemKey,
      overscan,
      initialRect: { width: 360, height: 600 },
      observeElementRect: (instance, cb) =>
        defaultObserveElementRect(instance, (rect) =>
          cb({
            width: rect.width || 360,
            height: rect.height || 600,
          }),
        ),
    })

    useImperativeHandle(ref, () => ({
      get scrollOffset() {
        return scrollRef.current?.scrollTop ?? 0
      },
      scrollToIndex(index, options) {
        if (index < 0 || index >= count) return
        virtualizer.scrollToIndex(index, { align: options?.align ?? 'auto' })
      },
    }), [count, virtualizer])

    const items = virtualizer.getVirtualItems()
    return (
      <div
        ref={scrollRef}
        className={`${className} ${horizontalScroll ? 'overflow-auto' : 'overflow-y-auto overflow-x-hidden'}`}
      >
        {header}
        {count > 0 && (
          <div
            style={{
              height: `${virtualizer.getTotalSize()}px`,
              position: 'relative',
              width: horizontalScroll ? 'max-content' : '100%',
              minWidth: '100%',
            }}
          >
            {items.map((item) => (
              <div
                key={item.key}
                data-index={item.index}
                style={{
                  position: 'absolute',
                  top: 0,
                  left: 0,
                  width: horizontalScroll ? 'max-content' : '100%',
                  minWidth: '100%',
                  height: `${item.size}px`,
                  transform: `translateY(${item.start}px)`,
                }}
              >
                {renderRow(item.index)}
              </div>
            ))}
          </div>
        )}
        {footer}
      </div>
    )
  },
)
