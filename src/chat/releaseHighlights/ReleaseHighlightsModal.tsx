import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'
import { ChevronLeft, ChevronRight, X } from 'lucide-react'
import { Button, IconButton } from '../../components/Button'
import type { Lang } from '../../components/i18n'
import {
  pickLocalizedText,
  type ReleaseHighlightAction,
  type ReleaseHighlightEntry,
} from './catalog'
import './releaseHighlights.css'

export function ReleaseHighlightsModal({
  entry,
  lang = 'zh',
  onClose,
  onAction,
}: {
  entry: ReleaseHighlightEntry | null
  lang?: Lang
  onClose: () => void
  onAction?: (action: ReleaseHighlightAction) => void
}) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const titleId = useId()
  const [stepIndex, setStepIndex] = useState(0)
  const [imageFailedSrc, setImageFailedSrc] = useState<string | null>(null)
  const prevEntryIdRef = useRef<string | null>(null)

  const currentEntryId = entry?.id ?? null
  if (currentEntryId !== prevEntryIdRef.current) {
    prevEntryIdRef.current = currentEntryId
    if (stepIndex !== 0) setStepIndex(0)
    if (imageFailedSrc !== null) setImageFailedSrc(null)
  }

  useEffect(() => {
    const node = dialogRef.current
    if (!node) return
    if (entry) {
      if (!node.open) node.showModal()
    } else if (node.open) {
      node.close()
    }
  }, [entry])

  if (!entry || entry.slides.length === 0) return null

  const zh = lang === 'zh'
  const totalSlides = entry.slides.length
  const safeIndex = Math.min(stepIndex, totalSlides - 1)
  const slide = entry.slides[safeIndex]
  const isLastSlide = safeIndex >= totalSlides - 1

  const eyebrowText = slide.eyebrow ? pickLocalizedText(slide.eyebrow, lang) : ''
  const titleText = pickLocalizedText(slide.title, lang)
  const primaryLabel = slide.primaryCta
    ? pickLocalizedText(slide.primaryCta.label, lang)
    : isLastSlide
      ? (zh ? '知道了' : 'Got it')
      : (zh ? '下一步' : 'Next')
  const secondaryLabel = slide.secondaryLabel ? pickLocalizedText(slide.secondaryLabel, lang) : null

  const handlePrimaryClick = () => {
    const explicitAction = slide.primaryCta?.action
    if (!explicitAction && !isLastSlide) {
      setStepIndex((idx) => Math.min(totalSlides - 1, idx + 1))
      return
    }
    const targetAction: ReleaseHighlightAction = explicitAction ?? { kind: 'dismiss' }
    if (targetAction.kind === 'dismiss') {
      onClose()
      return
    }
    onAction?.(targetAction)
    onClose()
  }

  const handleKeyDown = (event: KeyboardEvent<HTMLDialogElement>) => {
    if (totalSlides <= 1) return
    if (event.key === 'ArrowRight') {
      event.preventDefault()
      setStepIndex((idx) => Math.min(totalSlides - 1, idx + 1))
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault()
      setStepIndex((idx) => Math.max(0, idx - 1))
    }
  }

  return (
    <dialog
      ref={dialogRef}
      className="kv kv-modal kv-release-highlight-modal"
      aria-labelledby={titleId}
      data-tauri-drag-region="false"
      onKeyDown={handleKeyDown}
      onCancel={(event) => {
        event.preventDefault()
        onClose()
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose()
      }}
    >
      {/* 左栏：全幅视觉舞台（插画或真实软件界面窗口） */}
      <div className="kv-release-highlight-stage">
        <div key={safeIndex} className="kv-release-highlight-visual">
          {slide.visual.kind === 'custom' ? (
            slide.visual.render(lang)
          ) : (() => {
            const imageSrc = slide.visual.src
            const altText = slide.visual.alt ? pickLocalizedText(slide.visual.alt, lang) : titleText
            if (imageFailedSrc === imageSrc) {
              return (
                <div className="flex h-full w-full items-center justify-center p-6 text-center text-[12.5px] text-[var(--text-muted)]">
                  {altText}
                </div>
              )
            }
            return (
              <div className="flex h-full w-full items-center justify-center p-6">
                <img
                  src={imageSrc}
                  alt={altText}
                  className="max-h-full max-w-full rounded-xl border border-[var(--theme-surface-border)] object-contain"
                  onError={() => setImageFailedSrc(imageSrc)}
                />
              </div>
            )
          })()}
        </div>
      </div>

      {/* 右栏：抓重点的极简功能介绍 + 底部翻页操作 */}
      <div className="kv-release-highlight-copy">
        <div className="kv-release-highlight-close">
          <IconButton
            variant="ghost"
            size="sm"
            label={zh ? '关闭更新介绍' : 'Close release highlights'}
            onClick={onClose}
          >
            <X size={15} />
          </IconButton>
        </div>

        <div className="custom-scrollbar kv-release-highlight-scroll">
          {eyebrowText && (
            <div className="kv-release-highlight-eyebrow">
              <span>{eyebrowText}</span>
            </div>
          )}

          <h2 id={titleId} className="kv-release-highlight-title">
            {titleText}
          </h2>

          <div className="kv-release-highlight-body">
            {slide.paragraphs.map((paragraph, index) => (
              <p key={index}>{pickLocalizedText(paragraph, lang)}</p>
            ))}
          </div>

          {slide.features && slide.features.length > 0 && (
            <ul className="kv-release-highlight-features">
              {slide.features.map((feat, index) => (
                <li key={index} className="kv-release-highlight-feature-item">
                  <span className="kv-release-highlight-feature-title">
                    {pickLocalizedText(feat.title, lang)}
                  </span>
                  <span className="kv-release-highlight-feature-desc">
                    {pickLocalizedText(feat.desc, lang)}
                  </span>
                </li>
              ))}
            </ul>
          )}

          {slide.bullets && slide.bullets.length > 0 && (
            <ul className="kv-release-highlight-bullets">
              {slide.bullets.map((item, index) => (
                <li key={index}>{pickLocalizedText(item, lang)}</li>
              ))}
            </ul>
          )}
        </div>

        <div className="kv-release-highlight-footer">
          {totalSlides > 1 ? (
            <div className="kv-release-highlight-nav" aria-label={zh ? '新特性分页' : 'Feature slides'}>
              <IconButton
                variant="ghost"
                size="xs"
                disabled={safeIndex === 0}
                label={zh ? '上一页' : 'Previous slide'}
                onClick={() => setStepIndex((idx) => Math.max(0, idx - 1))}
              >
                <ChevronLeft size={15} />
              </IconButton>
              <div className="kv-release-highlight-dots">
                {entry.slides.map((_, index) => {
                  const active = index === safeIndex
                  return (
                    <button
                      key={index}
                      type="button"
                      className="kv-release-highlight-dot"
                      aria-current={active || undefined}
                      aria-label={zh ? `第 ${index + 1} 页` : `Slide ${index + 1}`}
                      onClick={() => setStepIndex(index)}
                    />
                  )
                })}
              </div>
              <IconButton
                variant="ghost"
                size="xs"
                disabled={isLastSlide}
                label={zh ? '下一页' : 'Next slide'}
                onClick={() => setStepIndex((idx) => Math.min(totalSlides - 1, idx + 1))}
              >
                <ChevronRight size={15} />
              </IconButton>
            </div>
          ) : (
            <span />
          )}

          <div className="kv-release-highlight-actions">
            {secondaryLabel && (
              <Button variant="ghost" size="sm" onClick={onClose}>
                {secondaryLabel}
              </Button>
            )}
            <Button variant="primary" size="sm" onClick={handlePrimaryClick}>
              {primaryLabel}
            </Button>
          </div>
        </div>
      </div>
    </dialog>
  )
}
