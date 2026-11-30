// 工作区面板浮层的进出场：复用全局 chat-motion-popover / -out / -menu-cascade，reduced-motion 由全局兜底。
import { useEffect, useState } from 'react'

/** 退场动画（--kv-dur-fast = 150ms）播完再卸载。 */
const EXIT_MS = 170

/** 手动关闭时保留退场动画；切换作用域时直接采用新状态。 */
export function usePresence(open: boolean, reset = false) {
  const [present, setPresent] = useState(open)
  if (reset && present !== open) setPresent(open)
  useEffect(() => {
    if (open) {
      setPresent(true)
      return
    }
    const timer = window.setTimeout(() => setPresent(false), EXIT_MS)
    return () => window.clearTimeout(timer)
  }, [open])
  return { present: open || present, closing: !open && present }
}

export function motionClass(closing: boolean) {
  return closing ? 'chat-motion-popover-out pointer-events-none' : 'chat-motion-popover chat-motion-menu-cascade'
}
