import { forwardRef, useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { createPortal } from 'react-dom'
import { Check, ChevronDown, ExternalLink, Search, X } from 'lucide-react'
import { formatHotkey, getPlatform, type SelectOption } from './utils'
import { Button, IconButton } from '../components/Button'
import { copyToClipboard, readClipboardText } from '../utils/clipboard'
import { TextEditContextMenu } from './TextEditContextMenu'

const MENU_GAP = 6
const MENU_MARGIN = 8
const MENU_MAX_HEIGHT = 260
/** 退场动画（--kv-dur-fast）播完再卸载；animationend 未触发时的兜底。 */
const MENU_EXIT_MS = 200

type SelectMenuRect = {
  left: number
  top?: number
  bottom?: number
  width: number
  maxHeight: number
}

function useSelectMenuRect(
  open: boolean,
  value: string,
  optionsLength: number,
  triggerRef: RefObject<HTMLElement | null>,
  minWidth = 0,
  compact = false,
) {
  const [menuRect, setMenuRect] = useState<SelectMenuRect | null>(null)

  const updateMenuRect = useCallback(() => {
    const trigger = triggerRef.current
    if (!trigger) return
    const rect = trigger.getBoundingClientRect()
    const dialog = trigger.closest<HTMLDialogElement>('dialog[open]')
    const dialogRect = dialog?.getBoundingClientRect()
    const hasDialogBounds = Boolean(dialogRect && dialogRect.width > 0 && dialogRect.height > 0)
    const minX = hasDialogBounds ? Math.max(MENU_MARGIN, dialogRect!.left + MENU_MARGIN) : MENU_MARGIN
    const maxX = hasDialogBounds ? Math.min(window.innerWidth - MENU_MARGIN, dialogRect!.right - MENU_MARGIN) : window.innerWidth - MENU_MARGIN
    const minY = hasDialogBounds ? Math.max(MENU_MARGIN, dialogRect!.top + MENU_MARGIN) : MENU_MARGIN
    const maxY = hasDialogBounds ? Math.min(window.innerHeight - MENU_MARGIN, dialogRect!.bottom - MENU_MARGIN) : window.innerHeight - MENU_MARGIN
    const maxSpanX = Math.max(0, maxX - minX)
    const width = minWidth ? Math.min(Math.max(rect.width, minWidth), maxSpanX) : (hasDialogBounds ? Math.min(rect.width, maxSpanX) : rect.width)
    const anchorLeft = compact ? rect.right - width : rect.left
    const clampLeft = Boolean(minWidth || hasDialogBounds)
    const viewportLeft = clampLeft ? Math.max(minX, Math.min(anchorLeft, maxX - width)) : rect.left
    const spaceBelow = maxY - rect.bottom - MENU_GAP
    const spaceAbove = rect.top - MENU_GAP - minY
    // 默认向下展开；下方空间不足且上方更宽裕时向上翻转。
    const desiredHeight = Math.min(MENU_MAX_HEIGHT, optionsLength * (compact ? 24 : 28) + 10)
    const flipUp = spaceBelow < desiredHeight && spaceAbove > spaceBelow
    const available = Math.max(flipUp ? spaceAbove : spaceBelow, 0)
    const maxHeight = Math.min(MENU_MAX_HEIGHT, available)
    // dialog 入场动画期间若带有 transform，fixed 子节点会以 dialog padding-box 为包含块。
    const dialogTransformed = Boolean(dialog && hasDialogBounds && getComputedStyle(dialog).transform !== 'none')
    const offsetX = dialogTransformed ? dialogRect!.left + dialog!.clientLeft : 0
    const offsetY = dialogTransformed ? dialogRect!.top + dialog!.clientTop : 0
    const containingHeight = dialogTransformed ? dialog!.clientHeight : window.innerHeight
    const left = viewportLeft - offsetX
    if (flipUp) {
      // 用 bottom 定位让菜单底边贴着按钮向上生长，避免 top 计算后恒等于 MENU_MARGIN 导致飞到窗口顶部。
      setMenuRect({ left, bottom: containingHeight - (rect.top - offsetY) + MENU_GAP, width, maxHeight })
    } else {
      setMenuRect({ left, top: rect.bottom - offsetY + MENU_GAP, width, maxHeight })
    }
  }, [triggerRef, minWidth, compact, optionsLength])

  useLayoutEffect(() => {
    if (open) updateMenuRect()
    else setMenuRect(null)
  }, [open, value, optionsLength, updateMenuRect])

  return { menuRect, updateMenuRect }
}

/**
 * 开关切换组件 — on 态用 brand 蓝，slider 加双层阴影
 */
export function Toggle({ checked, onChange, disabled, ariaLabel }: { checked: boolean; onChange: (v: boolean) => void; disabled?: boolean; ariaLabel?: string }) {
  return (
    <button
      type="button"
      onClick={() => !disabled && onChange(!checked)}
      disabled={disabled}
      aria-label={ariaLabel}
      role="switch"
      aria-checked={checked}
      className={`kv-toggle ${checked ? 'on' : ''}`}
      data-tauri-drag-region="false"
    />
  )
}

/** 下拉菜单开合 + 点外关闭 + Esc，Select / SuggestInput 共用。 */
function useSelectMenuOpen(
  open: boolean,
  setOpen: (open: boolean) => void,
  triggerRef: RefObject<HTMLElement | null>,
  menuRef: RefObject<HTMLElement | null>,
  updateMenuRect: () => void,
  /** Esc 关闭后还焦点的元素；锚点本身不可聚焦（SuggestInput 的整行）时单独指定。 */
  returnFocusRef: RefObject<HTMLElement | null> = triggerRef,
) {
  useEffect(() => {
    if (!open) return
    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target as Node
      if (triggerRef.current?.contains(target) || menuRef.current?.contains(target)) return
      setOpen(false)
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        setOpen(false)
        returnFocusRef.current?.focus()
      }
    }
    const handleLayoutChange = () => updateMenuRect()
    const handleScroll = (event: Event) => {
      const target = event.target
      if (menuRef.current && target instanceof Node && menuRef.current.contains(target)) return
      const trigger = triggerRef.current
      if (trigger && target instanceof HTMLElement && target.contains(trigger)) {
        const triggerBounds = trigger.getBoundingClientRect()
        const scrollerBounds = target.getBoundingClientRect()
        if (scrollerBounds.height > 0 && (triggerBounds.bottom <= scrollerBounds.top || triggerBounds.top >= scrollerBounds.bottom)) {
          const focusWasInMenu = Boolean(menuRef.current && document.activeElement && menuRef.current.contains(document.activeElement))
          setOpen(false)
          if (focusWasInMenu) returnFocusRef.current?.focus({ preventScroll: true })
          return
        }
      }
      updateMenuRect()
    }
    const dialog = triggerRef.current?.closest('dialog[open]')

    document.addEventListener('pointerdown', handlePointerDown)
    document.addEventListener('keydown', handleKeyDown)
    window.addEventListener('resize', handleLayoutChange)
    window.addEventListener('scroll', handleScroll, true)
    dialog?.addEventListener('animationend', handleLayoutChange)
    return () => {
      document.removeEventListener('pointerdown', handlePointerDown)
      document.removeEventListener('keydown', handleKeyDown)
      window.removeEventListener('resize', handleLayoutChange)
      window.removeEventListener('scroll', handleScroll, true)
      dialog?.removeEventListener('animationend', handleLayoutChange)
    }
  }, [open, setOpen, triggerRef, menuRef, updateMenuRect, returnFocusRef])
}

/** 与 Select 同款的选项菜单（portal）。 */
function SelectMenuPortal({
  open,
  triggerRef,
  menuRef,
  menuRect,
  options,
  value,
  onPick,
  onClose,
  compact = false,
}: {
  open: boolean
  triggerRef: RefObject<HTMLElement | null>
  menuRef: RefObject<HTMLDivElement | null>
  menuRect: SelectMenuRect | null
  options: SelectOption[]
  value: string
  onPick: (value: string) => void
  /** Tab 离开菜单时关闭并把焦点还给触发器。 */
  onClose: () => void
  compact?: boolean
}) {
  // 关闭后保留一个退场动画的挂载期；退场中的菜单不可交互、不进无障碍树。
  const lastRectRef = useRef<SelectMenuRect | null>(null)
  if (menuRect) lastRectRef.current = menuRect
  const activeRect = menuRect ?? lastRectRef.current
  const [mounted, setMounted] = useState(false)
  if (open && menuRect && !mounted) setMounted(true)
  const closing = !open && mounted
  useEffect(() => {
    if (!closing) return
    const timer = window.setTimeout(() => setMounted(false), MENU_EXIT_MS)
    return () => window.clearTimeout(timer)
  }, [closing])

  useLayoutEffect(() => {
    if (!open || !activeRect) return
    const menu = menuRef.current
    const selected = menu?.querySelector<HTMLElement>('[aria-selected="true"]')
    if (menu && selected) {
      menu.scrollTop = Math.max(0, selected.offsetTop - (menu.clientHeight - selected.offsetHeight) / 2)
    }
  }, [open, value, activeRect, menuRef])

  // 打开即把焦点放到当前项（没有则第一项），方向键可以直接移动，与原生下拉一致。
  useLayoutEffect(() => {
    if (!open || !menuRect) return
    const menu = menuRef.current
    const target = menu?.querySelector<HTMLElement>('[aria-selected="true"]') ?? menu?.querySelector<HTMLElement>('[role="option"]')
    target?.focus({ preventScroll: true })
  }, [open, menuRect, menuRef])

  const handleMenuKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape') {
      event.preventDefault()
      event.stopPropagation()
      onClose()
      return
    }
    if (event.key === 'Tab') {
      event.preventDefault()
      onClose()
      return
    }
    const items = Array.from(event.currentTarget.querySelectorAll<HTMLElement>('[role="option"]'))
    if (items.length === 0) return
    const current = items.indexOf(document.activeElement as HTMLElement)
    let next = -1
    if (event.key === 'ArrowDown') next = Math.min(current + 1, items.length - 1)
    else if (event.key === 'ArrowUp') next = Math.max(current - 1, 0)
    else if (event.key === 'Home') next = 0
    else if (event.key === 'End') next = items.length - 1
    else if (event.key.length === 1 && event.key !== ' ' && !event.ctrlKey && !event.metaKey && !event.altKey) {
      // 首字母跳转：从当前项之后循环查找。
      const needle = event.key.toLowerCase()
      for (let step = 1; step <= items.length; step++) {
        const index = (Math.max(current, 0) + step) % items.length
        if (items[index].textContent?.trim().toLowerCase().startsWith(needle)) { next = index; break }
      }
      if (next < 0) return
    } else return
    event.preventDefault()
    items[next].focus({ preventScroll: true })
    items[next].scrollIntoView?.({ block: 'nearest' })
  }

  if ((!open && !mounted) || !activeRect) return null
  const flipUp = activeRect.bottom !== undefined
  return createPortal(
    <div
      ref={menuRef as React.RefObject<HTMLDivElement>}
      role="listbox"
      aria-hidden={closing || undefined}
      data-own-escape={open ? '' : undefined}
      className={`kv-select-menu ${compact ? 'sm' : ''} ${closing ? 'chat-motion-popover-out pointer-events-none' : 'chat-motion-popover'} fixed z-[1000] overflow-y-auto custom-scrollbar`}
      style={{
        left: activeRect.left,
        top: activeRect.top,
        bottom: activeRect.bottom,
        width: activeRect.width,
        maxHeight: activeRect.maxHeight,
        ['--chat-popover-origin' as string]: flipUp ? 'bottom center' : 'top center',
        ['--chat-popover-start-y' as string]: flipUp ? '3px' : '-3px',
      }}
      onAnimationEnd={(event) => {
        if (closing && event.target === event.currentTarget) setMounted(false)
      }}
      onKeyDown={closing ? undefined : handleMenuKeyDown}
      data-tauri-drag-region="false"
    >
      {options.map(opt => {
        const active = opt.value === value
        return (
          <button
            key={opt.value}
            type="button"
            role="option"
            aria-selected={active}
            tabIndex={-1}
            onClick={() => onPick(opt.value)}
            title={opt.title || opt.label}
            className={`kv-select-option ${active ? 'is-active' : ''}`}
            data-tauri-drag-region="false"
          >
            <Check className="kv-select-option-check" strokeWidth={2.5} aria-hidden />
            <span className="min-w-0 flex-1 truncate">{opt.label}</span>
          </button>
        )
      })}
    </div>,
    // Native dialogs occupy the top layer; their menus must stay in that layer.
    triggerRef.current?.closest('dialog[open]') ?? document.body,
  )
}

/**
 * 下拉选择 — 自绘菜单，避免 macOS 原生 select 的系统高亮/勾选反馈和受控状态不同步。
 */
export const Select = forwardRef<HTMLButtonElement, {
  value: string
  onChange: (v: string) => void
  options: SelectOption[]
  className?: string
  disabled?: boolean
  placeholder?: string
  /** 紧凑工具栏使用图标触发器，选项菜单仍显示完整名称。 */
  triggerIcon?: ReactNode
  /** 图标工具栏同时显示当前范围时使用；菜单保留完整选项名称。 */
  triggerLabel?: string
  /** 文本工具栏触发器及其菜单的尺寸；小号菜单右侧对齐。 */
  size?: 'md' | 'sm'
  /** 弹层最小宽度；用于紧凑行内的长选项标题。 */
  menuMinWidth?: number
  /** 覆盖触发按钮的原生 tooltip（默认显示当前选中项）。 */
  title?: string
  /** 无可关联原生 label 时，为触发按钮提供可访问名称。 */
  ariaLabel?: string
}>(function Select({ value, onChange, options, className = '', disabled: disabledProp = false, title, ariaLabel, placeholder = '', triggerIcon, triggerLabel, size = 'md', menuMinWidth }, forwardedRef) {
  const [open, setOpen] = useState(false)
  const triggerRef = useRef<HTMLButtonElement | null>(null)
  const menuRef = useRef<HTMLDivElement | null>(null)
  const selected = options.find(opt => opt.value === value)
  const displayLabel = selected?.label || value || placeholder
  const displayTitle = selected?.title || displayLabel
  const disabled = disabledProp || options.length === 0
  const compact = size === 'sm'
  const effectiveMinWidth = menuMinWidth ?? (triggerIcon || triggerLabel !== undefined ? (compact ? 156 : 200) : 0)
  const { menuRect, updateMenuRect } = useSelectMenuRect(open, value, options.length, triggerRef, effectiveMinWidth, compact)
  useSelectMenuOpen(open, setOpen, triggerRef, menuRef, updateMenuRect)

  const triggerProps = {
    ref: (node: HTMLButtonElement | null) => {
      triggerRef.current = node
      if (typeof forwardedRef === 'function') forwardedRef(node)
      else if (forwardedRef) forwardedRef.current = node
      // Recheck after each commit: portalled options bypass a disabled fieldset.
      if (open && node?.matches(':disabled')) setOpen(false)
    },
    disabled,
    onClick: (event: React.MouseEvent<HTMLButtonElement>) => {
      if (!event.currentTarget.matches(':disabled')) setOpen(v => !v)
    },
    onKeyDown: (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (open && event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        setOpen(false)
        return
      }
      if (event.currentTarget.matches(':disabled')) return
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp' || event.key === 'Enter' || event.key === ' ') {
        event.preventDefault()
        setOpen(true)
      }
    },
    'aria-haspopup': 'listbox' as const,
    'aria-expanded': open,
    title: title ?? displayTitle,
    'data-tauri-drag-region': 'false',
  }

  return (
    <div className={`relative ${className}`}>
      {triggerLabel !== undefined ? (
        <Button {...triggerProps} variant="ghost" size={size} className="max-w-full min-w-0" aria-label={ariaLabel}>
          {triggerIcon && <span className="flex shrink-0 items-center">{triggerIcon}</span>}
          <span className="min-w-0 truncate">{triggerLabel}</span>
          <ChevronDown size={14} className={`shrink-0 transition-transform ${open ? 'rotate-180' : ''}`} aria-hidden="true" />
        </Button>
      ) : triggerIcon ? (
        <IconButton {...triggerProps} size="sm" label={ariaLabel ?? displayLabel}>
          {triggerIcon}
        </IconButton>
      ) : (
        <button
          {...triggerProps}
          type="button"
          className="kv-select kv-select-button relative text-left"
          aria-label={ariaLabel}
        >
          <span className="block truncate">{displayLabel}</span>
          <ChevronDown size={14} strokeWidth={2.25} className="kv-select-chevron" aria-hidden="true" />
        </button>
      )}

      <SelectMenuPortal
        compact={compact}
        open={open}
        triggerRef={triggerRef}
        menuRef={menuRef}
        menuRect={menuRect}
        options={options}
        value={value}
        onPick={(next) => {
          if (triggerRef.current?.matches(':disabled')) return
          onChange(next)
          setOpen(false)
          triggerRef.current?.focus()
        }}
        onClose={() => {
          setOpen(false)
          triggerRef.current?.focus()
        }}
      />
    </div>
  )
})

/**
 * 可输入 + 右侧下拉箭头（获取模型列表后用）。
 * 菜单与 Select 共用同一套 kv-select-menu / option 样式，不另做一套下拉。
 */
export function SuggestInput({
  value,
  onChange,
  options,
  placeholder = '',
  className = '',
  mono = false,
  disabled = false,
  ariaLabel,
}: {
  value: string
  onChange: (v: string) => void
  options: SelectOption[]
  placeholder?: string
  className?: string
  mono?: boolean
  disabled?: boolean
  ariaLabel?: string
}) {
  const [open, setOpen] = useState(false)
  const rootRef = useRef<HTMLDivElement | null>(null)
  const triggerRef = useRef<HTMLButtonElement | null>(null)
  const menuRef = useRef<HTMLDivElement | null>(null)
  const canSuggest = options.length > 0 && !disabled
  // 菜单宽度对齐整行（输入框 + 箭头），锚在 root 上
  const { menuRect, updateMenuRect } = useSelectMenuRect(open, value, options.length, rootRef)
  useSelectMenuOpen(open, setOpen, rootRef, menuRef, updateMenuRect, triggerRef)

  return (
    <div ref={rootRef} className={`kv-suggest-input ${className}`.trim()}>
      <input
        type="text"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        disabled={disabled}
        spellCheck={false}
        aria-label={ariaLabel}
        className={`kv-input kv-suggest-input-field ${mono ? 'mono' : ''}`}
        data-tauri-drag-region="false"
      />
      {canSuggest && (
        <button
          ref={triggerRef}
          type="button"
          className="kv-suggest-input-toggle"
          aria-haspopup="listbox"
          aria-expanded={open}
          aria-label={ariaLabel ? `${ariaLabel} list` : 'Open suggestions'}
          onClick={() => setOpen((v) => !v)}
          data-tauri-drag-region="false"
        >
          <ChevronDown
            size={14}
            strokeWidth={2.25}
            className={`transition-transform ${open ? 'rotate-180' : ''}`}
          />
        </button>
      )}
      <SelectMenuPortal
        open={open && canSuggest}
        triggerRef={triggerRef}
        menuRef={menuRef}
        menuRect={menuRect}
        options={options}
        value={value}
        onPick={(next) => {
          onChange(next)
          setOpen(false)
          triggerRef.current?.focus()
        }}
        onClose={() => {
          setOpen(false)
          triggerRef.current?.focus()
        }}
      />
    </div>
  )
}

/**
 * 文本输入 — 默认 sans，需要等宽时调用方自行加 font-mono
 */
export const Input = forwardRef<HTMLInputElement, {
  value: string
  onChange: (v: string) => void
  type?: string
  placeholder?: string
  className?: string
  /** 启用 font-mono（仅 baseUrl/apiKey/model 名等代码型字段使用） */
  mono?: boolean
} & Omit<React.InputHTMLAttributes<HTMLInputElement>, 'value' | 'onChange'>>(function Input(
  { value, onChange, type = 'text', placeholder = '', className = '', mono = false, ...props },
  ref,
) {
  return (
    <input
      ref={ref}
      type={type}
      value={value}
      onChange={(e) => onChange(e.target.value)}
      placeholder={placeholder}
      className={`kv-input ${mono ? 'mono' : ''} ${className}`}
      data-tauri-drag-region="false"
      {...props}
    />
  )
})

/**
 * 搜索框：左侧放大镜，有内容时右侧出现清除按钮；边框、聚焦与禁用表现沿用 Input。
 * 列表过滤、目录搜索统一用它，页面不再各自摆放图标和内边距。
 */
export const SearchInput = forwardRef<HTMLInputElement, {
  value: string
  onChange: (v: string) => void
  /** 清除按钮的可访问名称与提示。 */
  clearLabel: string
  className?: string
} & Omit<React.InputHTMLAttributes<HTMLInputElement>, 'value' | 'onChange' | 'className'>>(function SearchInput(
  { value, onChange, clearLabel, className = '', type = 'text', disabled, ...props },
  ref,
) {
  const inputRef = useRef<HTMLInputElement | null>(null)
  return (
    <div className={`kv-search ${className}`.trim()}>
      <Search className="kv-search-icon" aria-hidden="true" />
      <input
        ref={(node) => {
          inputRef.current = node
          if (typeof ref === 'function') ref(node)
          else if (ref) ref.current = node
        }}
        type={type}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        disabled={disabled}
        spellCheck={false}
        className="kv-input"
        data-tauri-drag-region="false"
        {...props}
      />
      {value && !disabled && (
        <button
          type="button"
          className="kv-search-clear"
          aria-label={clearLabel}
          title={clearLabel}
          onClick={() => {
            onChange('')
            inputRef.current?.focus()
          }}
          data-tauri-drag-region="false"
        >
          <X strokeWidth={2.25} aria-hidden="true" />
        </button>
      )}
    </div>
  )
})

/**
 * 复选框：多选列表、批量选择与「同时执行某项」这类附加选项使用；即时生效的开关用 Toggle。
 * 方框直接绘制在原生 input 上（kv-checkbox），跟随主题强调色；行内已有 label 的列表可直接给 input 加该类。
 */
export function Checkbox({ checked, onChange, disabled, indeterminate = false, children, className = '', ariaLabel, title }: {
  checked: boolean
  onChange: (v: boolean, event: React.ChangeEvent<HTMLInputElement>) => void
  disabled?: boolean
  /** 部分选中（全选框）；点击后由调用方决定下一状态。 */
  indeterminate?: boolean
  /** 标签文字；省略时须提供 ariaLabel。 */
  children?: ReactNode
  className?: string
  ariaLabel?: string
  title?: string
}) {
  const inputRef = useRef<HTMLInputElement | null>(null)
  useEffect(() => {
    if (inputRef.current) inputRef.current.indeterminate = indeterminate
  }, [indeterminate])
  return (
    <label className={`kv-check ${className}`.trim()} title={title} data-tauri-drag-region="false">
      <input
        ref={inputRef}
        type="checkbox"
        className="kv-checkbox"
        checked={checked}
        onChange={(e) => onChange(e.target.checked, e)}
        disabled={disabled}
        aria-label={ariaLabel}
      />
      {children != null && children !== false && <span className="min-w-0">{children}</span>}
    </label>
  )
}

/**
 * 多行文本输入 — 默认 sans
 */
export function TextArea({
  variant = 'default',
  maxRows,
  value,
  onChange,
  placeholder = '',
  rows = 2,
  mono = false,
  className = '',
  onContextMenu,
  ...props
}: {
  value: string
  onChange: (v: string) => void
  placeholder?: string
  rows?: number
  mono?: boolean
  variant?: 'default' | 'plain'
  /** 设置后随内容增长，rows 为最小行数，maxRows 为上限。 */
  maxRows?: number
} & Omit<React.TextareaHTMLAttributes<HTMLTextAreaElement>, 'value' | 'onChange'>) {
  const ref = useRef<HTMLTextAreaElement | null>(null)
  const caretRef = useRef<{ start: number; end: number } | null>(null)
  const [menu, setMenu] = useState<{ left: number; top: number; start: number; end: number } | null>(null)

  useLayoutEffect(() => {
    const el = ref.current
    const caret = caretRef.current
    if (!el || !caret) return
    caretRef.current = null
    el.focus()
    el.setSelectionRange(caret.start, caret.end)
  }, [value])

  useLayoutEffect(() => {
    const el = ref.current
    if (!el || maxRows === undefined) return
    const resize = () => {
      const style = getComputedStyle(el)
      const line = parseFloat(style.lineHeight)
      const inset = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
        + parseFloat(style.borderTopWidth) + parseFloat(style.borderBottomWidth)
      el.style.height = '0px'
      const height = Math.max(line * rows + inset, Math.min(el.scrollHeight + parseFloat(style.borderTopWidth) + parseFloat(style.borderBottomWidth), line * Math.max(rows, maxRows) + inset))
      el.style.height = `${height}px`
    }
    resize()
    if (typeof ResizeObserver === 'undefined') return
    let width = el.clientWidth
    const observer = new ResizeObserver(() => {
      if (el.clientWidth === width) return
      width = el.clientWidth
      resize()
    })
    observer.observe(el)
    return () => observer.disconnect()
  }, [value, rows, maxRows])

  const applyEdit = (next: string, start: number, end: number) => {
    const el = ref.current
    if (!el || el.matches(':disabled') || el.readOnly) return
    caretRef.current = { start, end }
    onChange(next)
  }

  return (
    <>
      <textarea
        ref={node => {
          ref.current = node
          // Ancestor fieldset changes are visible only after the DOM commit.
          if (menu && node?.matches(':disabled')) setMenu(null)
        }}
        {...props}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        rows={rows}
        className={`kv-textarea custom-scrollbar ${variant === 'plain' ? 'plain' : ''} ${mono ? 'mono' : ''} ${className}`}
        style={props.style}
        data-tauri-drag-region="false"
        onContextMenu={(event) => {
          onContextMenu?.(event)
          if (event.defaultPrevented || event.currentTarget.matches(':disabled')) return
          event.preventDefault()
          event.stopPropagation()
          const el = event.currentTarget
          setMenu({
            left: event.clientX,
            top: event.clientY,
            start: el.selectionStart,
            end: el.selectionEnd,
          })
        }}
      />
      {menu && (
        <TextEditContextMenu
          anchor={{ left: menu.left, top: menu.top }}
          portalTarget={ref.current?.closest('dialog[open]') ?? document.body}
          readOnly={props.readOnly || ref.current?.matches(':disabled')}
          hasSelection={menu.end > menu.start}
          onCut={() => {
            const { start, end } = menu
            const selected = value.slice(start, end)
            if (!selected) return
            void copyToClipboard(selected)
            applyEdit(`${value.slice(0, start)}${value.slice(end)}`, start, start)
          }}
          onCopy={() => {
            const selected = value.slice(menu.start, menu.end)
            if (selected) void copyToClipboard(selected)
          }}
          onPaste={() => {
            const { start, end } = menu
            void readClipboardText().then((text) => {
              applyEdit(`${value.slice(0, start)}${text}${value.slice(end)}`, start + text.length, start + text.length)
            })
          }}
          onSelectAll={() => {
            const el = ref.current
            if (!el) return
            el.focus()
            el.setSelectionRange(0, value.length)
          }}
          onClose={() => setMenu(null)}
        />
      )}
    </>
  )
}

/**
 * 字段标签
 */
export function Label({ children, className = '' }: { children: ReactNode; className?: string }) {
  return (
    <label className={`kv-field-label ${className}`}>
      {children}
    </label>
  )
}

/**
 * 设置项行（左 label + 可选 description，右控件）
 */
export function SettingRow({ label, description, children, className = '', stack = false }: {
  label: ReactNode
  description?: string
  children: ReactNode
  className?: string
  stack?: boolean
}) {
  return (
    <div className={`${stack ? 'kv-row-stack' : 'kv-row'} ${className}`}>
      <div className="kv-row-text">
        <span className="kv-row-label">{label}</span>
        {description && (
          <p className="kv-row-desc">{description}</p>
        )}
      </div>
      {stack ? children : <div className="kv-row-control">{children}</div>}
    </div>
  )
}

/**
 * 纵向字段块：标签 + 说明在上，控件在下。
 * 原在 SettingsShell 内部，抽 tab 组件后需跨模块共享，移到这里。
 */
export function FieldBlock({
  label,
  description,
  children,
  className = '',
  htmlFor,
}: {
  label: ReactNode
  description?: string
  children: ReactNode
  className?: string
  htmlFor?: string
}) {
  return (
    <div className={`py-2 ${className}`}>
      <div className="mb-2">
        {htmlFor
          ? <label className="kv-row-label" htmlFor={htmlFor}>{label}</label>
          : <div className="kv-row-label">{label}</div>}
        {description && <p className="kv-row-desc">{description}</p>}
      </div>
      {children}
    </div>
  )
}

/**
 * 设置分组：标题、说明、右侧操作在卡片外，卡片里只放设置行。
 * 所有设置页都用这一种分组，不在页面里另写标题或卡片。
 */
export function SettingsGroup({ title, description, actions, children, className = '' }: {
  title?: ReactNode
  description?: ReactNode
  actions?: ReactNode
  children: ReactNode
  className?: string
}) {
  return (
    <section className={`kv-group ${className}`}>
      {(title || description || actions) && (
        <header className="kv-group-head">
          <div className="kv-group-head-text">
            {title && <div className="kv-group-title">{title}</div>}
            {description && <p className="kv-group-desc">{description}</p>}
          </div>
          {actions && <div className="kv-group-actions">{actions}</div>}
        </header>
      )}
      <div className="kv-group-body">{children}</div>
    </section>
  )
}

/** A labelled range slider row with a value badge and min/max ticks. */
export function SliderField({ label, value, min, max, step = 1, onChange, hint, suffix = '' }: {
  label: ReactNode
  value: number
  min: number
  max: number
  step?: number
  onChange: (v: number) => void
  hint?: string
  suffix?: string
}) {
  return (
    <div className="kv-row-stack">
      <div className="flex items-center justify-between gap-3">
        <span className="kv-row-label">{label}</span>
        <span className="kv-tag tabular-nums">
          {value}{suffix}
        </span>
      </div>
      <input
        type="range"
        min={min}
        max={max}
        step={step}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        className="mt-2 w-full"
        style={{ accentColor: 'var(--accent)' }}
      />
      <div className="flex justify-between text-[11px] text-[var(--text-faint)]">
        <span>{min}</span>
        <span>{max}</span>
      </div>
      {hint && <p className="kv-row-desc mt-1.5">{hint}</p>}
    </div>
  )
}

/**
 * 权限状态项（macOS）
 */
export function PermissionItem({
  label,
  granted,
  grantedText,
  missingText,
  actionLabel,
  onOpen,
}: {
  label: string
  granted: boolean
  grantedText: string
  missingText: string
  actionLabel: string
  onOpen: () => void
}) {
  return (
    <div className="kv-row">
      <div className="kv-row-text flex items-center gap-2.5">
        <span className={`relative flex h-2 w-2 shrink-0`}>
          {!granted && (
            <span className="animate-ping absolute inline-flex h-full w-full rounded-full bg-amber-400 opacity-50" />
          )}
          <span className={`relative inline-flex rounded-full h-2 w-2 ${granted ? 'bg-emerald-500' : 'bg-amber-500'}`} />
        </span>
        <div className="min-w-0">
          <p className="kv-row-label">{label}</p>
          <p className={`text-[11px] mt-0.5 ${granted ? 'text-success' : 'text-warning'}`}>
            {granted ? grantedText : missingText}
          </p>
        </div>
      </div>
      {!granted && (
        <Button
          size="sm"
          onClick={onOpen}
          data-tauri-drag-region="false"
        >
          <ExternalLink size={11} />
          {actionLabel}
        </Button>
      )}
    </div>
  )
}

/**
 * 键盘按键徽章
 */
export function KeyBadge({ children }: { children: ReactNode }) {
  return (
    <kbd
      className="kv-kbd"
    >
      {children}
    </kbd>
  )
}

/**
 * 快捷键展示
 */
export function HotkeyDisplay({ hotkey }: { hotkey: string }) {
  const platform = getPlatform()
  const keys = formatHotkey(hotkey, platform)
  return (
    <div className="flex items-center gap-1">
      {keys.map((k, i) => (
        <KeyBadge key={i}>{k}</KeyBadge>
      ))}
    </div>
  )
}

/**
 * 快捷键输入(含录制态)
 * onClear / clearLabel: 提供时,值非空且非录制态会渲染 X 按钮以清空(给"想关掉某个功能的热键"留出口);留空则不显示
 * error: 客户端冲突等校验消息,以红色小字显示在输入框下方
 */
export function HotkeyInput({
  value,
  placeholder,
  recording,
  onToggleRecording,
  recordLabel,
  recordingLabel,
  recordingPlaceholder,
  onClear,
  clearLabel,
  error,
  inline = false,
}: {
  value: string
  placeholder: string
  recording: boolean
  onToggleRecording: () => void
  recordLabel: string
  recordingLabel: string
  recordingPlaceholder: string
  onClear?: () => void
  clearLabel?: string
  error?: string
  inline?: boolean
}) {
  const showClear = !!onClear && !!value && !recording
  return (
    <div className={`space-y-1 ${inline ? 'flex flex-col items-end' : ''}`}>
      <div className="flex items-center gap-2">
        <div
          className={`kv-hotkey ${inline ? '' : 'flex-1'} ${recording ? 'recording' : ''} ${error ? 'error' : ''}`}
          title={!value && !recording ? placeholder : undefined}
        >
          {recording ? (
            <span className="kv-hotkey-record-label animate-pulse">{recordingPlaceholder}</span>
          ) : value ? (
            <HotkeyDisplay hotkey={value} />
          ) : (
            <span className="min-w-0 truncate text-[12px] leading-[19px] text-neutral-400 dark:text-neutral-500">
              {placeholder}
            </span>
          )}
          {showClear && (
            <button
              type="button"
              onClick={onClear}
              title={clearLabel}
              aria-label={clearLabel}
              className="kv-hotkey-clear"
              data-tauri-drag-region="false"
            >
              <X size={12} strokeWidth={2.5} />
            </button>
          )}
        </div>
        <Button
          onClick={onToggleRecording}
          className={recording ? 'accent' : ''}
          data-tauri-drag-region="false"
        >
          {recording ? recordingLabel : recordLabel}
        </Button>
      </div>
      {error && (
        <p className="text-[11px] text-danger leading-snug">{error}</p>
      )}
    </div>
  )
}
