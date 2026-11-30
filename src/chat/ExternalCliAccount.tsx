import { useEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { CircleAlert, Clock, Coins, RefreshCw, Ticket } from 'lucide-react'
import { AgentIcon } from '../components/AgentIcon'
import { Button, IconButton } from '../components/Button'
import { i18n, useLang } from '../components/i18n'
import type { DetectedExternalAgent } from '../api/externalCliSettings'
import {
  cliCountdown,
  cliCreditAmount,
  cliPlanTone,
  cliRemaining,
  cliResetTime,
  cliShortResetDate,
  cliWindowLabel,
} from '../api/cliAccountFormat'
import { useChatCliAccountScope, type CliAccountConversation } from './useChatCliAccountScope'
import { useCliAccount } from '../api/useCliAccount'
import { usePopoverMenu } from './usePopoverMenu'
import { useClampedMenuPosition } from './useClampedMenuPosition'

const RING_RADIUS = 7.25
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS

function quotaLevel(remaining: number): 'normal' | 'warning' | 'critical' {
  if (remaining <= 10) return 'critical'
  if (remaining <= 30) return 'warning'
  return 'normal'
}

function quotaColor(remaining: number): string {
  const level = quotaLevel(remaining)
  if (level === 'critical') return 'var(--danger)'
  if (level === 'warning') return 'var(--warning)'
  return 'var(--accent)'
}

/** One read-only account view shared by the main and independent chat titlebars. */
export function ExternalCliAccount({ agent, conversation, draftProjectId }: {
  agent: Pick<DetectedExternalAgent, 'id' | 'name' | 'capabilities'> | undefined
  conversation?: CliAccountConversation | null
  draftProjectId?: string | null
}) {
  const agentId = agent?.capabilities.account === 'native' ? agent.id : undefined
  const lang = useLang()
  const zh = lang === 'zh'
  const t = i18n[lang]
  const [open, setOpen] = useState(false)
  const [now, setNow] = useState(() => Date.now())
  const target = useChatCliAccountScope(conversation, draftProjectId)
  const { account: status, loading, error, refresh } = useCliAccount(agentId, target, conversation?.id)
  const [anchor, setAnchor] = useState({ left: 0, top: 0 })
  const menu = useRef<HTMLDivElement>(null)
  const hasWindows = Boolean(status?.windows.length)
  const position = useClampedMenuPosition(menu, anchor)
  usePopoverMenu(open, () => setOpen(false), menu)
  useEffect(() => { setOpen(false) }, [agentId, conversation?.id, target, hasWindows])
  useEffect(() => {
    if (!open) return
    setNow(Date.now())
    const timer = window.setInterval(() => setNow(Date.now()), 30_000)
    return () => window.clearInterval(timer)
  }, [open])

  // 非账号登录（API key 等）读不到额度：圆环没有可画的数据，整个不显示。
  if (!status?.windows.length) return null

  const minRemaining = Math.min(...status.windows.map(w => cliRemaining(w.usedPercent)))
  const identity = status.account?.email || status.account?.name || null
  const plan = status.account?.plan || null
  const planTone = agent?.id && plan ? cliPlanTone(agent.id, plan) : undefined
  const resetCardsAvailable = status.resetCredits?.availableCount ?? 0
  const hasExtras = Boolean(status.credits) || resetCardsAvailable > 0
  const checkedAtLabel = new Date(status.checkedAt * 1000).toLocaleTimeString(zh ? 'zh-CN' : 'en-US', {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  })

  return (
    <div className="relative" data-tauri-drag-region="false">
      <button
        type="button"
        aria-label={zh ? 'CLI 账号与额度' : 'CLI account and usage'}
        aria-expanded={open}
        title={`${zh ? '剩余' : 'Remaining'} ${Math.round(minRemaining)}%`}
        className="kv-context-trigger"
        onClick={event => {
          const rect = event.currentTarget.getBoundingClientRect()
          setAnchor({ left: rect.left, top: rect.bottom + 8 })
          setOpen(value => !value)
        }}
      >
        <svg
          viewBox="0 0 20 20"
          className={`size-[19px] -rotate-90 ${loading ? 'chat-motion-soft-pulse' : ''}`}
          aria-hidden="true"
        >
          <circle
            cx="10"
            cy="10"
            r={RING_RADIUS}
            fill="none"
            stroke="currentColor"
            strokeOpacity={0.2}
            strokeWidth={2.2}
          />
          {minRemaining > 0 && (
            <circle
              cx="10"
              cy="10"
              r={RING_RADIUS}
              fill="none"
              stroke={quotaColor(minRemaining)}
              strokeWidth={2.3}
              strokeLinecap="round"
              strokeDasharray={RING_CIRCUMFERENCE}
              strokeDashoffset={RING_CIRCUMFERENCE * (1 - minRemaining / 100)}
              className="transition-[stroke-dashoffset,stroke] duration-500 ease-kv-out"
            />
          )}
        </svg>
      </button>

      {open && createPortal(
        <>
          <div className="fixed inset-0 z-[1000]" aria-hidden onClick={() => setOpen(false)} />
          <section
            ref={menu}
            style={{
              ...position,
              ['--chat-popover-origin' as string]: 'top left',
            }}
            aria-label={zh ? '账号与额度' : 'Account and usage'}
            className="chat-motion-popover kv-menu kv-cli-account-popover fixed z-[1001] flex flex-col text-xs"
            data-tauri-drag-region="false"
          >
            <header className="kv-cli-account-hero shrink-0" data-plan-tone={planTone}>
              <div className="flex min-w-0 items-center gap-2.5">
                {agent?.id && (
                  <div className="kv-cli-account-avatar" aria-hidden="true">
                    <AgentIcon id={agent.id} size={19} />
                  </div>
                )}
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <strong className="truncate text-[13.5px] font-semibold leading-tight tracking-[-0.015em] text-[var(--text)]">
                      {agent?.name}
                    </strong>
                    {plan && (
                      <span className="cli-limits-plan cli-limits-plan--sm" data-tone={planTone}>
                        {plan}
                      </span>
                    )}
                  </div>
                  <p
                    className="mt-0.5 truncate text-[11.5px] leading-snug text-[var(--text-muted)]"
                    title={identity ?? undefined}
                  >
                    {identity || (!plan ? (zh ? '账号信息未知' : 'Account unavailable') : (zh ? '已登录账号' : 'Signed in'))}
                  </p>
                </div>
              </div>
              <IconButton
                size="xs"
                variant="ghost"
                label={zh ? '刷新账号与额度' : 'Refresh account and usage'}
                disabled={loading}
                onClick={() => void refresh()}
                className="-mr-1 -mt-0.5 shrink-0"
              >
                <RefreshCw size={12} strokeWidth={1.9} className={loading ? 'animate-spin' : ''} />
              </IconButton>
            </header>

            <div className="kv-cli-account-body custom-scrollbar">
              {error && (
                <div className="kv-cli-account-alert" role="status" title={error}>
                  <span className="flex min-w-0 items-center gap-1.5">
                    <CircleAlert size={13} className="shrink-0" aria-hidden="true" />
                    <span className="truncate">{t.cliLimitsStale}</span>
                  </span>
                  <Button size="sm" variant="ghost" disabled={loading} onClick={() => void refresh()}>
                    {zh ? '重试' : 'Retry'}
                  </Button>
                </div>
              )}

              <div className="kv-cli-account-card">
                {status.windows.map((window, index) => {
                  const left = cliRemaining(window.usedPercent)
                  const roundedLeft = Math.round(left)
                  const label = cliWindowLabel(window, zh)
                  const level = quotaLevel(left)
                  const resetTime = cliResetTime(window.resetsAt)
                  const resetDetail = resetTime === null
                    ? undefined
                    : t.cliLimitsResetAt.replace('{time}', new Date(resetTime).toLocaleString())
                  const resetText = resetTime === null
                    ? t.cliLimitsResetUnknown
                    : resetTime <= now
                      ? t.cliLimitsResetDue
                      : t.cliLimitsResetIn.replace('{time}', cliCountdown(resetTime - now, zh))
                  const renews = !error && resetTime !== null && resetTime > now
                  const timeLeft = renews && window.windowDurationMins
                    ? Math.min(100, ((resetTime - now) / (window.windowDurationMins * 60_000)) * 100)
                    : null
                  const shortDate = resetTime === null ? null : cliShortResetDate(resetTime, now, zh)

                  return (
                    <div key={`${window.name}-${index}`} className="kv-cli-account-window" data-level={level}>
                      <div className="flex items-baseline justify-between gap-3">
                        <span className="min-w-0 truncate text-[12px] font-medium text-[var(--text)]" title={label}>
                          {label}
                        </span>
                        <span className="kv-cli-account-reading shrink-0">
                          {roundedLeft}% {zh ? '剩余' : 'remaining'}
                        </span>
                      </div>

                      <div className="kv-cli-account-track-wrap">
                        <div
                          className="kv-cli-account-track"
                          data-renews={renews}
                          role="progressbar"
                          aria-label={label}
                          aria-valuenow={roundedLeft}
                          aria-valuemin={0}
                          aria-valuemax={100}
                        >
                          {left > 0 && (
                            <div
                              className="kv-cli-account-fill"
                              style={{ width: `${left}%`, minWidth: 4 }}
                            />
                          )}
                        </div>
                        {timeLeft !== null && (
                          <span
                            className="kv-cli-account-pace"
                            style={{ insetInlineStart: `clamp(2px, ${timeLeft}%, calc(100% - 2px))` }}
                            title={t.cliLimitsTimeLeft.replace('{n}', String(Math.round(timeLeft)))}
                            aria-hidden="true"
                          />
                        )}
                      </div>

                      <div className="kv-cli-account-meta">
                        <span className="inline-flex min-w-0 items-center gap-1" title={resetDetail}>
                          <Clock size={11} strokeWidth={1.9} className="shrink-0 opacity-80" aria-hidden="true" />
                          {resetTime === null ? (
                            <span className="truncate">{resetText}</span>
                          ) : (
                            <time dateTime={new Date(resetTime).toISOString()} className="truncate">
                              {resetText}
                            </time>
                          )}
                        </span>
                        {shortDate && (
                          <span className="shrink-0 tabular-nums opacity-85" title={resetDetail}>
                            {shortDate}
                          </span>
                        )}
                      </div>
                    </div>
                  )
                })}
              </div>

              {hasExtras && (
                <div className="kv-cli-account-card">
                  {status.credits && (
                    <div className="kv-cli-account-extra-row">
                      <span className="flex min-w-0 items-center gap-2 text-[12px] font-medium text-[var(--text-muted)]">
                        <span className="kv-cli-account-extra-icon" aria-hidden="true">
                          <Coins size={12} strokeWidth={2} />
                        </span>
                        <span className="truncate">{status.credits.label}</span>
                      </span>
                      <span className="shrink-0 text-[13px] font-semibold tabular-nums tracking-[-0.01em] text-[var(--text)]">
                        {cliCreditAmount(status.credits, zh)}
                      </span>
                    </div>
                  )}
                  {resetCardsAvailable > 0 && (
                    <div className="kv-cli-account-extra-row">
                      <span className="flex min-w-0 items-center gap-2 text-[12px] font-medium text-[var(--text-muted)]">
                        <span className="kv-cli-account-extra-icon" aria-hidden="true">
                          <Ticket size={12} strokeWidth={2} />
                        </span>
                        <span className="truncate">{t.cliLimitsResetCards}</span>
                      </span>
                      <span className="shrink-0 text-[12px] font-medium tabular-nums text-[var(--text)]">
                        {t.cliLimitsResetCardsAvailable.replace('{n}', resetCardsAvailable.toLocaleString(lang))}
                      </span>
                    </div>
                  )}
                </div>
              )}

              {status.unavailable && (
                <p className="px-1 text-[11px] leading-relaxed text-[var(--text-muted)]">
                  {status.unavailable}
                </p>
              )}
            </div>

            <footer className="kv-cli-account-footer shrink-0">
              <span className="inline-flex items-center gap-1.5 tabular-nums">
                <span
                  className={`kv-cli-account-dot ${loading ? 'chat-motion-soft-pulse' : ''}`}
                  data-state={loading ? 'loading' : error ? 'stale' : 'fresh'}
                  aria-hidden="true"
                />
                <span>{zh ? '更新于' : 'Updated'} {checkedAtLabel}</span>
              </span>
              {loading ? (
                <span className="text-[var(--accent)]">{zh ? '刷新中…' : 'Refreshing…'}</span>
              ) : status.windows.length > 1 ? (
                <span className="tabular-nums">
                  {zh ? `最低 ${Math.round(minRemaining)}%` : `Min ${Math.round(minRemaining)}%`}
                </span>
              ) : null}
            </footer>
          </section>
        </>,
        document.body,
      )}
    </div>
  )
}
