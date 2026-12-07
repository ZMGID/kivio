import { useEffect, useLayoutEffect, useRef, useState, type ChangeEvent } from 'react'
import { createPortal } from 'react-dom'
import { Palette, Pencil, Upload } from 'lucide-react'
import type { BotAvatar as BotAvatarType } from '../../api/botContracts'
import { Button } from '../../components/Button'
import { BLOB_EYE } from '../kivioBlobSim'
import { getMomoGeometry, isVeryLightHex, readAvatarImageFile } from './botAvatarUtils'
import { BOT_COLORS, BOT_EMOJIS, BOT_MASCOTS, resolveBotInkColor } from './botsStore'

function MomoAvatarSvg({
  id,
  inkColor,
  halo,
}: {
  id: string
  inkColor: string
  halo?: boolean
}) {
  const { bodyD, eyes } = getMomoGeometry(id)
  const lightBody = isVeryLightHex(inkColor)
  const eyeFill = lightBody ? '#1e293b' : BLOB_EYE

  return (
    <svg
      viewBox="16 16 208 208"
      className="kv-bot-momo-svg h-full w-full overflow-visible"
      aria-hidden="true"
    >
      <g className="kv-bot-momo-rig">
        {halo && (
          <path
            d={bodyD}
            fill="none"
            stroke="var(--theme-surface)"
            strokeWidth="22"
            strokeLinejoin="round"
          />
        )}
        <path
          d={bodyD}
          fill={inkColor}
          stroke={lightBody ? 'rgba(15, 23, 42, 0.14)' : undefined}
          strokeWidth={lightBody ? 4 : undefined}
        />
        <g className="kv-bot-momo-eyes" fill={eyeFill}>
          {eyes.map((d, idx) => (
            <path key={idx} d={d} />
          ))}
        </g>
      </g>
    </svg>
  )
}

export function BotAvatar({
  avatar,
  color,
  size = 32,
  paused = false,
  cutout = false,
  halo = false,
  roundedFull = false,
  className = '',
}: {
  avatar: BotAvatarType
  color?: string
  size?: number
  paused?: boolean
  cutout?: boolean
  halo?: boolean
  roundedFull?: boolean
  className?: string
}) {
  const mascotId = avatar.kind === 'mascot' ? avatar.id : null
  const inkColor = resolveBotInkColor(color, mascotId)

  if (avatar.kind === 'mascot') {
    return (
      <span
        className={`kv-bot-avatar-momo inline-flex shrink-0 select-none items-center justify-center transition-[opacity,filter,transform] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] ${
          paused ? 'opacity-55 grayscale' : ''
        } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
        style={{
          width: `${size}px`,
          height: `${size}px`,
        }}
      >
        <MomoAvatarSvg id={avatar.id} inkColor={inkColor} halo={halo} />
      </span>
    )
  }

  const radius = roundedFull ? 999 : Math.max(7, Math.round(size * 0.28))

  if (avatar.kind === 'emoji') {
    return (
      <span
        className={`kv-bot-avatar-tile inline-flex shrink-0 select-none items-center justify-center overflow-hidden transition-[background-color,opacity,filter] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] ${
          paused ? 'opacity-55 grayscale' : ''
        } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
        style={{
          width: `${size}px`,
          height: `${size}px`,
          borderRadius: `${radius}px`,
          backgroundColor: `color-mix(in srgb, ${inkColor} 12%, var(--theme-surface))`,
          boxShadow: `inset 0 0 0 1px color-mix(in srgb, ${inkColor} 22%, var(--theme-surface-border))`,
        }}
      >
        <span style={{ fontSize: `${size <= 20 ? Math.max(10, Math.round(size * 0.58)) : Math.round(size * 0.56)}px`, lineHeight: 1 }}>{avatar.emoji}</span>
      </span>
    )
  }

  return (
    <span
      className={`kv-bot-avatar-tile inline-flex shrink-0 select-none items-center justify-center overflow-hidden ring-1 ring-black/8 transition-[opacity,filter] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] dark:ring-white/12 ${
        paused ? 'opacity-55 grayscale' : ''
      } ${cutout ? 'kv-bot-avatar-cutout' : ''} ${className}`}
      style={{
        width: `${size}px`,
        height: `${size}px`,
        borderRadius: `${radius}px`,
      }}
    >
      <img src={avatar.dataUrl} alt="" className="h-full w-full object-cover" />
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
  const [tab, setTab] = useState<'mascot' | 'emoji'>(avatar.kind === 'emoji' ? 'emoji' : 'mascot')
  const [hoveredLabel, setHoveredLabel] = useState<string | null>(null)
  const [popoverPos, setPopoverPos] = useState<{ left: number; top: number }>({ left: 16, top: 80 })
  const wrapRef = useRef<HTMLDivElement>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  const popoverRef = useRef<HTMLDivElement>(null)
  const fileRef = useRef<HTMLInputElement>(null)
  const colorInputRef = useRef<HTMLInputElement>(null)

  const resolvedColor = resolveBotInkColor(color, avatar.kind === 'mascot' ? avatar.id : null)

  useLayoutEffect(() => {
    if (!open || !triggerRef.current) return
    const updatePos = () => {
      const btn = triggerRef.current
      const pop = popoverRef.current
      if (!btn) return
      const rect = btn.getBoundingClientRect()
      const popW = pop?.offsetWidth || 292
      const popH = pop?.offsetHeight || 324
      const hostDialog = btn.closest('dialog[open]')
      if (hostDialog) {
        const dRect = hostDialog.getBoundingClientRect()
        const relRight = rect.right - dRect.left + 10
        const relLeft = rect.left - dRect.left
        const fitsBelow = rect.bottom - dRect.top + 8 + popH <= dRect.height - 10
        if (fitsBelow) {
          const left = Math.max(12, Math.min(relLeft, dRect.width - popW - 12))
          const top = Math.max(10, rect.bottom - dRect.top + 8)
          setPopoverPos({ left, top })
        } else {
          const left =
            relRight + popW <= dRect.width - 12
              ? relRight
              : Math.max(12, Math.min(relLeft, dRect.width - popW - 12))
          const top = Math.max(10, Math.min(rect.top - dRect.top - 6, dRect.height - popH - 10))
          setPopoverPos({ left, top })
        }
      } else {
        const left = Math.max(12, Math.min(rect.left, window.innerWidth - popW - 12))
        const top = Math.max(12, Math.min(rect.bottom + 8, window.innerHeight - popH - 12))
        setPopoverPos({ left, top })
      }
    }
    updatePos()
    window.addEventListener('resize', updatePos)
    return () => window.removeEventListener('resize', updatePos)
  }, [open, tab])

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
        e.preventDefault()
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
  const currentMascotLabel =
    hoveredLabel
    ?? (avatar.kind === 'mascot'
      ? BOT_MASCOTS.find((m) => m.id === m.id && m.id === avatar.id)?.label
      : avatar.kind === 'emoji'
        ? `Emoji ${avatar.emoji}`
        : '自定义图片')

  return (
    <div ref={wrapRef} className="relative shrink-0">
      <button
        ref={triggerRef}
        type="button"
        disabled={disabled}
        onClick={() => {
          setOpen((v) => {
            const next = !v
            if (next) {
              setTab(avatar.kind === 'emoji' ? 'emoji' : 'mascot')
              setHoveredLabel(null)
            }
            return next
          })
        }}
        aria-label="编辑 Bot 头像"
        aria-expanded={open}
        className={`group relative inline-flex items-center justify-center rounded-[18px] transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-[1.04] active:scale-[0.97] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
          avatar.kind === 'mascot' ? '' : 'shadow-[0_0_0_3px_var(--theme-surface)]'
        }`}
      >
        <BotAvatar avatar={avatar} color={color} size={size} />
        <span className="absolute -bottom-0.5 -right-0.5 flex h-6 w-6 items-center justify-center rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] text-[var(--text-muted)] shadow-xs transition-[transform,color] duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] group-hover:scale-110 group-hover:text-[var(--text)]">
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
            className="kv-bot-popover-in z-[220] w-[292px] rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] p-3 shadow-xl"
          >
            <div className="mb-2 flex items-center justify-between gap-2">
              <div
                className="kv-bot-segment"
                role="tablist"
                aria-label="头像类型"
                style={{
                  ['--seg-count' as string]: 2,
                  ['--seg-index' as string]: tab === 'mascot' ? 0 : 1,
                }}
              >
                <span className="kv-bot-segment-thumb" aria-hidden="true" />
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'mascot'}
                  onClick={() => setTab('mascot')}
                  className="kv-bot-segment-btn px-2.5"
                >
                  墨团形象
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'emoji'}
                  onClick={() => setTab('emoji')}
                  className="kv-bot-segment-btn px-2.5"
                >
                  Emoji
                </button>
              </div>
              <span className="truncate text-[11px] text-[var(--text-muted)]">
                {currentMascotLabel}
              </span>
            </div>

            {tab === 'mascot' ? (
              <div
                className="grid grid-cols-5 gap-1.5"
                onMouseLeave={() => setHoveredLabel(null)}
              >
                {BOT_MASCOTS.map((m) => {
                  const selected = avatar.kind === 'mascot' && avatar.id === m.id
                  return (
                    <button
                      key={m.id}
                      type="button"
                      title={m.label}
                      onMouseEnter={() => setHoveredLabel(m.label)}
                      onFocus={() => setHoveredLabel(m.label)}
                      onClick={() => onChange({ kind: 'mascot', id: m.id }, m.defaultColor)}
                      className={`group flex h-[43px] items-center justify-center rounded-xl p-1 transition-[transform,background-color,box-shadow] duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-105 ${
                        selected
                          ? 'bg-[var(--theme-surface-active)] ring-2 ring-[var(--accent)]'
                          : 'hover:bg-[var(--bg-hover)]'
                      }`}
                    >
                      <BotAvatar avatar={{ kind: 'mascot', id: m.id }} color={m.defaultColor} size={35} />
                    </button>
                  )
                })}
              </div>
            ) : (
              <div className="grid grid-cols-6 gap-1.5">
                {BOT_EMOJIS.map((emoji) => {
                  const selected = avatar.kind === 'emoji' && avatar.emoji === emoji
                  return (
                    <button
                      key={emoji}
                      type="button"
                      onClick={() => onChange({ kind: 'emoji', emoji }, resolvedColor)}
                      className={`flex h-[43px] items-center justify-center rounded-xl text-[18px] transition-[transform,background-color,box-shadow] duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-110 ${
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
            )}

            <p className="mb-1 mt-2.5 text-[11px] font-medium text-[var(--text-muted)]">专属墨色</p>
            <div className="flex items-center justify-between">
              {BOT_COLORS.map((c) => {
                const isSelected = resolvedColor.toLowerCase() === c.toLowerCase()
                return (
                  <button
                    key={c}
                    type="button"
                    aria-label={`颜色 ${c}`}
                    onClick={() => onChange(avatar, c)}
                    className={`h-[18px] w-[18px] rounded-full border border-black/10 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:scale-115 dark:border-white/15 ${
                      isSelected ? 'scale-110 ring-2 ring-[var(--accent)] ring-offset-1 ring-offset-[var(--theme-surface)]' : ''
                    }`}
                    style={{ backgroundColor: c }}
                  />
                )
              })}
              <button
                type="button"
                title="自定义墨色"
                aria-label="自定义墨色"
                onClick={() => colorInputRef.current?.click()}
                className="flex h-[18px] w-[18px] items-center justify-center rounded-full border border-dashed border-[var(--theme-surface-border)] text-[var(--text-muted)] transition-colors hover:border-[var(--text-muted)] hover:text-[var(--text)]"
              >
                <Palette size={10.5} />
              </button>
              <input
                ref={colorInputRef}
                type="color"
                value={resolvedColor.startsWith('#') && resolvedColor.length === 7 ? resolvedColor : '#1d6bf0'}
                onChange={(e) => onChange(avatar, e.target.value)}
                className="sr-only"
                tabIndex={-1}
              />
            </div>

            <div className="mt-2.5 border-t border-[var(--theme-surface-border)] pt-2">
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
