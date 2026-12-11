import { useCallback, useEffect, useState } from 'react'
import { BarChart3, RefreshCw } from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import type { BotUsageReport } from '../../api/botContracts'
import { IconButton } from '../../components/Button'
import type { Lang } from '../../components/i18n'
import { botErrorMessage } from './botsStore'

function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return '0'
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(2)}M`
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`
  return String(Math.round(tokens))
}

function formatUsd(cost: number): string {
  if (!Number.isFinite(cost) || cost <= 0) return '$0.00'
  if (cost < 0.01) return `$${cost.toFixed(4)}`
  return `$${cost.toFixed(2)}`
}

function formatCachePercent(rate: number | null | undefined): string {
  if (rate === null || rate === undefined || !Number.isFinite(rate)) return '—'
  const clamped = Math.max(0, Math.min(1, rate))
  return `${Math.round(clamped * 100)}%`
}

export function BotUsageSection({
  botId,
  active,
  lang,
}: {
  botId: string
  active: boolean
  lang: Lang
}) {
  const zh = lang === 'zh'
  const [days, setDays] = useState<7 | 30>(7)
  const [report, setReport] = useState<BotUsageReport | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')

  const load = useCallback(async () => {
    if (!isTauriRuntime()) return
    setLoading(true)
    setError('')
    try {
      const data = await api.botsGetUsage(botId, days)
      setReport(data)
    } catch (err) {
      setError(botErrorMessage(err))
    } finally {
      setLoading(false)
    }
  }, [botId, days])

  useEffect(() => {
    if (!active || !isTauriRuntime()) return
    let cancelled = false
    setLoading(true)
    setError('')
    void api
      .botsGetUsage(botId, days)
      .then((data) => {
        if (!cancelled) setReport(data)
      })
      .catch((err) => {
        if (!cancelled) setError(botErrorMessage(err))
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [active, botId, days])

  const hitRate = report?.total.cacheHitRate
  const hitPercent =
    hitRate !== null && hitRate !== undefined && Number.isFinite(hitRate)
      ? Math.round(Math.max(0, Math.min(1, hitRate)) * 100)
      : null

  return (
    <section>
      <div className="kv-bot-section-head">
        <span className="kv-bot-section-title">
          <BarChart3 size={12.5} strokeWidth={1.8} aria-hidden="true" />
          <span>{zh ? '用量与缓存命中率' : 'Usage & Cache Health'}</span>
        </span>
        <div className="flex items-center gap-1.5">
          <div
            className="kv-bot-segment"
            style={{
              ['--seg-count' as string]: 2,
              ['--seg-index' as string]: days === 7 ? 0 : 1,
            }}
            role="tablist"
            aria-label={zh ? '统计周期' : 'Usage window'}
          >
            <div className="kv-bot-segment-thumb" aria-hidden="true" />
            <button
              type="button"
              role="tab"
              aria-selected={days === 7}
              className="kv-bot-segment-btn"
              onClick={() => setDays(7)}
            >
              {zh ? '7 天' : '7d'}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={days === 30}
              className="kv-bot-segment-btn"
              onClick={() => setDays(30)}
            >
              {zh ? '30 天' : '30d'}
            </button>
          </div>
          <IconButton
            size="sm"
            variant="ghost"
            label={zh ? '刷新用量' : 'Refresh usage'}
            disabled={loading}
            onClick={() => void load()}
          >
            <RefreshCw size={12} className={loading ? 'animate-spin' : ''} />
          </IconButton>
        </div>
      </div>

      <div className="kv-bot-panel-card space-y-2.5 p-3">
        {error ? (
          <p className="text-[11.5px] leading-relaxed text-[var(--danger)]" role="alert">
            {error}
          </p>
        ) : !report && loading ? (
          <p className="text-[11.5px] text-[var(--text-muted)]">
            {zh ? '正在统计用量…' : 'Loading usage metrics…'}
          </p>
        ) : (
          <>
            <div className="grid grid-cols-3 gap-2">
              <div className="kv-bot-panel-inset">
                <div className="text-[10.5px] text-[var(--text-muted)]">
                  {zh ? '累计费用' : 'Cost'}
                </div>
                <div className="mt-0.5 text-[14px] font-semibold tabular-nums text-[var(--text)]">
                  {formatUsd(report?.total.costUsd ?? 0)}
                </div>
              </div>
              <div className="kv-bot-panel-inset">
                <div className="text-[10.5px] text-[var(--text-muted)]">
                  {zh ? '总 Token' : 'Tokens'}
                </div>
                <div className="mt-0.5 text-[14px] font-semibold tabular-nums text-[var(--text)]">
                  {formatCompactTokens(report?.total.totalTokens ?? 0)}
                </div>
              </div>
              <div className="kv-bot-panel-inset">
                <div className="text-[10.5px] text-[var(--text-muted)]">
                  {zh ? '缓存命中' : 'Cache Hit'}
                </div>
                <div className="mt-0.5 text-[14px] font-semibold tabular-nums text-[var(--text)]">
                  {formatCachePercent(hitRate)}
                </div>
              </div>
            </div>

            {hitPercent !== null && (
              <div className="space-y-1">
                <div className="flex items-center justify-between text-[11px] text-[var(--text-muted)]">
                  <span>{zh ? 'Prefix Cache 命中率' : 'Prompt Prefix Cache Hit Rate'}</span>
                  <span className="tabular-nums">
                    {zh
                      ? `已命中 ${formatCompactTokens(report?.total.cachedInputTokens ?? 0)} tokens`
                      : `${formatCompactTokens(report?.total.cachedInputTokens ?? 0)} cached`}
                  </span>
                </div>
                <div
                  className="h-1.5 w-full overflow-hidden rounded-full"
                  style={{ background: 'color-mix(in srgb, var(--text) 8%, transparent)' }}
                >
                  <div
                    className="h-full rounded-full transition-[width] duration-[var(--kv-dur-normal)]"
                    style={{
                      width: `${hitPercent}%`,
                      background:
                        hitPercent >= 50
                          ? 'var(--accent)'
                          : 'color-mix(in srgb, var(--accent) 55%, var(--text-muted))',
                    }}
                  />
                </div>
              </div>
            )}

            <div
              className="grid grid-cols-2 gap-2 border-t pt-2 text-[11px]"
              style={{ borderColor: 'color-mix(in srgb, var(--text) 6%, transparent)' }}
            >
              <div className="flex items-center justify-between gap-1">
                <span className="text-[var(--text-muted)]">{zh ? '人工对话' : 'Interactive'}</span>
                <span className="font-medium tabular-nums text-[var(--text)]">
                  {formatUsd(report?.interactive.costUsd ?? 0)} · {formatCompactTokens(report?.interactive.totalTokens ?? 0)}
                </span>
              </div>
              <div className="flex items-center justify-between gap-1">
                <span className="text-[var(--text-muted)]">{zh ? '定时任务' : 'Scheduled'}</span>
                <span className="font-medium tabular-nums text-[var(--text)]">
                  {formatUsd(report?.scheduled.costUsd ?? 0)} · {formatCompactTokens(report?.scheduled.totalTokens ?? 0)}
                </span>
              </div>
            </div>

            {(report?.routineRunsTotal ?? 0) > 0 && (
              <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--text-muted)]">
                <span className="kv-bot-meta-chip tabular-nums">
                  {zh ? `定时运行 ${report!.routineRunsTotal}` : `${report!.routineRunsTotal} runs`}
                </span>
                {report!.routineRunsSilent > 0 && (
                  <span className="kv-bot-meta-chip tabular-nums">
                    {zh ? `静默跳过 ${report!.routineRunsSilent}` : `${report!.routineRunsSilent} silent`}
                  </span>
                )}
                {report!.routineRunsFailed > 0 && (
                  <span
                    className="kv-bot-meta-chip tabular-nums"
                    style={{ color: 'var(--danger)' }}
                  >
                    {zh ? `失败 ${report!.routineRunsFailed}` : `${report!.routineRunsFailed} failed`}
                  </span>
                )}
              </div>
            )}
          </>
        )}
      </div>
    </section>
  )
}
