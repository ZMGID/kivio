import { useCallback, useLayoutEffect, useRef, useState } from 'react'
import type { AnimationEvent } from 'react'

/**
 * 让浮层「关闭时」先播退场动画，再真正卸载——无需改父组件的 `{open && <X/>}` 挂载逻辑。
 *
 * 用法：组件内部把所有关闭触发（Esc / 点外部 / 取消按钮 / 菜单项动作后）改成调用 `startClose`，
 * 根元素在 `closing` 时挂退场 class（如 chat-motion-modal-out / chat-motion-popover-out）并绑定
 * `onAnimationEnd={onAnimationEnd}`。动画结束（或 `fallbackMs` 超时兜底，防 animationend 不触发时
 * 浮层关不掉）后调用真实 `onClose`，父级再卸载。
 * 菜单可传 `cancelOnUnmount`，让退场回调只作用于本次挂载。
 *
 * reduced-motion 下退场动画被全局兜底压到 0.01ms，animationend 仍会触发，卸载不卡。
 */
export function useCloseAnimation(onClose: () => void, { fallbackMs = 320, cancelOnUnmount = false } = {}) {
  const [closing, setClosing] = useState(false)
  const doneRef = useRef(false)
  const timeoutRef = useRef<number>()

  useLayoutEffect(() => {
    if (!cancelOnUnmount) return
    doneRef.current = false
    return () => {
      doneRef.current = true
      window.clearTimeout(timeoutRef.current)
      timeoutRef.current = undefined
    }
  }, [cancelOnUnmount])

  const finish = useCallback(() => {
    if (doneRef.current) return
    doneRef.current = true
    window.clearTimeout(timeoutRef.current)
    timeoutRef.current = undefined
    onClose()
  }, [onClose])

  const startClose = useCallback(() => {
    if (doneRef.current || timeoutRef.current !== undefined) return
    timeoutRef.current = window.setTimeout(finish, fallbackMs)
    setClosing(true)
  }, [finish, fallbackMs])

  const onAnimationEnd = useCallback(
    (e: AnimationEvent) => {
      // 只认根元素自身的退场动画，忽略子元素冒泡上来的 animationend
      if (e.target === e.currentTarget && closing) finish()
    },
    [closing, finish],
  )

  return { closing, startClose, onAnimationEnd }
}
