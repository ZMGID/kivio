import { useEffect, useState, type ReactNode } from 'react'

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined'
    && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches === true
  )
}

/**
 * 60fps CSS Grid 0fr <-> 1fr 折叠容器。
 * 打开时同步挂载子节点，常规模式下在下一帧平滑展开至 1fr，reduced-motion 下瞬时到位。
 */
export function SmoothCollapse({
  open,
  children,
  className = '',
}: {
  open: boolean
  children: ReactNode
  className?: string
}) {
  const [mounted, setMounted] = useState(open)
  const [animOpen, setAnimOpen] = useState(open)

  useEffect(() => {
    const reduced = prefersReducedMotion()
    if (open) {
      setMounted(true)
      if (reduced) {
        setAnimOpen(true)
        return
      }
      const raf = window.requestAnimationFrame(() => setAnimOpen(true))
      return () => window.cancelAnimationFrame(raf)
    }
    setAnimOpen(false)
    if (reduced) {
      setMounted(false)
      return
    }
    const timer = window.setTimeout(() => setMounted(false), 210)
    return () => window.clearTimeout(timer)
  }, [open])

  if (!open && !mounted) return null
  const isExpanded = animOpen || (open && prefersReducedMotion())

  return (
    <div className={`kv-bot-collapse ${isExpanded ? 'is-open' : ''} ${className}`.trim()}>
      <div className="kv-bot-collapse-clip">
        <div className="kv-bot-collapse-body">{children}</div>
      </div>
    </div>
  )
}
