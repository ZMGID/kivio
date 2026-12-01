import type { ExternalCliAccount } from './externalCliSettings'

export type CliPlanTone =
  | 'free'
  | 'entry'
  | 'standard'
  | 'advanced'
  | 'premium'
  | 'flagship'
  | 'team'
  | 'enterprise'

export const cliRemaining = (usedPercent: number) => Math.max(0, Math.min(100, 100 - usedPercent))

export function cliResetTime(value: string | number | null): number | null {
  if (value === null || value === '') return null
  const time = typeof value === 'number' ? value * 1000 : Date.parse(value)
  // Reject Unix epoch 0 / negative placeholder timestamps (e.g. 1970-01-01 / 0001-01-01).
  return Number.isFinite(time) && time > 0 ? time : null
}

export function cliCountdown(milliseconds: number, zh: boolean): string {
  const total = Math.max(1, Math.ceil(milliseconds / 60_000))
  const days = Math.floor(total / 1440)
  const hours = Math.floor((total % 1440) / 60)
  const minutes = total % 60
  return [
    days > 0 && `${days}${zh ? ' 天' : 'd'}`,
    hours > 0 && `${hours}${zh ? ' 小时' : 'h'}`,
    days === 0 && minutes > 0 && `${minutes}${zh ? ' 分钟' : 'm'}`,
  ].filter(Boolean).join(' ')
}

export function cliShortResetDate(timestampMs: number, nowMs: number, zh: boolean): string {
  const target = new Date(timestampMs)
  const now = new Date(nowMs)
  const locale = zh ? 'zh-CN' : 'en-US'
  const sameYear = target.getFullYear() === now.getFullYear()
  const sameDay = sameYear && target.getMonth() === now.getMonth() && target.getDate() === now.getDate()
  if (sameDay) {
    return target.toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit', hour12: false })
  }
  return target.toLocaleString(locale, {
    ...(sameYear ? {} : { year: 'numeric' }),
    month: 'numeric',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  })
}

function planTones(groups: ReadonlyArray<readonly [CliPlanTone, readonly string[]]>) {
  const tones = new Map<string, CliPlanTone>()
  for (const [tone, plans] of groups) {
    for (const plan of plans) tones.set(plan, tone)
  }
  return tones
}

// Match within each CLI because names such as Pro, Plus and Ultra have
// different meanings across subscriptions. Keep legacy display names valid.
const CLI_PLAN_TONES = new Map([
  ['codex', planTones([
    ['free', ['free']],
    ['entry', ['go']],
    ['standard', ['plus']],
    ['advanced', ['pro', 'pro 100', 'prolite']],
    ['premium', ['pro 20', 'pro 20x', 'pro 200']],
    ['flagship', ['pro 500', 'promax']],
    ['team', ['team', 'business', 'business standard', 'business premium']],
    ['enterprise', ['enterprise', 'edu']],
  ])],
  ['grok', planTones([
    ['free', ['free']],
    ['entry', ['plus', 'supergrok lite', 'x plus']],
    ['standard', ['premium', 'supergrok', 'x premium']],
    ['premium', ['super', 'supergrok plus', 'x super', 'x premium+', 'x premium plus']],
    ['flagship', ['ultra', 'supergrok heavy', 'x ultra']],
    ['team', ['team', 'teams', 'business']],
    ['enterprise', ['enterprise']],
  ])],
  ['antigravity', planTones([
    ['free', ['free', 'google ai free']],
    ['standard', ['google ai plus', 'plus']],
    ['advanced', ['google ai pro', 'pro']],
    ['premium', ['google ai ultra', 'google ai ultra 5x', 'ultra', 'ultra 5x']],
    ['flagship', ['google ai ultra 20x', 'ultra 20x']],
    ['enterprise', ['enterprise', 'gemini enterprise', 'gemini enterprise standard', 'gemini enterprise plus']],
  ])],
  ['claude', planTones([
    ['free', ['free']],
    ['standard', ['pro']],
    ['premium', ['max', 'max 5x']],
    ['flagship', ['ultra', 'max 20x']],
    ['team', ['team', 'team standard', 'team premium']],
    ['enterprise', ['enterprise', 'enterprise standard', 'enterprise premium']],
  ])],
  ['kimi', planTones([
    ['free', ['free']],
    ['entry', ['go', 'andante']],
    ['standard', ['plus', 'moderato']],
    ['advanced', ['pro', 'allegretto']],
    ['premium', ['max', 'allegro']],
    ['flagship', ['ultra']],
  ])],
])

export function cliPlanTone(agentId: string, plan: string): CliPlanTone | undefined {
  const key = plan.toLowerCase().replace(/×/g, 'x').replace(/[\s_-]+/g, ' ').trim()
  return CLI_PLAN_TONES.get(agentId)?.get(key)
}

export function cliWindowLabel(window: ExternalCliAccount['windows'][number], zh: boolean): string {
  const { name, windowDurationMins: mins } = window
  const labels: Record<string, string> = zh
    ? {
      five_hour: '5 小时', seven_day: '7 天', seven_day_opus: 'Opus · 7 天',
      seven_day_sonnet: 'Sonnet · 7 天', seven_day_oauth_apps: 'OAuth 应用 · 7 天',
      '5-hour limit': '5 小时', 'Weekly limit': '每周', 'Monthly limit': '每月',
      Weekly: '每周', Monthly: '每月', Subscription: '订阅',
    }
    : {
      five_hour: '5 hours', seven_day: 'Weekly', seven_day_opus: 'Opus · Weekly',
      seven_day_sonnet: 'Sonnet · Weekly', seven_day_oauth_apps: 'OAuth apps · Weekly',
    }
  if (labels[name]) return labels[name]
  if (zh && name.endsWith(' · 5h')) return `${name.slice(0, -2)}5 小时`
  if (zh && name.endsWith(' · 7d')) return `${name.slice(0, -2)}7 天`
  if (!mins || !/ (primary|secondary)$/.test(name)) return name
  const duration = mins < 60 ? `${mins}${zh ? ' 分钟' : 'm'}`
    : mins < 1440 ? `${mins / 60}${zh ? ' 小时' : 'h'}` : `${mins / 1440}${zh ? ' 天' : 'd'}`
  const group = name.replace(/ (primary|secondary)$/, '')
  return `${group === 'codex' ? 'Codex' : group} · ${duration}`
}

export function cliCreditAmount(credits: NonNullable<ExternalCliAccount['credits']>, zh: boolean): string {
  if (credits.unlimited) return zh ? '不限量' : 'Unlimited'
  if (credits.balance != null) {
    const amount = Number(credits.balance)
    return Number.isFinite(amount) ? amount.toLocaleString(undefined, { maximumFractionDigits: 2 }) : credits.balance
  }
  return `${credits.used ?? '—'} / ${credits.limit ?? '—'} ${credits.currency ?? ''}`.trim()
}
