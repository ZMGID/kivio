import { useEffect, useRef } from 'react'

/**
 * 弹窗 Esc 关闭（不抢原生 `<dialog>` 或已打开的下拉列表）。
 * 配合弹窗容器上的 `data-own-escape`，避免 SettingsShell 捕获阶段直接关掉整个设置页。
 */
export function useModalEscape(onClose: () => void, active = true) {
  const onCloseRef = useRef(onClose)
  onCloseRef.current = onClose
  useEffect(() => {
    if (!active) return
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return
      if (document.querySelector('dialog[open], [role="listbox"][data-own-escape]')) return
      event.preventDefault()
      event.stopPropagation()
      onCloseRef.current()
    }
    document.addEventListener('keydown', handleKeyDown)
    return () => document.removeEventListener('keydown', handleKeyDown)
  }, [active])
}
