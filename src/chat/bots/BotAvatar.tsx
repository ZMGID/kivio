import { useEffect, useLayoutEffect, useRef, useState, type ChangeEvent } from 'react'
import { createPortal } from 'react-dom'
import { Palette, Pencil, Upload } from 'lucide-react'
import type { BotAvatar as BotAvatarType } from '../../api/botContracts'
import { Button } from '../../components/Button'
import { readAvatarImageFile } from './botAvatarUtils'
import { BOT_COLORS, BOT_EMOJIS, BOT_MASCOTS } from './botsStore'

function MascotGlyph({ id }: { id: string }) {
  switch (id) {
    case 'sunbird':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <circle cx="21" cy="22" r="11" fill="#f59e0b" />
          <ellipse cx="19" cy="24" rx="7" ry="6" fill="#fef3c7" />
          <path d="M29 18 L36 16 L30 22 Z" fill="#ea580c" />
          <circle cx="24" cy="18" r="2.1" fill="#1e293b" />
          <circle cx="24.6" cy="17.4" r="0.7" fill="#fff" />
          <path d="M12 20 Q7 15 14 14" stroke="#d97706" strokeWidth="3" strokeLinecap="round" fill="none" />
        </svg>
      )
    case 'otter':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <circle cx="11" cy="15" r="4" fill="#92400e" />
          <circle cx="29" cy="15" r="4" fill="#92400e" />
          <circle cx="20" cy="21" r="12" fill="#b45309" />
          <ellipse cx="20" cy="24" rx="7.5" ry="5.5" fill="#fde68a" />
          <circle cx="15.5" cy="19" r="2" fill="#1e293b" />
          <circle cx="24.5" cy="19" r="2" fill="#1e293b" />
          <ellipse cx="20" cy="22.5" rx="2.4" ry="1.6" fill="#451a03" />
        </svg>
      )
    case 'owl':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <path d="M11 12 L15 16 L25 16 L29 12 L31 24 C31 31 26 34 20 34 C14 34 9 31 9 24 Z" fill="#6d28d9" />
          <circle cx="15.5" cy="21" r="5" fill="#f5f3ff" />
          <circle cx="24.5" cy="21" r="5" fill="#f5f3ff" />
          <circle cx="15.5" cy="21" r="2.2" fill="#1e293b" />
          <circle cx="24.5" cy="21" r="2.2" fill="#1e293b" />
          <path d="M18.5 24.5 L21.5 24.5 L20 27.5 Z" fill="#f59e0b" />
        </svg>
      )
    case 'fox':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <path d="M9 10 L16 18 L9 24 Z" fill="#ea580c" />
          <path d="M31 10 L24 18 L31 24 Z" fill="#ea580c" />
          <ellipse cx="20" cy="23" rx="12" ry="10.5" fill="#f97316" />
          <path d="M10 24 Q20 34 30 24 Q25 22 20 27 Q15 22 10 24 Z" fill="#fff7ed" />
          <circle cx="15.5" cy="21" r="1.9" fill="#1e293b" />
          <circle cx="24.5" cy="21" r="1.9" fill="#1e293b" />
          <circle cx="20" cy="26.5" r="2" fill="#1e293b" />
        </svg>
      )
    case 'beaver':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <circle cx="12" cy="14" r="3.8" fill="#78350f" />
          <circle cx="28" cy="14" r="3.8" fill="#78350f" />
          <circle cx="20" cy="22" r="11.5" fill="#92400e" />
          <rect x="17.5" y="26.5" width="2.3" height="4" rx="0.8" fill="#fff" />
          <rect x="20.2" y="26.5" width="2.3" height="4" rx="0.8" fill="#fff" />
          <circle cx="15.5" cy="20" r="2" fill="#1e293b" />
          <circle cx="24.5" cy="20" r="2" fill="#1e293b" />
          <ellipse cx="20" cy="24" rx="3" ry="2" fill="#451a03" />
        </svg>
      )
    case 'penguin':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <ellipse cx="20" cy="22" rx="11.5" ry="13" fill="#334155" />
          <ellipse cx="20" cy="24.5" rx="7.5" ry="9" fill="#f8fafc" />
          <circle cx="16" cy="18.5" r="1.9" fill="#0f172a" />
          <circle cx="24" cy="18.5" r="1.9" fill="#0f172a" />
          <path d="M17.5 21.5 L22.5 21.5 L20 24.5 Z" fill="#f59e0b" />
        </svg>
      )
    case 'dolphin':
      return (
        <svg viewBox="0 0 40 40" className="h-[76%] w-[76%]" aria-hidden="true">
          <path d="M10 26 C10 15 21 11 29 16 C33 18 35 21 31 22 C27 23 24 22 21 25 C18 28 16 32 12 31 C11 29 10 28 10 26 Z" fill="#0284c7" />
          <path d="M19 13 L23 8 L24 14 Z" fill="#0369a1" />
          <circle cx="25.5" cy="18.5" r="1.8" fill="#0f172a" />
          <circle cx="26" cy="18" r="0.6" fill="#fff" />
        </svg>
      )
    case 'seahorse':
    default:
      return (
        <svg viewBox="0 0 40 40" className="h-[80%] w-[80%]" aria-hidden="true">
          <path
            d="M17 9 C11 9 9 14 12 19 C14 22 16 23 14 27 C12 30 9 30 10 33 C11 35 16 35 19 32 C22 29 22 23 20 19 L28 18 C30 18 30 15 28 15 L21 14 C21 11 19 9 17 9 Z"
            fill="#eab308"
            stroke="#a16207"
            strokeWidth="1.2"
          />
          <path d="M16 18 C18 21 18 27 16 31" stroke="#334155" strokeWidth="2.4" strokeLinecap="round" fill="none" />
          <circle cx="18" cy="14" r="1.9" fill="#1e293b" />
          <circle cx="18.5" cy="13.5" r="0.6" fill="#fff" />
        </svg>
      )
  }
}

export function BotAvatar({
  avatar,
  color,
  size = 32,
  paused = false,
  cutout = false,
  roundedFull = false,
  className = '',
}: {
  avatar: BotAvatarType
  color?: string
  size?: number
  paused?: boolean
  cutout?: boolean
  roundedFull?: boolean
  className?: string
}) {
  const bg = color || '#bae6fd'
  const radius = roundedFull ? 999 : Math.max(7, Math.round(size * 0.28))

  return (
    <span
      className={`kv-bot-avatar-tile inline-flex shrink-0 select-none items-center justify-center overflow-hidden border border-black/6 shadow-2xs transition-[background-color,opacity,filter] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] dark:border-white/10 ${
        paused ? 'opacity-55 grayscale' : ''
      } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
      style={{
        width: `${size}px`,
        height: `${size}px`,
        borderRadius: `${radius}px`,
        backgroundColor: bg,
      }}
    >
      {avatar.kind === 'image' ? (
        <img src={avatar.dataUrl} alt="" className="h-full w-full object-cover" />
      ) : avatar.kind === 'emoji' ? (
        <span style={{ fontSize: `${Math.round(size * 0.56)}px`, lineHeight: 1 }}>{avatar.emoji}</span>
      ) : (
        <MascotGlyph id={avatar.id} />
      )}
    </span>
  )
}

export function BotAvatarEditor({
  avatar,
  color,
  size = 64,
  disabled,
  onChange,
}: {
  avatar: BotAvatarType
  color: string
  size?: number
  disabled?: boolean
  onChange: (avatar: BotAvatarType, color: string) => void
}) {
  const [open, setOpen] = useState(false)
  const [popoverPos, setPopoverPos] = useState<{ left: number; top: number }>({ left: 16, top: 80 })
  const wrapRef = useRef<HTMLDivElement>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  const popoverRef = useRef<HTMLDivElement>(null)
  const fileRef = useRef<HTMLInputElement>(null)
  const colorInputRef = useRef<HTMLInputElement>(null)

  useLayoutEffect(() => {
    if (!open || !triggerRef.current) return
    const updatePos = () => {
      const btn = triggerRef.current
      if (!btn) return
      const rect = btn.getBoundingClientRect()
      const hostDialog = btn.closest('dialog[open]')
      if (hostDialog) {
        const dRect = hostDialog.getBoundingClientRect()
        const left = Math.max(12, Math.min(rect.left - dRect.left, dRect.width - 284))
        const top = Math.min(rect.bottom - dRect.top + 8, Math.max(12, dRect.height - 360))
        setPopoverPos({ left, top })
      } else {
        const left = Math.max(12, Math.min(rect.left, window.innerWidth - 288))
        const top = Math.min(rect.bottom + 8, Math.max(12, window.innerHeight - 368))
        setPopoverPos({ left, top })
      }
    }
    updatePos()
    window.addEventListener('resize', updatePos)
    return () => window.removeEventListener('resize', updatePos)
  }, [open])

  useEffect(() => {
    if (!open) return
    const onDown = (e: PointerEvent) => {
      const target = e.target as Node
      if (!wrapRef.current?.contains(target) && !popoverRef.current?.contains(target)) {
        setOpen(false)
      }
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation()
        setOpen(false)
      }
    }
    document.addEventListener('pointerdown', onDown)
    document.addEventListener('keydown', onKey, true)
    return () => {
      document.removeEventListener('pointerdown', onDown)
      document.removeEventListener('keydown', onKey, true)
    }
  }, [open])

  const handleUpload = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file) return
    readAvatarImageFile(file, (dataUrl) => {
      onChange({ kind: 'image', dataUrl }, color)
      setOpen(false)
    })
  }

  const portalHost = triggerRef.current?.closest('dialog[open]') ?? document.body
  const isInsideDialog = Boolean(triggerRef.current?.closest('dialog[open]'))

  return (
    <div ref={wrapRef} className="relative shrink-0">
      <button
        ref={triggerRef}
        type="button"
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        aria-label="编辑 Bot 头像"
        aria-expanded={open}
        className="group relative rounded-[18px] shadow-[0_0_0_3px_var(--theme-surface)] transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-[1.03] active:scale-[0.98] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
      >
        <BotAvatar avatar={avatar} color={color} size={size} />
        <span className="absolute -bottom-1 -right-1 flex h-6 w-6 items-center justify-center rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] text-[var(--text-muted)] shadow-xs transition-all duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] group-hover:scale-110 group-hover:text-[var(--text)]">
          <Pencil size={11.5} strokeWidth={2} />
        </span>
      </button>

      {open &&
        createPortal(
          <div
            ref={popoverRef}
            style={{
              position: isInsideDialog ? 'absolute' : 'fixed',
              left: `${popoverPos.left}px`,
              top: `${popoverPos.top}px`,
            }}
            className="kv-bot-popover-in z-[220] w-[272px] rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3.5 shadow-xl"
          >
            <div className="mb-2 flex items-center justify-between">
              <span className="text-[11px] font-medium text-[var(--text-muted)]">吉祥物形象</span>
              {avatar.kind === 'mascot' && (
                <span className="text-[11px] text-[var(--text-muted)]">
                  {BOT_MASCOTS.find((m) => m.id === avatar.id)?.label}
                </span>
              )}
            </div>
            <div className="grid grid-cols-4 gap-2">
              {BOT_MASCOTS.map((m) => {
                const selected = avatar.kind === 'mascot' && avatar.id === m.id
                return (
                  <button
                    key={m.id}
                    type="button"
                    title={m.label}
                    onClick={() => onChange({ kind: 'mascot', id: m.id }, m.defaultColor)}
                    className={`flex items-center justify-center rounded-xl p-1 transition-all duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-105 ${
                      selected
                        ? 'bg-[var(--theme-surface-active)] ring-2 ring-[var(--accent)]'
                        : 'hover:bg-[var(--bg-hover)]'
                    }`}
                  >
                    <BotAvatar avatar={{ kind: 'mascot', id: m.id }} color={m.defaultColor} size={38} />
                  </button>
                )
              })}
            </div>

            <p className="mb-1.5 mt-3 text-[11px] font-medium text-[var(--text-muted)]">Emoji 图标</p>
            <div className="grid grid-cols-6 gap-1">
              {BOT_EMOJIS.map((emoji) => {
                const selected = avatar.kind === 'emoji' && avatar.emoji === emoji
                return (
                  <button
                    key={emoji}
                    type="button"
                    onClick={() => onChange({ kind: 'emoji', emoji }, color)}
                    className={`flex h-8 items-center justify-center rounded-lg text-[17px] transition-all duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-110 ${
                      selected
                        ? 'bg-[var(--theme-surface-active)] ring-2 ring-[var(--accent)]'
                        : 'hover:bg-[var(--bg-hover)]'
                    }`}
                  >
                    {emoji}
                  </button>
                )
              })}
            </div>

            <p className="mb-1.5 mt-3 text-[11px] font-medium text-[var(--text-muted)]">专属底色</p>
            <div className="flex flex-wrap items-center gap-1.5">
              {BOT_COLORS.map((c) => (
                <button
                  key={c}
                  type="button"
                  aria-label={`颜色 ${c}`}
                  onClick={() => onChange(avatar, c)}
                  className={`h-5 w-5 rounded-full border border-black/10 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-110 ${
                    color === c ? 'scale-110 ring-2 ring-[var(--accent)] ring-offset-1 ring-offset-[var(--theme-surface)]' : ''
                  }`}
                  style={{ backgroundColor: c }}
                />
              ))}
              <button
                type="button"
                title="自定义底色"
                aria-label="自定义底色"
                onClick={() => colorInputRef.current?.click()}
                className="flex h-5 w-5 items-center justify-center rounded-full border border-dashed border-[var(--theme-surface-border)] text-[var(--text-muted)] transition-colors hover:border-[var(--text-muted)] hover:text-[var(--text)]"
              >
                <Palette size={11} />
              </button>
              <input
                ref={colorInputRef}
                type="color"
                value={color.startsWith('#') && color.length === 7 ? color : '#bae6fd'}
                onChange={(e) => onChange(avatar, e.target.value)}
                className="sr-only"
                tabIndex={-1}
              />
            </div>

            <div className="mt-3 border-t border-[var(--theme-surface-border)] pt-2.5">
              <input
                ref={fileRef}
                type="file"
                accept="image/png,image/jpeg,image/webp,image/gif"
                className="hidden"
                onChange={handleUpload}
              />
              <Button size="sm" fullWidth onClick={() => fileRef.current?.click()}>
                <Upload size={13} />
                <span>上传图片（或拖入弹窗）</span>
              </Button>
            </div>
          </div>,
          portalHost,
        )}
    </div>
  )
}
