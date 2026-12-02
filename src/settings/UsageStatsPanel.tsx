import { ErrorNotice } from '../components/AppNotice'
import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type ReactNode,
} from 'react'
import {
  Activity,
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  BarChart3,
  ChevronLeft,
  ChevronRight,
  Clock,
  Database,
  Info,
  RefreshCw,
  RotateCcw,
  SlidersHorizontal,
  Trash2,
  X,
} from 'lucide-react'
import {
  api,
  type ModelProvider,
  type Settings,
  type UsageGroupStats,
  type UsageRange,
  type UsageRecord,
  type UsageScanReport,
  type UsageStatsResponse,
  type UsageSummary,
  type UsageTrendPoint,
} from '../api/tauri'
import { AgentIcon } from '../components/AgentIcon'
import { Button, IconButton } from '../components/Button'
import { ModelIcon, ProviderIcon } from '../components/ModelIcon'
import { SearchInput, Select } from './components'
import { confirmDialog } from '../components/dialogQueue'
import { useDocumentDark } from '../theme/useDocumentDark'
import { isCurrentUsageStats, usageStatsCache } from './usageStatsCache'
import './UsageStatsPanel.css'

type UsageView = 'logs' | 'providers' | 'models'
type UsageMetric = 'cost' | 'tokens'
type ChartMode = 'bar' | 'area'
type GroupSortKey = 'cost' | 'tokens' | 'requests' | 'sessions'
type SortDir = 'desc' | 'asc'
type UsageSourceRow = UsageGroupStats & {
  provider?: Pick<ModelProvider, 'name' | 'baseUrl'>
  iconKey?: string
}

export type UsageStatsPanelProps = {
  lang: string
  view: 'app' | 'calls'
  providers: readonly Pick<ModelProvider, 'id' | 'name' | 'baseUrl'>[]
  providerIcons?: Settings['providerIcons']
}

const SOURCE_OPTIONS = [
  'all',
  'cli',
  'chat',
  'translator',
  'screenshot_translation',
  'lens',
  'chat_title_summary',
  'chat_compression',
  'chat_aux_vision',
  'chat_aux_video',
  'chat_image_generation',
  'knowledge_base',
]

const STATUS_OPTIONS = ['all', 'success', 'error', 'cancelled', 'missing_usage']
const LOG_PAGE_SIZE = 15
const SEARCH_DEBOUNCE_MS = 250
/** 用量概览单列的最多来源数。 */
const SOURCE_ROW_LIMIT = 5
const TOOLTIP_WIDTH = 204

function sourceLabel(source: string, lang: string) {
  const zh: Record<string, string> = {
    all: '全部来源',
    cli: 'CLI',
    chat: 'Chat',
    translator: '输入翻译',
    screenshot_translation: '快速翻译',
    lens: 'Lens',
    chat_title_summary: '标题总结',
    chat_compression: '上下文压缩',
    chat_aux_vision: '辅助视觉',
    chat_aux_video: '视频分析',
    chat_image_generation: '图片生成',
    knowledge_base: '知识库',
  }
  const en: Record<string, string> = {
    all: 'All sources',
    cli: 'CLI',
    chat: 'Chat',
    translator: 'Input translation',
    screenshot_translation: 'Quick translation',
    lens: 'Lens',
    chat_title_summary: 'Title summary',
    chat_compression: 'Context compression',
    chat_aux_vision: 'Aux vision',
    chat_aux_video: 'Video analysis',
    chat_image_generation: 'Image generation',
    knowledge_base: 'Knowledge base',
  }
  return (lang === 'zh' ? zh : en)[source] || source.replace(/_/g, ' ')
}

function statusLabel(status: string, lang: string) {
  const zh: Record<string, string> = {
    all: '全部状态',
    success: '成功',
    error: '失败',
    cancelled: '取消',
    missing_usage: '无 usage',
  }
  const en: Record<string, string> = {
    all: 'All statuses',
    success: 'Success',
    error: 'Error',
    cancelled: 'Cancelled',
    missing_usage: 'No usage',
  }
  return (lang === 'zh' ? zh : en)[status] || status
}

function formatCount(value?: number | null) {
  if (!value || !Number.isFinite(value)) return '0'
  return Math.round(value).toLocaleString('en-US')
}

function formatTokens(value?: number | null) {
  const n = Number(value ?? 0)
  if (!Number.isFinite(n) || n <= 0) return '0'
  if (n >= 1_000_000_000) return `${(n / 1_000_000_000).toFixed(2)}B`
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(n >= 10_000_000 ? 1 : 2)}M`
  if (n >= 10_000) return `${(n / 1_000).toFixed(1)}K`
  return Math.round(n).toLocaleString('en-US')
}

function formatOptionalTokens(value?: number | null) {
  if (value == null || !Number.isFinite(Number(value))) return '--'
  return formatTokens(value)
}

function formatCost(value?: number | null) {
  const n = Number(value ?? 0)
  if (!Number.isFinite(n) || n <= 0) return '$0.00'
  if (n < 0.01) return `$${n.toFixed(4)}`
  return `$${n.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`
}

function formatDuration(ms?: number | null) {
  const n = Number(ms ?? 0)
  if (!Number.isFinite(n) || n <= 0) return '--'
  if (n >= 1000) return `${(n / 1000).toFixed(1)}s`
  return `${Math.round(n)}ms`
}

function formatTime(seconds?: number | null, lang = 'zh') {
  if (!seconds) return '--'
  return new Date(seconds * 1000).toLocaleString(lang === 'zh' ? 'zh-CN' : 'en-US', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  })
}

function pageRangeLabel(pageIndex: number, pageSize: number, total: number) {
  if (total <= 0) return '0 / 0'
  const start = pageIndex * pageSize + 1
  const end = Math.min(total, start + pageSize - 1)
  return `${start}-${end} / ${total}`
}

/** 推理强度显示原始 effort 值（Low/Medium/High/XHigh/Ultracode…）：这是模型/API 的
 *  协议术语，翻译成中文反而对不上文档与调试信息。 */
function formatReasoningEffort(value: string | null | undefined) {
  if (!value) return ''
  const trimmed = value.trim()
  return trimmed.charAt(0).toUpperCase() + trimmed.slice(1)
}

function formatPercent(value?: number | null) {
  const n = Number(value ?? 0)
  if (!Number.isFinite(n) || n <= 0) return '0%'
  return `${Math.round(n * 100)}%`
}

/** 占比：小份额保留一位小数，极小份额不显示成误导性的 0%。 */
function formatShare(value: number) {
  if (!Number.isFinite(value) || value <= 0) return '0%'
  const pct = value * 100
  if (pct < 0.1) return '<0.1%'
  if (pct < 10) return `${pct.toFixed(1)}%`
  return `${Math.round(pct)}%`
}

/** 坐标轴刻度：三位有效数字并去掉多余的 0，不与正文数值的固定小数位混用。 */
function formatAxis(value: number, metric: UsageMetric) {
  if (value <= 0) return metric === 'cost' ? '$0' : '0'
  if (metric === 'cost') return `$${Number(value.toPrecision(3)).toLocaleString('en-US', { maximumFractionDigits: 4 })}`
  const [divisor, unit] = value >= 1e9 ? [1e9, 'B'] : value >= 1e6 ? [1e6, 'M'] : value >= 1e3 ? [1e3, 'K'] : [1, '']
  return `${Number((value / divisor).toPrecision(3))}${unit}`
}

/** 把峰值向上取整到 1 / 2 / 2.5 / 5 × 10ⁿ 的四等分刻度。 */
function niceMax(peak: number) {
  const raw = peak / 4
  const magnitude = 10 ** Math.floor(Math.log10(raw))
  const normalized = raw / magnitude
  const step = (normalized <= 1 ? 1 : normalized <= 2 ? 2 : normalized <= 2.5 ? 2.5 : normalized <= 5 ? 5 : 10) * magnitude
  return step * 4
}

type TokenTotals = Pick<UsageTrendPoint, 'inputTokens' | 'outputTokens' | 'cachedInputTokens' | 'cacheCreationInputTokens'> & {
  reasoningTokens?: number
}

/** Token 的四个互斥组成部分；趋势图与构成条共用同一口径和配色，四项相加即处理总量。 */
const TOKEN_PARTS: {
  key: string
  labelZh: string
  labelEn: string
  light: string
  dark: string
  value: (totals: TokenTotals) => number
}[] = [
  { key: 'cached', labelZh: '缓存读取', labelEn: 'Cache read', light: '#0ea5c6', dark: '#38bdf8', value: t => t.cachedInputTokens },
  {
    key: 'uncached',
    labelZh: '非缓存输入',
    labelEn: 'Uncached input',
    light: '#356ae6',
    dark: '#6096fd',
    value: t => Math.max(0, t.inputTokens - t.cachedInputTokens - t.cacheCreationInputTokens),
  },
  { key: 'cacheWrite', labelZh: '缓存写入', labelEn: 'Cache write', light: '#d98a2b', dark: '#f2b14c', value: t => t.cacheCreationInputTokens },
  { key: 'output', labelZh: '输出', labelEn: 'Output', light: '#16a37f', dark: '#34d399', value: t => t.outputTokens },
]

const HIT_RATE_COLOR = { light: '#7c5ce6', dark: '#b49bff' }

/** 来源配色：份额条、来源列表与趋势图堆叠共用，克制饱和度、明暗主题下均具辨识度。 */
const SOURCE_COLORS_LIGHT = ['#356ae6', '#0f9f8f', '#7c5ce6', '#d98a2b', '#cf5c78']
const SOURCE_COLORS_DARK = ['#6096fd', '#2dd4bf', '#a38bfa', '#f2b14c', '#e87995']
function shareColor(index: number, isDark = false) {
  const palette = isDark ? SOURCE_COLORS_DARK : SOURCE_COLORS_LIGHT
  return palette[Math.min(index, palette.length - 1)]
}
const OTHER_COLOR = 'var(--text-faint)'

function trendHitRate(point: UsageTrendPoint): number | null {
  if (point.inputTokens <= 0) return null
  return Math.min(1, point.cachedInputTokens / point.inputTokens)
}

/// 单调三次插值(Fritsch-Carlson)平滑折线:曲线严格保持在相邻数据点范围内,
/// 永不过冲——尖峰旁的零值段不会被拉出负凹(Catmull-Rom 会,已踩过)。
function smoothPath(coords: { x: number; y: number }[]): string {
  const n = coords.length
  if (n === 0) return ''
  if (n === 1) return `M ${coords[0].x.toFixed(1)} ${coords[0].y.toFixed(1)}`
  const dx: number[] = []
  const slope: number[] = []
  for (let i = 0; i < n - 1; i++) {
    dx.push(coords[i + 1].x - coords[i].x)
    slope.push(dx[i] !== 0 ? (coords[i + 1].y - coords[i].y) / dx[i] : 0)
  }
  const tangent: number[] = [slope[0]]
  for (let i = 1; i < n - 1; i++) {
    const a = slope[i - 1]
    const b = slope[i]
    tangent.push(a * b <= 0 ? 0 : (2 * a * b) / (a + b))
  }
  tangent.push(slope[n - 2])
  let path = `M ${coords[0].x.toFixed(1)} ${coords[0].y.toFixed(1)}`
  for (let i = 0; i < n - 1; i++) {
    const h = dx[i] / 3
    const c1x = coords[i].x + h
    const c1y = coords[i].y + tangent[i] * h
    const c2x = coords[i + 1].x - h
    const c2y = coords[i + 1].y - tangent[i + 1] * h
    path += ` C ${c1x.toFixed(1)} ${c1y.toFixed(1)}, ${c2x.toFixed(1)} ${c2y.toFixed(1)}, ${coords[i + 1].x.toFixed(1)} ${coords[i + 1].y.toFixed(1)}`
  }
  return path
}

function trendAxisLabel(point: UsageTrendPoint, lang: string) {
  const match = /^(\d{4})-(\d{2})-(\d{2})/.exec(point.date)
  if (!match || point.date.includes(' ')) return point.label
  const month = Number(match[2])
  const day = Number(match[3])
  return lang === 'zh' ? `${month}月${day}日` : `${month}/${day}`
}

/** 悬停卡片标题：按小时聚合时补上日期，跨天的 24 小时范围才不会分不清是哪天。 */
function trendPointTitle(point: UsageTrendPoint, lang: string) {
  const hourly = /^\d{4}-(\d{2})-(\d{2}) (\d{2})/.exec(point.date)
  if (!hourly) return trendAxisLabel(point, lang)
  const month = Number(hourly[1])
  const day = Number(hourly[2])
  return lang === 'zh' ? `${month}月${day}日 ${hourly[3]}:00` : `${month}/${day} ${hourly[3]}:00`
}

function trendAxisIndexes(count: number, maxLabels: number) {
  if (count <= maxLabels) return Array.from({ length: count }, (_, index) => index)
  const gaps = maxLabels - 1
  return Array.from(new Set(Array.from({ length: maxLabels }, (_, step) => Math.round((step * (count - 1)) / gaps))))
}

/** 图表按容器实际像素宽度绘制，文字不随 viewBox 缩放而变形。 */
function useElementWidth(fallback: number) {
  const ref = useRef<HTMLDivElement | null>(null)
  const [width, setWidth] = useState(fallback)
  useLayoutEffect(() => {
    const element = ref.current
    if (!element) return
    const initial = Math.round(element.getBoundingClientRect().width)
    if (initial > 0) setWidth(initial)
    if (typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(entries => {
      const next = Math.round(entries[0]?.contentRect.width ?? 0)
      if (next > 0) setWidth(next)
    })
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  return [ref, width] as const
}

const CHART_HEIGHT = 256

/** 顶部圆角柱体路径：堆叠柱状图只有最顶层圆角，底边与基线平齐。 */
function barSegmentPath(x: number, y: number, w: number, h: number, topRadius: number, bottomRadius = 0) {
  const tr = Math.max(0, Math.min(topRadius, w / 2, h / 2))
  const br = Math.max(0, Math.min(bottomRadius, w / 2, h / 2))
  const x2 = x + w
  const y2 = y + h
  return [
    `M ${(x + tr).toFixed(1)} ${y.toFixed(1)}`,
    `L ${(x2 - tr).toFixed(1)} ${y.toFixed(1)}`,
    tr > 0 ? `Q ${x2.toFixed(1)} ${y.toFixed(1)} ${x2.toFixed(1)} ${(y + tr).toFixed(1)}` : '',
    `L ${x2.toFixed(1)} ${(y2 - br).toFixed(1)}`,
    br > 0 ? `Q ${x2.toFixed(1)} ${y2.toFixed(1)} ${(x2 - br).toFixed(1)} ${y2.toFixed(1)}` : '',
    `L ${(x + br).toFixed(1)} ${y2.toFixed(1)}`,
    br > 0 ? `Q ${x.toFixed(1)} ${y2.toFixed(1)} ${x.toFixed(1)} ${(y2 - br).toFixed(1)}` : '',
    `L ${x.toFixed(1)} ${(y + tr).toFixed(1)}`,
    tr > 0 ? `Q ${x.toFixed(1)} ${y.toFixed(1)} ${(x + tr).toFixed(1)} ${y.toFixed(1)}` : '',
    'Z',
  ].filter(Boolean).join(' ')
}

/** 仅对非零连续段描边，避免面积图在连续零值区间拖出突兀的贴底亮线。 */
function activeLinePaths(coords: { x: number; y: number }[], values: number[]): string[] {
  const runs: { x: number; y: number }[][] = []
  let start = -1
  for (let i = 0; i < values.length; i++) {
    if (values[i] > 0) {
      if (start === -1) start = Math.max(0, i - 1)
    } else if (start !== -1) {
      runs.push(coords.slice(start, i + 1))
      start = -1
    }
  }
  if (start !== -1) runs.push(coords.slice(start))
  return runs.filter(run => run.length > 1).map(run => smoothPath(run))
}

type ChartSource = { id: string; label: string; color: string }
type ChartSeries = { key: string; label: string; color: string; value: (point: UsageTrendPoint) => number }

/** 趋势图：默认堆叠圆角柱状图（稀疏与高峰数据都利落），可切换平滑面积图；叠加均值线、峰值标签与请求量刻度。 */
function TrendChart({
  points,
  lang,
  metric,
  chartMode,
  sources,
  otherLabel,
  highlightId,
  onHoverSource,
  onToggleSource,
  activeProvider,
  range,
  hasActiveFilters,
  onChangeRange,
  onResetFilters,
}: {
  points: UsageTrendPoint[]
  lang: string
  metric: UsageMetric
  chartMode: ChartMode
  sources: ChartSource[]
  otherLabel?: string
  highlightId?: string | null
  onHoverSource?: (id: string | null) => void
  onToggleSource?: (id: string) => void
  activeProvider?: string
  range: UsageRange
  hasActiveFilters: boolean
  onChangeRange: (next: UsageRange) => void
  onResetFilters: () => void
}) {
  const zh = lang === 'zh'
  const isDark = useDocumentDark()
  const gradientPrefix = useId().replace(/:/g, '')
  const [wrapRef, width] = useElementWidth(760)
  const [hidden, setHidden] = useState<Set<string>>(() => new Set())
  const [hoverIndex, setHoverIndex] = useState<number | null>(null)
  const hover = hoverIndex != null && hoverIndex < points.length ? hoverIndex : null
  const formatValue = metric === 'cost' ? formatCost : formatTokens

  const series = useMemo<ChartSeries[]>(() => {
    if (metric === 'tokens') {
      return TOKEN_PARTS.filter(part => !hidden.has(part.key)).map(part => ({
        key: part.key,
        label: zh ? part.labelZh : part.labelEn,
        color: isDark ? part.dark : part.light,
        value: part.value,
      }))
    }
    const total: ChartSeries = {
      key: 'cost',
      label: zh ? '费用' : 'Cost',
      color: shareColor(0, isDark),
      value: point => point.costUsd,
    }
    if (sources.length === 0 || !points.some(point => point.sources?.length)) return [total]
    const sourceCost = (point: UsageTrendPoint, id: string) => point.sources?.find(item => item.providerId === id)?.costUsd ?? 0
    const stacked: ChartSeries[] = sources.map(source => ({
      key: source.id,
      label: source.label,
      color: source.color,
      value: point => sourceCost(point, source.id),
    }))
    if (otherLabel) {
      stacked.push({
        key: 'other',
        label: otherLabel,
        color: OTHER_COLOR,
        value: point => Math.max(0, point.costUsd - sources.reduce((sum, source) => sum + sourceCost(point, source.id), 0)),
      })
    }
    const visible = stacked.filter(item => points.some(point => item.value(point) > 0))
    return visible.length > 0 ? visible : [total]
  }, [hidden, isDark, metric, otherLabel, points, sources, zh])
  const showRate = metric === 'tokens' && !hidden.has('hitRate')
  const rateColor = isDark ? HIT_RATE_COLOR.dark : HIT_RATE_COLOR.light

  const padLeft = 52
  const padRight = showRate ? 38 : 10
  const padTop = 26
  const stripHeight = 22
  const stripGap = 14
  const bottomAxisSpace = 24
  const plotWidth = Math.max(60, width - padLeft - padRight)
  const plotHeight = CHART_HEIGHT - padTop - stripGap - stripHeight - bottomAxisSpace
  const baseline = padTop + plotHeight
  const stripTop = baseline + stripGap
  const stripBottom = stripTop + stripHeight

  const slotWidth = points.length > 0 ? plotWidth / points.length : plotWidth
  const colWidth = points.length > 0 ? Math.max(4, Math.min(26, slotWidth * 0.62)) : 18
  const reqBarWidth = Math.max(2, Math.min(8, colWidth * 0.48))
  const areaStep = points.length > 1 ? plotWidth / (points.length - 1) : 0

  const geom = useMemo(() => {
    const tops: number[][] = []
    let running = points.map(() => 0)
    for (const item of series) {
      running = running.map((value, index) => value + Math.max(0, item.value(points[index])))
      tops.push(running)
    }
    const totals = running
    const peak = Math.max(0, ...totals)
    const max = niceMax(peak > 0 ? peak : metric === 'cost' ? 0.01 : 4)
    const x = (index: number) => {
      if (chartMode === 'bar') {
        return points.length > 0 ? padLeft + slotWidth * (index + 0.5) : padLeft + plotWidth / 2
      }
      return points.length > 1 ? padLeft + areaStep * index : padLeft + plotWidth / 2
    }
    const y = (value: number) => baseline - (value / max) * plotHeight
    const coords = (values: number[]) => values.map((value, index) => ({ x: x(index), y: y(value) }))
    const right = x(Math.max(0, points.length - 1))
    const left = x(0)
    const layers = series.map((item, layer) => {
      const topCoords = coords(tops[layer])
      const line = smoothPath(topCoords)
      const activeLines = activeLinePaths(topCoords, tops[layer])
      const floor = layer === 0
        ? ` L ${right.toFixed(1)} ${baseline} L ${left.toFixed(1)} ${baseline}`
        : ` ${smoothPath(coords(tops[layer - 1]).reverse()).replace(/^M/, 'L')}`
      const sum = points.reduce((acc, point) => acc + Math.max(0, item.value(point)), 0)
      return { ...item, line, activeLines, area: `${line}${floor} Z`, top: tops[layer], sum }
    })
    const grand = layers.reduce((acc, layer) => acc + layer.sum, 0)
    const outlined = layers.filter((layer, index) => index === 0 || layer.sum >= grand * 0.01)
    const ratePath = smoothPath(points.flatMap((point, index) => {
      const rate = trendHitRate(point)
      return rate == null ? [] : [{ x: x(index), y: baseline - rate * plotHeight }]
    }))
    const peakIndex = totals.indexOf(peak)
    const average = totals.length > 0 ? totals.reduce((sum, value) => sum + value, 0) / totals.length : 0
    const maxRequests = Math.max(1, ...points.map(point => point.requests))
    const hasRequests = points.some(point => point.requests > 0)
    return { max, x, y, layers, outlined, ratePath, totals, peak, peakIndex, average, maxRequests, hasRequests }
  }, [areaStep, baseline, chartMode, metric, plotHeight, plotWidth, points, series, slotWidth])

  const isZeroSeries = points.length > 0 && geom.peak === 0 && !geom.hasRequests

  const toggleSeries = useCallback((key: string) => {
    setHidden(previous => {
      const next = new Set(previous)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  }, [])

  const onMove = useCallback(
    (event: ReactMouseEvent<SVGSVGElement>) => {
      if (points.length === 0 || isZeroSeries) return
      const rect = event.currentTarget.getBoundingClientRect()
      const relX = event.clientX - rect.left - padLeft
      const index = chartMode === 'bar'
        ? Math.floor(relX / Math.max(1, slotWidth))
        : areaStep > 0 ? Math.round(relX / areaStep) : 0
      setHoverIndex(Math.max(0, Math.min(points.length - 1, index)))
    },
    [areaStep, chartMode, isZeroSeries, points.length, slotWidth],
  )

  const onKeyDown = useCallback(
    (event: ReactKeyboardEvent<HTMLDivElement>) => {
      if (points.length === 0 || isZeroSeries) return
      if (event.key === 'Escape') { setHoverIndex(null); return }
      if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return
      event.preventDefault()
      const delta = event.key === 'ArrowLeft' ? -1 : 1
      setHoverIndex(previous => Math.max(0, Math.min(points.length - 1, (previous ?? (delta > 0 ? -1 : points.length)) + delta)))
    },
    [isZeroSeries, points.length],
  )

  const legendToggle = (key: string, label: string, swatch: ReactNode) => (
    <button
      key={key}
      type="button"
      onClick={() => toggleSeries(key)}
      aria-pressed={!hidden.has(key)}
      className="usage-legend-btn"
      data-tauri-drag-region="false"
    >
      {swatch}
      <span>{label}</span>
    </button>
  )

  const stacked = geom.layers.length > 1
  const dimmedLayer = (key: string) => stacked && highlightId != null && geom.layers.some(layer => layer.key === highlightId) && key !== highlightId
  const hoverPoint = !isZeroSeries && hover != null ? points[hover] : null
  const hoverX = hover != null ? geom.x(hover) : 0
  const tooltipLeft = hoverX > width * 0.55
    ? Math.max(8, hoverX - TOOLTIP_WIDTH - 14)
    : Math.min(Math.max(8, width - TOOLTIP_WIDTH - 8), hoverX + 14)
  const maxLabels = Math.max(2, Math.min(8, Math.floor(plotWidth / 84)))
  const showMarks = points.length > 1 && geom.peak > 0
  const peakX = geom.x(Math.max(0, geom.peakIndex))
  const peakY = geom.y(geom.peak)
  const peakLabel = formatValue(geom.peak)
  const peakPillW = Math.max(44, peakLabel.length * 6.4 + 14)
  const peakPillX = Math.max(padLeft, Math.min(padLeft + plotWidth - peakPillW, peakX - peakPillW / 2))
  const peakPillY = Math.max(1, peakY - 24)
  const averageY = geom.y(geom.average)
  const avgLabel = `${zh ? '均值' : 'Avg'} ${formatValue(geom.average)}`
  const avgLabelW = Math.max(48, avgLabel.length * 6.2 + 8)
  const avgLabelX = padLeft + plotWidth - avgLabelW
  const avgLabelY = Math.max(padTop + 2, averageY - 17)
  const axisText = 'fill-[var(--text-faint)] text-[10.5px] tabular-nums'

  const quickRangeTarget: UsageRange = range === 'today' || range === '1d' ? '7d' : 'all'
  const quickRangeLabel = quickRangeTarget === '7d'
    ? (zh ? '查看近 7 日' : 'View last 7 days')
    : (zh ? '查看全部范围' : 'View all time')

  return (
    <div className="usage-chart-wrap">
      {metric === 'tokens' && points.length > 0 && (
        <div className="usage-chart-legend">
          {TOKEN_PARTS.map(part => legendToggle(
            part.key,
            zh ? part.labelZh : part.labelEn,
            <span className={SWATCH} style={{ backgroundColor: isDark ? part.dark : part.light }} />,
          ))}
          {legendToggle(
            'hitRate',
            zh ? '缓存命中率' : 'Cache hit rate',
            <span
              className="h-0.5 w-3 rounded-full"
              style={{ backgroundImage: `repeating-linear-gradient(90deg, ${rateColor} 0 3px, transparent 3px 5px)` }}
            />,
          )}
        </div>
      )}
      {metric === 'cost' && !isZeroSeries && stacked && (
        <div className="usage-chart-legend">
          {geom.layers.map(layer => {
            if (layer.key === 'other') {
              return (
                <span key="other" className="usage-legend-static">
                  <span className={SWATCH} style={{ backgroundColor: OTHER_COLOR }} />
                  <span>{layer.label}</span>
                </span>
              )
            }
            const active = activeProvider === layer.key
            const isDim = dimmedLayer(layer.key)
            return (
              <button
                key={layer.key}
                type="button"
                onMouseEnter={() => onHoverSource?.(layer.key)}
                onMouseLeave={() => onHoverSource?.(null)}
                onFocus={() => onHoverSource?.(layer.key)}
                onBlur={() => onHoverSource?.(null)}
                onClick={() => onToggleSource?.(layer.key)}
                className={`usage-legend-btn ${active ? 'usage-legend-btn--active' : ''}`}
                style={{ opacity: isDim ? 0.42 : 1 }}
                data-tauri-drag-region="false"
              >
                <span className={SWATCH} style={{ backgroundColor: layer.color }} />
                <span>{layer.label}</span>
              </button>
            )
          })}
        </div>
      )}

      <div ref={wrapRef} className="min-w-0">
        {points.length === 0 ? (
          <div
            className="flex flex-col items-center justify-center gap-2 rounded-lg text-xs text-[var(--text-muted)]"
            style={{ height: CHART_HEIGHT }}
          >
            <span>{zh ? '这个范围内暂无趋势数据' : 'No trend data in this range'}</span>
            {hasActiveFilters ? (
              <Button size="sm" onClick={onResetFilters} data-tauri-drag-region="false">
                {zh ? '清除筛选' : 'Clear filters'}
              </Button>
            ) : range !== 'all' ? (
              <Button size="sm" onClick={() => onChangeRange(quickRangeTarget)} data-tauri-drag-region="false">
                {quickRangeLabel}
              </Button>
            ) : null}
          </div>
        ) : (
          <div
            className="relative rounded-md outline-none focus-visible:ring-2 focus-visible:ring-ring"
            tabIndex={isZeroSeries ? -1 : 0}
            onKeyDown={onKeyDown}
            onBlur={() => setHoverIndex(null)}
            title={isZeroSeries ? undefined : (zh ? '悬停或用左右方向键查看各时间点' : 'Hover or use arrow keys to inspect each point')}
            data-tauri-drag-region="false"
          >
            <svg
              width={width}
              height={CHART_HEIGHT}
              viewBox={`0 0 ${width} ${CHART_HEIGHT}`}
              className="block overflow-visible"
              role="img"
              aria-label={metric === 'cost' ? (zh ? '费用趋势图（美元）' : 'Cost trend in USD') : (zh ? 'Token 用量趋势' : 'Token usage trend')}
              onMouseMove={onMove}
              onMouseLeave={() => setHoverIndex(null)}
            >
              <defs>
                {geom.layers.map((layer, index) => (
                  <linearGradient key={layer.key} id={`${gradientPrefix}-grad-${index}`} x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stopColor={layer.color} stopOpacity={stacked ? 0.3 : 0.22} />
                    <stop offset="100%" stopColor={layer.color} stopOpacity={stacked ? 0.04 : 0.01} />
                  </linearGradient>
                ))}
              </defs>

              {/* 极简水平参考网格 */}
              {[0, 1, 2, 3, 4].map(tick => {
                const y = baseline - (tick / 4) * plotHeight
                return (
                  <g key={tick}>
                    <line
                      x1={padLeft}
                      x2={padLeft + plotWidth}
                      y1={y}
                      y2={y}
                      stroke={tick === 0 ? 'var(--theme-surface-border-strong)' : 'var(--theme-surface-border)'}
                      strokeDasharray={tick === 0 ? undefined : '2 5'}
                      strokeOpacity={tick === 0 ? 0.9 : isZeroSeries ? 0.45 : 0.7}
                    />
                    {(!isZeroSeries || tick === 0) && (
                      <text x={padLeft - 10} y={y + 3.5} textAnchor="end" className={axisText}>
                        {formatAxis((geom.max * tick) / 4, metric)}
                      </text>
                    )}
                    {!isZeroSeries && showRate && tick % 2 === 0 && (
                      <text x={padLeft + plotWidth + 8} y={y + 3.5} className={axisText}>{tick * 25}%</text>
                    )}
                  </g>
                )
              })}

              {/* 悬停列背景光带（柱状模式） */}
              {!isZeroSeries && chartMode === 'bar' && hover != null && (
                <rect
                  x={geom.x(hover) - Math.max(colWidth + 6, slotWidth * 0.85) / 2}
                  y={padTop - 4}
                  width={Math.max(colWidth + 6, slotWidth * 0.85)}
                  height={stripBottom - padTop + 4}
                  rx={5}
                  fill="var(--text)"
                  fillOpacity={0.04}
                />
              )}

              {/* 主数据区：堆叠圆角柱状图 */}
              {!isZeroSeries && chartMode === 'bar' && points.map((point, index) => {
                const total = geom.totals[index]
                if (total <= 0) return null
                const cx = geom.x(index)
                const bx = cx - colWidth / 2
                const colDim = hover != null && hover !== index
                const activeSegments = geom.layers
                  .map(layer => ({ layer, val: Math.max(0, layer.value(point)) }))
                  .filter(item => item.val > 0)
                if (activeSegments.length === 0) return null
                const totalH = Math.max(2, (total / geom.max) * plotHeight)
                const colTopY = Math.max(padTop, baseline - totalH)
                const scaleH = baseline - colTopY
                let acc = 0
                return (
                  <g
                    key={point.date}
                    style={{ opacity: colDim ? 0.4 : 1, transition: 'opacity 140ms ease' }}
                  >
                    {activeSegments.map((seg, segIdx) => {
                      const isTop = segIdx === activeSegments.length - 1
                      const startRatio = acc / total
                      acc += seg.val
                      const endRatio = acc / total
                      const rawBottom = baseline - startRatio * scaleH
                      const rawTop = baseline - endRatio * scaleH
                      const rawH = rawBottom - rawTop
                      const seam = !isTop && rawH >= 3.5 ? 1.2 : 0
                      const drawTop = rawTop + seam
                      const drawH = Math.max(0.8, rawBottom - drawTop)
                      const layerDim = dimmedLayer(seg.layer.key)
                      const topR = isTop ? Math.min(4, colWidth / 2, drawH) : 0
                      return (
                        <path
                          key={seg.layer.key}
                          d={barSegmentPath(bx, drawTop, colWidth, drawH, topR, 0)}
                          fill={seg.layer.color}
                          fillOpacity={layerDim ? 0.16 : 0.92}
                          className="transition-[fill-opacity] duration-150"
                        />
                      )
                    })}
                  </g>
                )
              })}

              {/* 主数据区：平滑面积图（可选切换） */}
              {!isZeroSeries && chartMode === 'area' && points.length > 1 && geom.layers.map((layer, index) => (
                <path
                  key={`area-${layer.key}`}
                  d={layer.area}
                  fill={`url(#${gradientPrefix}-grad-${index})`}
                  fillOpacity={stacked ? (dimmedLayer(layer.key) ? 0.12 : highlightId === layer.key ? 1 : 0.9) : 1}
                  className="transition-[fill-opacity] duration-150"
                />
              ))}

              {!isZeroSeries && chartMode === 'area' && [...geom.outlined].reverse().map(layer => (
                <g key={layer.key}>
                  {layer.activeLines.map((d, segIdx) => (
                    <path
                      key={segIdx}
                      d={d}
                      fill="none"
                      stroke={layer.color}
                      strokeWidth={stacked ? 1.65 : 2}
                      strokeOpacity={dimmedLayer(layer.key) ? 0.2 : 0.95}
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      className="transition-[stroke-opacity] duration-150"
                    />
                  ))}
                </g>
              ))}

              {!isZeroSeries && chartMode === 'area' && points.length === 1 && geom.layers.map(layer => (
                <circle key={`single-${layer.key}`} cx={geom.x(0)} cy={geom.y(layer.top[0])} r="4" fill={layer.color} stroke="var(--theme-surface)" strokeWidth="2" />
              ))}

              {/* 缓存命中率曲线（Tokens 模式） */}
              {!isZeroSeries && showRate && geom.ratePath && (
                <path d={geom.ratePath} fill="none" stroke={rateColor} strokeWidth="1.5" strokeDasharray="3 4" strokeLinecap="round" />
              )}

              {/* 均值参考线与反色峰值胶囊 */}
              {showMarks && (
                <g className={hoverPoint ? 'opacity-20 transition-opacity duration-150' : 'transition-opacity duration-150'}>
                  <line
                    x1={padLeft}
                    x2={padLeft + plotWidth}
                    y1={averageY}
                    y2={averageY}
                    stroke="var(--text-muted)"
                    strokeOpacity="0.32"
                    strokeDasharray="3 4"
                  />
                  <rect
                    x={avgLabelX}
                    y={avgLabelY}
                    width={avgLabelW}
                    height={15}
                    rx={3}
                    fill="var(--theme-surface)"
                    fillOpacity={0.88}
                  />
                  <text
                    x={avgLabelX + avgLabelW - 2}
                    y={avgLabelY + 11}
                    textAnchor="end"
                    className="fill-[var(--text-muted)] text-[10px] tabular-nums"
                  >
                    {avgLabel}
                  </text>
                  {chartMode === 'area' && (
                    <circle cx={peakX} cy={peakY} r="3.2" fill="var(--theme-surface)" stroke="var(--text)" strokeWidth="1.75" />
                  )}
                  <rect
                    x={peakPillX}
                    y={peakPillY}
                    width={peakPillW}
                    height={17}
                    rx={5}
                    fill="var(--text)"
                  />
                  <text
                    x={peakPillX + peakPillW / 2}
                    y={peakPillY + 11.5}
                    textAnchor="middle"
                    className="fill-[var(--theme-surface)] text-[10px] font-medium tabular-nums"
                  >
                    {peakLabel}
                  </text>
                </g>
              )}

              {/* 轻量化请求量刻度（无灰色底槽） */}
              <text x={padLeft - 10} y={stripBottom - 2} textAnchor="end" className={axisText}>{zh ? '请求' : 'Req'}</text>
              <line x1={padLeft} x2={padLeft + plotWidth} y1={stripBottom} y2={stripBottom} stroke="var(--theme-surface-border)" strokeOpacity="0.7" />
              {points.map((point, index) => point.requests > 0 && (
                <rect
                  key={point.date}
                  x={Math.max(padLeft, Math.min(padLeft + plotWidth - reqBarWidth, geom.x(index) - reqBarWidth / 2))}
                  y={stripBottom - Math.max(2, (point.requests / geom.maxRequests) * (stripHeight - 3))}
                  width={reqBarWidth}
                  height={Math.max(2, (point.requests / geom.maxRequests) * (stripHeight - 3))}
                  rx={Math.min(1.5, reqBarWidth / 2)}
                  fill={hover === index ? 'var(--accent)' : 'var(--text)'}
                  fillOpacity={hover === index ? 0.88 : 0.2}
                />
              ))}

              {/* 时间轴刻度 */}
              {trendAxisIndexes(points.length, maxLabels).map(index => (
                <text
                  key={index}
                  x={geom.x(index)}
                  y={CHART_HEIGHT - 5}
                  textAnchor={
                    points.length === 1 || chartMode === 'bar'
                      ? (index === 0 && geom.x(index) - padLeft < 24 ? 'start' : index === points.length - 1 && padLeft + plotWidth - geom.x(index) < 24 ? 'end' : 'middle')
                      : (index === 0 ? 'start' : index === points.length - 1 ? 'end' : 'middle')
                  }
                  className={axisText}
                >
                  {trendAxisLabel(points[index], lang)}
                </text>
              ))}

              {/* 面积图悬停准线与数据点 */}
              {hoverPoint && hover != null && chartMode === 'area' && (
                <>
                  <line
                    x1={hoverX}
                    x2={hoverX}
                    y1={padTop}
                    y2={stripBottom}
                    stroke="var(--theme-surface-border-strong)"
                    strokeDasharray="2 3"
                  />
                  {geom.outlined.map((layer, index) => (stacked ? layer.value(hoverPoint) > 0 : index === 0) && (
                    <circle
                      key={`dot-${layer.key}`}
                      cx={hoverX}
                      cy={geom.y(layer.top[hover])}
                      r="4"
                      fill={layer.color}
                      stroke="var(--theme-surface)"
                      strokeWidth="2"
                    />
                  ))}
                </>
              )}
            </svg>

            {isZeroSeries && (
              <div className="usage-chart-empty-overlay">
                <div className="usage-chart-empty-card">
                  <p className="usage-chart-empty-text">
                    {hasActiveFilters
                      ? (zh ? '当前筛选条件下暂无用量记录' : 'No usage matches the active filters')
                      : (zh ? '当前时间范围内暂无用量记录' : 'No usage recorded in this time range')}
                  </p>
                  {hasActiveFilters ? (
                    <Button size="sm" onClick={onResetFilters} data-tauri-drag-region="false">
                      {zh ? '清除筛选' : 'Clear filters'}
                    </Button>
                  ) : range !== 'all' ? (
                    <Button size="sm" onClick={() => onChangeRange(quickRangeTarget)} data-tauri-drag-region="false">
                      {quickRangeLabel}
                    </Button>
                  ) : null}
                </div>
              </div>
            )}

            {hoverPoint && hover != null && (
              <div
                className="usage-chart-tooltip"
                style={{ left: tooltipLeft }}
                role="status"
              >
                <div className="mb-1.5 flex items-baseline justify-between gap-3">
                  <span className="text-[var(--text-muted)]">{trendPointTitle(hoverPoint, lang)}</span>
                  <span className="text-[13px] font-semibold tabular-nums text-[var(--text)]">{formatValue(geom.totals[hover])}</span>
                </div>
                {stacked && geom.layers.map(layer => layer.value(hoverPoint) > 0 && (
                  <TooltipRow
                    key={layer.key}
                    label={layer.label}
                    value={formatValue(layer.value(hoverPoint))}
                    color={layer.color}
                    detail={formatShare(geom.totals[hover] > 0 ? layer.value(hoverPoint) / geom.totals[hover] : 0)}
                  />
                ))}
                {showRate && (
                  <TooltipRow
                    label={zh ? '缓存命中率' : 'Cache hit rate'}
                    value={trendHitRate(hoverPoint) == null ? '--' : formatPercent(trendHitRate(hoverPoint))}
                    color={rateColor}
                  />
                )}
                <div className="mt-1.5 border-t border-[var(--divider)] pt-1.5">
                  {metric === 'cost'
                    ? <TooltipRow label="Tokens" value={formatTokens(hoverPoint.totalTokens)} />
                    : <TooltipRow label={zh ? '费用' : 'Cost'} value={formatCost(hoverPoint.costUsd)} />}
                  <TooltipRow label={zh ? '请求' : 'Requests'} value={formatCount(hoverPoint.requests)} />
                  {metric === 'cost' && hoverPoint.requests > 0 && (
                    <TooltipRow label={zh ? '单次请求' : 'Per request'} value={formatCost(hoverPoint.costUsd / hoverPoint.requests)} />
                  )}
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  )
}

/** 趋势图底栏读数：峰值、均值、单次请求与综合单价。 */
function TrendStats({ points, metric, lang, hourly, summary }: {
  points: UsageTrendPoint[]
  metric: UsageMetric
  lang: string
  hourly: boolean
  summary: UsageSummary | undefined
}) {
  const zh = lang === 'zh'
  if (points.length === 0) return null
  const formatValue = metric === 'cost' ? formatCost : formatTokens
  const values = points.map(point => (metric === 'cost' ? point.costUsd : point.totalTokens))
  const total = values.reduce((sum, value) => sum + value, 0)
  const peak = Math.max(0, ...values)
  const active = points.filter(point => point.requests > 0).length
  const requests = summary?.totalRequests ?? 0
  const cost = summary?.totalCostUsd ?? 0
  const tokens = summary?.totalTokens ?? 0
  const unit = hourly ? (zh ? '小时' : 'hours') : (zh ? '天' : 'days')
  const items = [
    {
      label: zh ? '峰值' : 'Peak',
      value: peak > 0 ? formatValue(peak) : '—',
      detail: peak > 0 ? trendPointTitle(points[values.indexOf(peak)], lang) : (zh ? '暂无用量' : 'No usage'),
    },
    {
      label: hourly ? (zh ? '平均每小时' : 'Hourly average') : (zh ? '平均每天' : 'Daily average'),
      value: formatValue(total / points.length),
      detail: zh ? `${active}/${points.length} ${unit}有用量` : `${active}/${points.length} ${unit} active`,
    },
    {
      label: zh ? '单次请求' : 'Per request',
      value: requests > 0 ? formatValue(total / requests) : '—',
      detail: zh ? `${formatCount(requests)} 次请求` : `${formatCount(requests)} requests`,
    },
    {
      label: zh ? '每百万 Token' : 'Per 1M tokens',
      value: tokens > 0 && cost > 0 ? formatCost((cost / tokens) * 1_000_000) : '—',
      detail: zh ? '含缓存的综合单价' : 'Blended, cache included',
    },
  ]
  return (
    <dl className="usage-trend-stats">
      {items.map(item => (
        <div key={item.label} className="usage-trend-stat">
          <dt>{item.label}</dt>
          <dd className="usage-trend-stat-val">{item.value}</dd>
          <dd className="usage-trend-stat-detail" title={item.detail}>{item.detail}</dd>
        </div>
      ))}
    </dl>
  )
}

function TooltipRow({ label, value, color, detail }: { label: string; value: string; color?: string; detail?: string }) {
  return (
    <div className="flex items-center justify-between gap-3 leading-[18px] text-[var(--text-muted)]">
      <span className="inline-flex min-w-0 items-center gap-1.5">
        {color && <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: color }} />}
        <span className="truncate">{label}</span>
      </span>
      <span className="shrink-0 tabular-nums text-[var(--text)]">
        {value}
        {detail && <span className="ml-1.5 inline-block w-9 text-right text-[var(--text-faint)]">{detail}</span>}
      </span>
    </div>
  )
}

function Seg<T extends string>({ options, value, onChange, ariaLabel }: {
  options: { id: T; label: string }[]
  value: T
  onChange: (id: T) => void
  ariaLabel: string
}) {
  return (
    <div className="kv-seg" role="group" aria-label={ariaLabel} data-tauri-drag-region="false">
      {options.map(option => (
        <button
          key={option.id}
          type="button"
          aria-pressed={value === option.id}
          className={value === option.id ? 'active' : ''}
          onClick={() => onChange(option.id)}
          data-tauri-drag-region="false"
        >
          {option.label}
        </button>
      ))}
    </div>
  )
}

function SourceIcon({ row, size = 16 }: { row: UsageSourceRow; size?: number }) {
  const id = row.providerId ?? row.id
  if (id.startsWith('cli:')) return <AgentIcon id={id.slice(4)} size={size} className="shrink-0" />
  return (
    <ProviderIcon
      name={row.provider?.name || row.providerName || row.label}
      baseUrl={row.provider?.baseUrl}
      iconKey={row.iconKey}
      size={size}
    />
  )
}

function isUnpriced(row: UsageGroupStats) {
  return row.requestCount > 0 && (row.unpricedRequests ?? 0) === row.requestCount
}

function rowMetric(row: UsageGroupStats, metric: UsageMetric) {
  return metric === 'cost' ? row.costUsd : row.totalTokens
}

function sortByMetric(rows: UsageGroupStats[] | undefined, metric: UsageMetric) {
  return [...(rows ?? [])].sort((a, b) => rowMetric(b, metric) - rowMetric(a, metric))
}

function sortGroupRows<T extends UsageGroupStats>(rows: T[], key: GroupSortKey, dir: SortDir): T[] {
  const factor = dir === 'desc' ? -1 : 1
  const read = (row: T) => {
    switch (key) {
      case 'cost': return row.costUsd
      case 'tokens': return row.totalTokens
      case 'requests': return row.requestCount
      case 'sessions': return row.sessionCount ?? 0
    }
  }
  return [...rows].sort((a, b) => (read(a) - read(b)) * factor)
}

const TRACK = 'bg-[color-mix(in_srgb,var(--text)_7%,transparent)]'
const SWATCH = 'h-[7px] w-[7px] shrink-0 rounded-full'

/** 顶部四卡 KPI 概览：消除空白左栏，在零数据与多数据下都均衡可读。 */
const KpiStrip = memo(function KpiStrip({
  stats,
  summary,
  metric,
  lang,
  allUnpriced,
  loading,
}: {
  stats: UsageStatsResponse | null
  summary: UsageSummary | undefined
  metric: UsageMetric
  lang: string
  allUnpriced: boolean
  loading: boolean
}) {
  const zh = lang === 'zh'
  const skeleton = !stats && loading
  const costText = !stats ? '—' : allUnpriced ? '—' : formatCost(summary?.totalCostUsd)
  const tokenText = !stats ? '—' : formatTokens(summary?.totalTokens)
  const requests = summary?.totalRequests ?? 0
  const sessions = summary?.sessionCount ?? 0
  const failed = summary?.failedRequests ?? 0
  const avgMs = summary?.averageDurationMs ?? null
  const inputTokens = summary?.inputTokens ?? 0
  const outputTokens = summary?.outputTokens ?? 0
  const cachedInputTokens = summary?.cachedInputTokens ?? 0
  const hitRate = inputTokens > 0 ? Math.min(1, cachedInputTokens / inputTokens) : 0
  const blendedPerMillion = (summary?.totalTokens ?? 0) > 0 && (summary?.totalCostUsd ?? 0) > 0
    ? formatCost(((summary?.totalCostUsd ?? 0) / (summary?.totalTokens ?? 1)) * 1_000_000)
    : null

  const costSub = allUnpriced
    ? (zh ? '全部记录未计价' : 'All records unpriced')
    : blendedPerMillion
      ? (zh ? `综合 ${blendedPerMillion} / 1M` : `${blendedPerMillion} / 1M blended`)
      : (zh ? '按 API 价格估算' : 'Estimated via API pricing')

  const tokenSub = zh
    ? `输入 ${formatTokens(inputTokens)} · 输出 ${formatTokens(outputTokens)}`
    : `In ${formatTokens(inputTokens)} · Out ${formatTokens(outputTokens)}`

  const activitySubParts = [
    `${formatCount(sessions)} ${zh ? '个会话' : 'sessions'}`,
    avgMs ? `${zh ? '均耗' : 'avg'} ${formatDuration(avgMs)}` : '',
  ].filter(Boolean)

  return (
    <section className="usage-kpi-grid" aria-label={zh ? '核心指标' : 'Key metrics'}>
      <div className="usage-kpi-card usage-kpi-card--hero">
        <div className="usage-kpi-head">
          <span className="usage-kpi-label">
            {metric === 'cost' ? (zh ? '预估费用' : 'Estimated cost') : (zh ? '处理 Token' : 'Processed tokens')}
          </span>
          {(summary?.unpricedRequests ?? 0) > 0 && metric === 'cost' && (
            <span className="usage-kpi-badge">
              {summary?.unpricedRequests} {zh ? '未计价' : 'unpriced'}
            </span>
          )}
        </div>
        <div className="usage-kpi-value">
          {skeleton ? <span className="usage-skeleton" /> : (metric === 'cost' ? costText : tokenText)}
        </div>
        <div className="usage-kpi-sub">
          <span className="usage-kpi-sub-text">{metric === 'cost' ? costSub : tokenSub}</span>
        </div>
      </div>

      <div className="usage-kpi-card">
        <div className="usage-kpi-head">
          <span className="usage-kpi-label">
            {metric === 'cost' ? (zh ? '处理 Token' : 'Processed tokens') : (zh ? '预估费用' : 'Estimated cost')}
          </span>
        </div>
        <div className="usage-kpi-value">
          {skeleton ? <span className="usage-skeleton" /> : (metric === 'cost' ? tokenText : costText)}
        </div>
        <div className="usage-kpi-sub">
          <span className="usage-kpi-sub-text">{metric === 'cost' ? tokenSub : costSub}</span>
        </div>
      </div>

      <div className="usage-kpi-card">
        <div className="usage-kpi-head">
          <span className="usage-kpi-label">{zh ? '请求数' : 'Requests'}</span>
          {failed > 0 && (
            <span className="kv-tag danger">
              {formatCount(failed)} {zh ? '失败' : 'err'}
            </span>
          )}
        </div>
        <div className="usage-kpi-value">
          {skeleton ? <span className="usage-skeleton" /> : formatCount(requests)}
        </div>
        <div className="usage-kpi-sub">
          <span className="usage-kpi-sub-text" title={activitySubParts.join(' · ')}>
            {activitySubParts.join(' · ')}
          </span>
        </div>
      </div>

      <div className="usage-kpi-card">
        <div className="usage-kpi-head">
          <span className="usage-kpi-label">{zh ? '缓存命中率' : 'Cache hit rate'}</span>
        </div>
        <div className="usage-kpi-value">
          {skeleton ? <span className="usage-skeleton" /> : formatPercent(hitRate)}
        </div>
        <div>
          <div className="usage-kpi-mini-track" aria-hidden="true">
            <div className="usage-kpi-mini-fill" style={{ width: `${Math.round(hitRate * 100)}%` }} />
          </div>
          <div className="usage-kpi-sub mt-1">
            <span className="usage-kpi-sub-text">
              {zh ? `缓存读取 ${formatTokens(cachedInputTokens)}` : `Cached read ${formatTokens(cachedInputTokens)}`}
            </span>
          </div>
        </div>
      </div>
    </section>
  )
})

/** 来源分布卡片：份额条 + 可点击筛选的来源列表，悬停联动趋势图高亮。 */
function SourceShareCard({
  rows,
  metric,
  lang,
  activeId,
  hoverId,
  onToggle,
  onHover,
}: {
  rows: UsageSourceRow[]
  metric: UsageMetric
  lang: string
  activeId: string
  hoverId: string | null
  onToggle: (id: string) => void
  onHover: (id: string | null) => void
}) {
  const zh = lang === 'zh'
  const isDark = useDocumentDark()
  if (rows.length === 0) return null
  const total = rows.reduce((sum, row) => sum + rowMetric(row, metric), 0)
  const top = rows.slice(0, SOURCE_ROW_LIMIT)
  const restRows = rows.slice(SOURCE_ROW_LIMIT)
  const restValue = restRows.reduce((sum, row) => sum + rowMetric(row, metric), 0)
  const share = (value: number) => (total > 0 ? value / total : 0)

  return (
    <section className="usage-card" aria-label={zh ? '来源分布' : 'Source distribution'}>
      <div className="usage-card-head">
        <div className="usage-card-title-group">
          <h3 className="usage-card-title">{zh ? '来源分布' : 'Sources'}</h3>
          <span className="usage-card-pill">{rows.length}</span>
        </div>
        {activeId ? (
          <Button size="sm" variant="ghost" onClick={() => onToggle(activeId)} data-tauri-drag-region="false">
            {zh ? '取消筛选' : 'Clear filter'}
          </Button>
        ) : (
          <span className="usage-card-meta">{zh ? '点击筛选' : 'Click to filter'}</span>
        )}
      </div>

      <div className="usage-card-body">
        <div className="usage-stacked-bar" aria-hidden="true">
          {top.map((row, index) => {
            const val = rowMetric(row, metric)
            const id = row.providerId ?? row.id
            if (val <= 0) return null
            const dim = hoverId != null && hoverId !== id
            return (
              <i
                key={row.id}
                className="usage-stacked-seg"
                style={{
                  flexGrow: val,
                  flexBasis: 0,
                  backgroundColor: shareColor(index, isDark),
                  opacity: dim ? 0.28 : 1,
                }}
              />
            )
          })}
          {restValue > 0 && (
            <i
              className="usage-stacked-seg"
              style={{
                flexGrow: restValue,
                flexBasis: 0,
                backgroundColor: OTHER_COLOR,
                opacity: hoverId != null ? 0.28 : 0.75,
              }}
            />
          )}
        </div>

        <div className="usage-source-list">
          {top.map((row, index) => {
            const id = row.providerId ?? row.id
            const active = activeId === id
            return (
              <button
                type="button"
                key={row.id}
                onClick={() => onToggle(id)}
                onMouseEnter={() => onHover(id)}
                onMouseLeave={() => onHover(null)}
                onFocus={() => onHover(id)}
                onBlur={() => onHover(null)}
                aria-pressed={active}
                title={active ? (zh ? `取消筛选 ${row.label}` : `Clear ${row.label} filter`) : (zh ? `筛选 ${row.label}` : `Filter ${row.label}`)}
                className={`usage-source-row ${active ? 'usage-source-row--active' : ''}`}
                data-tauri-drag-region="false"
              >
                <div className="flex items-start gap-2.5">
                  <div className="mt-0.5 flex shrink-0 items-center gap-2">
                    <span className={SWATCH} style={{ backgroundColor: shareColor(index, isDark) }} />
                    <SourceIcon row={row} size={15} />
                  </div>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-2 text-[12.5px] text-[var(--text)]">
                      <span className="min-w-0 truncate font-medium">{row.label}</span>
                      <span className="shrink-0 font-medium tabular-nums">
                        {metric === 'cost' ? (isUnpriced(row) ? '—' : formatCost(row.costUsd)) : formatTokens(row.totalTokens)}
                      </span>
                    </div>
                    <div className="mt-0.5 flex items-center justify-between gap-2 text-[11px] tabular-nums text-[var(--text-muted)]">
                      <span className="truncate">
                        {metric === 'cost' ? `${formatTokens(row.totalTokens)} tokens` : isUnpriced(row) ? '' : formatCost(row.costUsd)}
                        {`${metric === 'cost' || !isUnpriced(row) ? ' · ' : ''}${formatCount(row.sessionCount)} ${zh ? '个会话' : 'sessions'}`}
                      </span>
                      <span className="shrink-0 text-[var(--text-faint)]">{formatShare(share(rowMetric(row, metric)))}</span>
                    </div>
                  </div>
                </div>
              </button>
            )
          })}
          {restRows.length > 0 && (
            <div className="usage-source-other">
              <span className="inline-flex items-center gap-2">
                <span className={SWATCH} style={{ backgroundColor: OTHER_COLOR }} />
                <span>{zh ? `其他 ${restRows.length} 个来源` : `${restRows.length} other sources`}</span>
              </span>
              <span>
                {metric === 'cost' ? formatCost(restValue) : formatTokens(restValue)}
                {' · '}
                {formatShare(share(restValue))}
              </span>
            </div>
          )}
        </div>
      </div>
    </section>
  )
}

const TokenCompositionCard = memo(function TokenCompositionCard({ totals, lang }: { totals: TokenTotals | undefined; lang: string }) {
  const zh = lang === 'zh'
  const isDark = useDocumentDark()
  const [hoverPart, setHoverPart] = useState<string | null>(null)
  const parts = TOKEN_PARTS.map(part => ({
    key: part.key,
    label: zh ? part.labelZh : part.labelEn,
    color: isDark ? part.dark : part.light,
    value: totals ? part.value(totals) : 0,
  }))
  const total = parts.reduce((sum, part) => sum + part.value, 0)
  const reasoning = totals?.reasoningTokens ?? 0

  return (
    <section className="usage-card" aria-label={zh ? 'Token 构成' : 'Token breakdown'}>
      <div className="usage-card-head">
        <div className="usage-card-title-group">
          <h3 className="usage-card-title">{zh ? 'Token 构成' : 'Token breakdown'}</h3>
          <span className="usage-card-pill">{formatTokens(total)}</span>
        </div>
        <span className="usage-card-meta">
          {zh ? '缓存命中率' : 'Cache hit rate'}{' '}
          <strong className="font-semibold text-[var(--text)]">
            {formatPercent((totals?.cachedInputTokens ?? 0) / (totals?.inputTokens || 1))}
          </strong>
        </span>
      </div>

      <div className="usage-card-body">
        <div className="usage-stacked-bar" aria-hidden="true">
          {parts.map(part => part.value > 0 && (
            <i
              key={part.key}
              className="usage-stacked-seg"
              style={{
                flexGrow: part.value,
                flexBasis: 0,
                backgroundColor: part.color,
                opacity: hoverPart != null && hoverPart !== part.key ? 0.28 : 1,
              }}
            />
          ))}
        </div>

        <dl className="usage-token-grid">
          {parts.map(part => (
            <div
              key={part.key}
              className="usage-token-tile"
              onMouseEnter={() => setHoverPart(part.key)}
              onMouseLeave={() => setHoverPart(null)}
            >
              <dt className="usage-token-tile-head">
                <span className="usage-token-tile-label">
                  <span className={SWATCH} style={{ backgroundColor: part.color }} />
                  <span className="truncate">{part.label}</span>
                </span>
                <span className="usage-token-tile-share">{formatShare(total > 0 ? part.value / total : 0)}</span>
              </dt>
              <dd className="usage-token-tile-value">{formatTokens(part.value)}</dd>
            </div>
          ))}
        </dl>

        {reasoning > 0 && (
          <div className="usage-token-reasoning">
            <span>{zh ? '其中推理 Token（计入输出）' : 'Includes reasoning tokens (in output)'}</span>
            <strong className="font-medium text-[var(--text)]">{formatTokens(reasoning)}</strong>
          </div>
        )}
      </div>
    </section>
  )
})

function EmptyRows({ children, action }: { children: ReactNode; action?: ReactNode }) {
  return (
    <div className="usage-empty-rows">
      <div>{children}</div>
      {action}
    </div>
  )
}

function SortIcon({ active, dir }: { active: boolean; dir: SortDir }) {
  if (!active) return <ArrowUpDown size={11} className="opacity-45" aria-hidden="true" />
  return dir === 'desc'
    ? <ArrowDown size={11} aria-hidden="true" />
    : <ArrowUp size={11} aria-hidden="true" />
}

function GroupTable({
  rows,
  lang,
  type,
  metric,
  sortKey,
  sortDir,
  onSort,
  activeFilterValue,
  onSelectRow,
  providerColorById,
  emptyAction,
}: {
  rows: UsageSourceRow[]
  lang: string
  type: 'provider' | 'model'
  metric: UsageMetric
  sortKey: GroupSortKey
  sortDir: SortDir
  onSort: (key: GroupSortKey) => void
  activeFilterValue: string
  onSelectRow: (value: string) => void
  providerColorById?: ReadonlyMap<string, string>
  emptyAction?: ReactNode
}) {
  const zh = lang === 'zh'
  if (rows.length === 0) {
    return (
      <EmptyRows action={emptyAction}>
        {zh ? '这个范围内暂无用量，试试更长的时间范围或刷新 CLI 用量。' : 'No usage in this range. Try a longer range or refresh CLI usage.'}
      </EmptyRows>
    )
  }

  const total = rows.reduce((sum, row) => sum + rowMetric(row, metric), 0)
  const peak = Math.max(0, ...rows.map(row => rowMetric(row, metric)))

  const sortHeader = (key: GroupSortKey, label: string, widthClass: string) => {
    const isActive = sortKey === key
    return (
      <th
        className={`${widthClass} text-right`}
        aria-sort={isActive ? (sortDir === 'desc' ? 'descending' : 'ascending') : 'none'}
      >
        <button
          type="button"
          className={`usage-th-sort ${isActive ? 'usage-th-sort--active' : ''}`}
          aria-label={zh ? `按${label}排序` : `Sort by ${label}`}
          onClick={() => onSort(key)}
          data-tauri-drag-region="false"
        >
          <span>{label}</span>
          <SortIcon active={isActive} dir={sortDir} />
        </button>
      </th>
    )
  }

  return (
    <div className="custom-scrollbar overflow-x-auto">
      <table className="usage-table table-fixed">
        <thead>
          <tr>
            <th className="w-11">#</th>
            <th>{type === 'model' ? (zh ? '模型' : 'Model') : (zh ? '来源' : 'Provider')}</th>
            {sortHeader('cost', zh ? '费用' : 'Cost', 'w-28')}
            <th className="w-16 text-right">{zh ? '占比' : 'Share'}</th>
            {sortHeader('tokens', 'Tokens', 'w-24')}
            {sortHeader('requests', zh ? '请求' : 'Req', 'w-20')}
            {sortHeader('sessions', zh ? '会话' : 'Sessions', 'w-20')}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, index) => {
            const value = rowMetric(row, metric)
            const filterKey = type === 'provider' ? (row.providerId ?? row.id) : (row.model || row.label)
            const active = activeFilterValue !== '' && activeFilterValue === filterKey
            const barColor = type === 'provider'
              ? (providerColorById?.get(row.providerId ?? row.id) ?? 'var(--accent)')
              : 'var(--accent)'
            return (
              <tr
                key={row.id}
                tabIndex={0}
                onClick={() => onSelectRow(filterKey)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault()
                    onSelectRow(filterKey)
                  }
                }}
                title={active ? (zh ? '点击取消筛选' : 'Click to clear filter') : (zh ? `点击按 ${row.label} 筛选` : `Click to filter by ${row.label}`)}
                className={`usage-row--clickable ${active ? 'usage-row--active' : ''}`}
                data-tauri-drag-region="false"
              >
                <td>
                  <span className={`usage-rank ${index < 3 ? 'usage-rank--top' : ''}`}>{index + 1}</span>
                </td>
                <td>
                  <div className="flex min-w-0 items-center gap-2">
                    {type === 'model' ? <ModelIcon model={row.model || row.label} size={15} /> : <SourceIcon row={row} size={15} />}
                    <span className={`min-w-0 truncate font-medium ${type === 'model' ? 'font-mono text-[12px]' : ''}`} title={row.label}>
                      {row.label}
                    </span>
                    {type === 'model' && row.providerName && (
                      <span className="shrink-0 rounded bg-[var(--theme-surface-muted)] px-1.5 py-0.5 text-[10.5px] leading-none text-[var(--text-muted)]">
                        {row.providerName}
                      </span>
                    )}
                  </div>
                  <div className={`mt-1.5 h-[3px] rounded-full ${TRACK}`} aria-hidden="true">
                    <div
                      className="h-full rounded-full opacity-80"
                      style={{
                        width: `${peak > 0 && value > 0 ? Math.max(1.5, (value / peak) * 100) : 0}%`,
                        backgroundColor: barColor,
                      }}
                    />
                  </div>
                </td>
                <td className="text-right tabular-nums">
                  {isUnpriced(row) ? <span className="text-[var(--text-faint)]">—</span> : formatCost(row.costUsd)}
                  {(row.unpricedRequests ?? 0) > 0 && (
                    <div className="text-[10.5px] leading-4 text-[var(--text-faint)]">{row.unpricedRequests} {zh ? '条未计价' : 'unpriced'}</div>
                  )}
                </td>
                <td className="text-right tabular-nums text-[var(--text-muted)]">{formatShare(total > 0 ? value / total : 0)}</td>
                <td className="text-right tabular-nums">{formatTokens(row.totalTokens)}</td>
                <td className="text-right tabular-nums text-[var(--text-muted)]">{formatCount(row.requestCount)}</td>
                <td className="text-right tabular-nums text-[var(--text-muted)]">{formatCount(row.sessionCount)}</td>
              </tr>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}

const LogsTable = memo(function LogsTable({ logs, lang, emptyAction }: { logs: UsageRecord[]; lang: string; emptyAction?: ReactNode }) {
  const zh = lang === 'zh'
  if (logs.length === 0) return <EmptyRows action={emptyAction}>{zh ? '暂无请求日志' : 'No request logs'}</EmptyRows>
  return (
    <div className="custom-scrollbar overflow-x-auto">
      <div className="usage-logs-table">
        <div className="usage-logs-head" aria-hidden="true">
          <span>{zh ? '时间' : 'Time'}</span>
          <span>{zh ? '模型与来源' : 'Model & Source'}</span>
          <span>{zh ? 'Token（输入 · 输出 · 缓存）' : 'Tokens (In · Out · Cache)'}</span>
          <span className="text-right">{zh ? '费用' : 'Cost'}</span>
          <span className="text-right">{zh ? '耗时' : 'Duration'}</span>
        </div>
        {logs.map(record => {
          const isCli = record.source === 'cli'
          const tone = record.status === 'success' ? 'var(--success)' : record.status === 'cancelled' ? 'var(--warning)' : 'var(--danger)'
          const status = isCli ? (zh ? '已记录' : 'Recorded') : statusLabel(record.status, lang)
          const meta = [
            sourceLabel(record.source, lang),
            record.providerName || record.providerId,
            record.operation,
            formatReasoningEffort(record.reasoningEffort),
          ].filter(Boolean).join(' · ')
          return (
            <div key={record.id} className="usage-logs-row">
              <div className="flex items-center gap-2 tabular-nums text-[var(--text-muted)]" title={status}>
                <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: tone }} aria-hidden="true" />
                <span className="sr-only">{status}</span>
                {formatTime(record.createdAt, lang)}
              </div>
              <div className="min-w-0">
                <div className="flex min-w-0 items-center gap-2">
                  <ModelIcon model={record.model} size={14} />
                  <span className="min-w-0 truncate font-mono font-medium" title={record.model}>{record.model}</span>
                  {!isCli && record.status !== 'success' && (
                    <span className={`kv-tag shrink-0 ${record.status === 'cancelled' ? 'warn' : 'danger'}`}>{status}</span>
                  )}
                  {record.usageSource === 'missing' && <span className="kv-tag warn shrink-0">{zh ? 'Usage 缺失' : 'Usage missing'}</span>}
                </div>
                <div className="mt-0.5 truncate text-[11px] text-[var(--text-muted)]" title={meta}>{meta}</div>
              </div>
              <div className="grid grid-cols-[66px_58px_90px] items-center gap-x-1.5 text-[11px] tabular-nums text-[var(--text-muted)]">
                <span className="inline-flex items-center gap-1" title={zh ? '输入 Token' : 'Input tokens'}>
                  <ArrowDown aria-hidden="true" size={11} strokeWidth={1.8} className="shrink-0 text-[var(--text-faint)]" />
                  <span className="truncate text-[var(--text)]">{formatOptionalTokens(record.inputTokens)}</span>
                </span>
                <span className="inline-flex items-center gap-1" title={zh ? '输出 Token' : 'Output tokens'}>
                  <ArrowUp aria-hidden="true" size={11} strokeWidth={1.8} className="shrink-0 text-[var(--text-faint)]" />
                  <span className="truncate text-[var(--text)]">
                    {record.source === 'knowledge_base' ? '--' : formatOptionalTokens(record.outputTokens)}
                  </span>
                </span>
                <span
                  className="inline-flex items-center gap-1"
                  title={`${zh ? '缓存读取 Token' : 'Cache read tokens'}${(record.cacheCreationInputTokens ?? 0) > 0 ? ` · ${zh ? '写入' : 'write'} ${formatTokens(record.cacheCreationInputTokens)}` : ''}`}
                >
                  <Database aria-hidden="true" size={10} strokeWidth={1.7} className="shrink-0 text-[var(--text-faint)]" />
                  <span className="truncate">
                    {formatOptionalTokens(record.cachedInputTokens)}
                    {(record.cacheCreationInputTokens ?? 0) > 0 && (
                      <span className="text-[var(--text-faint)]">+{formatTokens(record.cacheCreationInputTokens)}</span>
                    )}
                  </span>
                </span>
              </div>
              <div className="text-right font-medium tabular-nums">
                {record.costUsd == null ? <span className="font-normal text-[var(--text-faint)]">—</span> : formatCost(record.costUsd)}
              </div>
              <div className="text-right tabular-nums text-[var(--text-muted)]" title={zh ? '总耗时 / 首字耗时' : 'Total / time to first token'}>
                <div>{formatDuration(isCli ? null : record.durationMs)}</div>
                {(record.firstTokenMs ?? 0) > 0 && (
                  <div className="text-[10px] leading-4 text-[var(--text-faint)]">{zh ? '首字' : 'TTFT'} {formatDuration(record.firstTokenMs)}</div>
                )}
              </div>
            </div>
          )
        })}
      </div>
    </div>
  )
})

export function UsageStatsPanel({ lang, view, providers, providerIcons }: UsageStatsPanelProps) {
  const [range, setRange] = useState<UsageRange>('1d')
  const [viewMode, setViewMode] = useState<UsageView>(view === 'calls' ? 'logs' : 'models')
  const [source, setSource] = useState('all')
  const [status, setStatus] = useState('all')
  const [providerSearch, setProviderSearch] = useState('')
  const [modelSearch, setModelSearch] = useState('')
  const [debouncedProviderSearch, setDebouncedProviderSearch] = useState('')
  const [debouncedModelSearch, setDebouncedModelSearch] = useState('')
  const [filtersOpen, setFiltersOpen] = useState(view === 'calls')
  const [logPageIndex, setLogPageIndex] = useState(0)
  const query = useMemo(() => ({
    range,
    source,
    status,
    providerSearch: debouncedProviderSearch,
    modelSearch: debouncedModelSearch,
    limit: LOG_PAGE_SIZE,
    offset: logPageIndex * LOG_PAGE_SIZE,
  }), [debouncedModelSearch, debouncedProviderSearch, logPageIndex, range, source, status])
  const isDark = useDocumentDark()
  const [stats, setStats] = useState(() => usageStatsCache.peek(query))
  const [metric, setMetric] = useState<UsageMetric>('cost')
  const [chartMode, setChartMode] = useState<ChartMode>('bar')
  const [sortState, setSortState] = useState<{ key: GroupSortKey; dir: SortDir } | null>(null)
  const [syncing, setSyncing] = useState(false)
  const [scan, setScan] = useState<UsageScanReport | null>(() => usageStatsCache.lastScan)
  const [loading, setLoading] = useState(false)
  const [clearing, setClearing] = useState(false)
  const [error, setError] = useState('')
  const [hoverSource, setHoverSource] = useState<string | null>(null)

  const statsGeneration = useRef(0)
  const statsRequest = useRef<Promise<UsageStatsResponse> | null>(null)
  const loadStats = useCallback(async (fresh = false) => {
    const generation = ++statsGeneration.current
    setLoading(true)
    setError('')
    try {
      const request = usageStatsCache.load(query, fresh)
      statsRequest.current = request
      const data = await request
      if (generation === statsGeneration.current) setStats(data)
    } catch (err) {
      if (generation === statsGeneration.current) setError(err instanceof Error ? err.message : String(err))
    } finally {
      if (generation === statsGeneration.current) setLoading(false)
    }
  }, [query])

  useEffect(() => {
    const nextProviderSearch = providerSearch.trim()
    const nextModelSearch = modelSearch.trim()
    if (nextProviderSearch === debouncedProviderSearch && nextModelSearch === debouncedModelSearch) return
    const timer = window.setTimeout(() => {
      setLogPageIndex(0)
      setDebouncedProviderSearch(nextProviderSearch)
      setDebouncedModelSearch(nextModelSearch)
    }, SEARCH_DEBOUNCE_MS)
    return () => window.clearTimeout(timer)
  }, [debouncedModelSearch, debouncedProviderSearch, modelSearch, providerSearch])

  useEffect(() => {
    void loadStats()
    return () => { statsGeneration.current += 1 }
  }, [loadStats])

  const loadStatsRef = useRef(loadStats)
  useEffect(() => { loadStatsRef.current = loadStats }, [loadStats])
  const syncStats = useCallback(async (force: boolean, isCurrent: () => boolean = () => true) => {
    setSyncing(true)
    setError('')
    try {
      const result = await usageStatsCache.sync(force)
      if (!isCurrent()) return
      setScan(result)
      const pending = statsRequest.current
      const displayed = await pending?.catch(() => null)
      if (isCurrent() && pending === statsRequest.current && (
        !displayed || displayed.revision < result.revision || !isCurrentUsageStats(displayed)
      )) {
        await loadStatsRef.current(true)
      }
    } catch (err) {
      if (isCurrent()) setError(err instanceof Error ? err.message : String(err))
    } finally {
      if (isCurrent()) setSyncing(false)
    }
  }, [])
  useEffect(() => {
    if (view !== 'app') { setSyncing(false); return }
    let active = true
    void syncStats(false, () => active)
    return () => { active = false }
  }, [syncStats, view])

  const clearStats = useCallback(async () => {
    const ok = await confirmDialog({
      message: lang === 'zh' ? '清空统计账本？CLI 原生历史和 JSONL 备份会保留，已清空的历史不会再次自动导入。' : 'Clear the usage ledger? Native CLI history and JSONL backups are kept. Cleared history will not be imported again.',
      confirmLabel: lang === 'zh' ? '清空' : 'Clear',
      danger: true,
    })
    if (!ok) return
    setClearing(true)
    setError('')
    try {
      await api.usageClear()
      usageStatsCache.clear()
      setScan(null)
      await loadStatsRef.current(true)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setClearing(false)
    }
  }, [lang])

  const summary = stats?.summary
  const totalLogs = stats?.totalLogs ?? 0
  const pageCount = Math.max(1, Math.ceil(totalLogs / LOG_PAGE_SIZE))
  const canGoPrev = logPageIndex > 0 && !loading
  const canGoNext = logPageIndex + 1 < pageCount && !loading
  const zh = lang === 'zh'
  const busy = loading || syncing
  const hourly = range === 'today' || range === '1d'
  const rangeOptions: { id: UsageRange; label: string }[] = [
    { id: 'today', label: zh ? '当天' : 'Today' },
    { id: '1d', label: zh ? '近 24 小时' : '24h' },
    { id: '7d', label: zh ? '近 7 日' : '7d' },
    { id: '30d', label: zh ? '近 30 日' : '30d' },
    { id: '90d', label: zh ? '近 90 日' : '90d' },
    { id: 'all', label: zh ? '全部' : 'All time' },
  ]
  useEffect(() => {
    if (logPageIndex > 0 && (totalLogs === 0 || logPageIndex >= pageCount)) {
      setLogPageIndex(Math.max(0, pageCount - 1))
    }
  }, [logPageIndex, pageCount, totalLogs])

  const updateRange = useCallback((next: UsageRange) => {
    setLogPageIndex(0)
    setRange(next)
  }, [])

  const updateMetric = useCallback((next: UsageMetric) => {
    setMetric(next)
    setSortState(null)
  }, [])

  const updateSource = useCallback((next: string) => {
    setLogPageIndex(0)
    setSource(next)
  }, [])

  const updateStatus = useCallback((next: string) => {
    setLogPageIndex(0)
    setStatus(next)
  }, [])

  const activeProvider = providerSearch.trim()
  const activeModel = modelSearch.trim()
  const toggleProviderFilter = useCallback((id: string) => {
    setProviderSearch(previous => (previous.trim() === id ? '' : id))
    setFiltersOpen(true)
  }, [])

  const toggleModelFilter = useCallback((model: string) => {
    setModelSearch(previous => (previous.trim() === model ? '' : model))
    setFiltersOpen(true)
  }, [])

  const resetFilters = useCallback(() => {
    setLogPageIndex(0)
    setSource('all')
    setStatus('all')
    setProviderSearch('')
    setModelSearch('')
    setDebouncedProviderSearch('')
    setDebouncedModelSearch('')
  }, [])

  const activeFilters = [source !== 'all', status !== 'all', activeProvider !== '', activeModel !== ''].filter(Boolean).length

  const effectiveSortKey: GroupSortKey = sortState?.key ?? metric
  const effectiveSortDir: SortDir = sortState?.dir ?? 'desc'
  const handleGroupSort = useCallback((key: GroupSortKey) => {
    setSortState(prev => {
      const currentKey = prev?.key ?? metric
      const currentDir = prev?.dir ?? 'desc'
      if (currentKey === key) return { key, dir: currentDir === 'desc' ? 'asc' : 'desc' }
      return { key, dir: 'desc' }
    })
  }, [metric])

  const providerRows = useMemo<UsageSourceRow[]>(() => {
    const providersById = new Map(providers.map(provider => [provider.id, provider]))
    return sortByMetric(stats?.providerStats, metric).map(row => {
      const id = row.providerId ?? row.id
      return { ...row, provider: providersById.get(id), iconKey: providerIcons?.[id] }
    })
  }, [metric, providers, providerIcons, stats?.providerStats])

  const providerColorById = useMemo(() => {
    const map = new Map<string, string>()
    providerRows.slice(0, SOURCE_ROW_LIMIT).forEach((row, index) => {
      map.set(row.providerId ?? row.id, shareColor(index, isDark))
    })
    return map
  }, [isDark, providerRows])

  const sortedProviderRows = useMemo(
    () => sortGroupRows(providerRows, effectiveSortKey, effectiveSortDir),
    [effectiveSortDir, effectiveSortKey, providerRows],
  )
  const sortedModelRows = useMemo(
    () => sortGroupRows(stats?.modelStats ?? [], effectiveSortKey, effectiveSortDir),
    [effectiveSortDir, effectiveSortKey, stats?.modelStats],
  )

  const trend = stats?.trend ?? []
  const chartSources = useMemo(
    () => providerRows.slice(0, SOURCE_ROW_LIMIT).map((row, index) => ({ id: row.providerId ?? row.id, label: row.label, color: shareColor(index, isDark) })),
    [isDark, providerRows],
  )
  const otherSources = providerRows.length - chartSources.length
  const allUnpriced = Boolean(summary?.totalRequests) && summary?.unpricedRequests === summary?.totalRequests

  const activeChips: { key: string; label: string; value: string; onClear: () => void }[] = []
  if (source !== 'all') {
    activeChips.push({ key: 'source', label: zh ? '来源' : 'Source', value: sourceLabel(source, lang), onClear: () => updateSource('all') })
  }
  if (status !== 'all') {
    activeChips.push({ key: 'status', label: zh ? '状态' : 'Status', value: statusLabel(status, lang), onClear: () => updateStatus('all') })
  }
  if (activeProvider) {
    const matched = providerRows.find(row => (row.providerId ?? row.id) === activeProvider)
    activeChips.push({
      key: 'provider',
      label: 'Provider',
      value: matched?.label || activeProvider,
      onClear: () => { setProviderSearch(''); setDebouncedProviderSearch(''); setLogPageIndex(0) },
    })
  }
  if (activeModel) {
    activeChips.push({
      key: 'model',
      label: zh ? '模型' : 'Model',
      value: activeModel,
      onClear: () => { setModelSearch(''); setDebouncedModelSearch(''); setLogPageIndex(0) },
    })
  }

  const toolbar = (
    <div className="usage-toolbar-stack">
      <div className="usage-toolbar">
        <div className="usage-range-bar" role="group" aria-label={zh ? '时间范围' : 'Time range'} data-tauri-drag-region="false">
          <Clock size={13} className="usage-range-icon" aria-hidden="true" />
          {rangeOptions.map(option => (
            <button
              key={option.id}
              type="button"
              aria-pressed={range === option.id}
              className={`usage-range-btn${range === option.id ? ' active' : ''}`}
              onClick={() => updateRange(option.id)}
              data-tauri-drag-region="false"
            >
              {option.label}
            </button>
          ))}
        </div>
        <div className="usage-toolbar-right">
          {view === 'app' && (
            <>
              <Seg
                value={metric}
                onChange={updateMetric}
                options={[{ id: 'cost', label: zh ? '费用' : 'Cost' }, { id: 'tokens', label: 'Tokens' }]}
                ariaLabel={zh ? '统计口径' : 'Metric'}
              />
              <span className="usage-toolbar-divider" aria-hidden="true" />
            </>
          )}
          <Button
            size="sm"
            variant={filtersOpen ? 'default' : 'ghost'}
            aria-pressed={filtersOpen}
            aria-expanded={filtersOpen}
            onClick={() => setFiltersOpen(open => !open)}
            data-tauri-drag-region="false"
          >
            <SlidersHorizontal size={13} aria-hidden="true" />
            <span>{zh ? '筛选' : 'Filters'}</span>
            {activeFilters > 0 && (
              <span className="usage-filter-count" aria-hidden="true">{activeFilters}</span>
            )}
          </Button>
          <IconButton variant="ghost" label={zh ? '刷新' : 'Refresh'} onClick={() => void syncStats(true)} disabled={busy} data-tauri-drag-region="false">
            <RefreshCw size={14} className={busy ? 'animate-spin' : ''} />
          </IconButton>
          <IconButton variant="danger" label={zh ? '清空' : 'Clear'} onClick={() => void clearStats()} disabled={clearing || busy} data-tauri-drag-region="false">
            <Trash2 size={14} />
          </IconButton>
        </div>
      </div>

      {filtersOpen && (
        <div className="usage-filter-panel">
          <Select
            className="w-36"
            value={source}
            onChange={updateSource}
            ariaLabel={zh ? '来源' : 'Source'}
            options={SOURCE_OPTIONS.map(value => ({ value, label: sourceLabel(value, lang) }))}
          />
          <Select
            className="w-32"
            value={status}
            onChange={updateStatus}
            ariaLabel={zh ? '状态' : 'Status'}
            options={STATUS_OPTIONS.map(value => ({ value, label: statusLabel(value, lang) }))}
          />
          <SearchInput
            className="min-w-[140px] flex-1"
            value={providerSearch}
            onChange={setProviderSearch}
            placeholder={zh ? '搜索 Provider' : 'Search provider'}
            clearLabel={zh ? '清除 Provider 筛选' : 'Clear provider filter'}
          />
          <SearchInput
            className="min-w-[140px] flex-1"
            value={modelSearch}
            onChange={setModelSearch}
            placeholder={zh ? '搜索模型' : 'Search model'}
            clearLabel={zh ? '清除模型筛选' : 'Clear model filter'}
          />
          {activeFilters > 0 && (
            <Button size="sm" variant="ghost" onClick={resetFilters} data-tauri-drag-region="false">
              <RotateCcw size={12} aria-hidden="true" />
              {zh ? '重置' : 'Reset'}
            </Button>
          )}
        </div>
      )}

      {!filtersOpen && activeChips.length > 0 && (
        <div className="usage-active-chips" role="region" aria-label={zh ? '已启用的筛选条件' : 'Active filters'}>
          {activeChips.map(chip => (
            <button
              key={chip.key}
              type="button"
              className="usage-filter-chip"
              onClick={chip.onClear}
              data-tauri-drag-region="false"
            >
              <span className="usage-filter-chip-label">{chip.label}:</span>
              <span className="usage-filter-chip-value">{chip.value}</span>
              <span className="usage-filter-chip-x" aria-hidden="true"><X size={11} /></span>
            </button>
          ))}
          <Button size="sm" variant="ghost" onClick={resetFilters} data-tauri-drag-region="false">
            {zh ? '清除筛选' : 'Clear filters'}
          </Button>
        </div>
      )}
    </div>
  )

  const overview = (
    <div className={`flex flex-col gap-3.5 ${busy ? 'usage-busy' : ''}`}>
      <KpiStrip
        stats={stats}
        summary={summary}
        metric={metric}
        lang={lang}
        allUnpriced={allUnpriced}
        loading={loading}
      />

      <section className="usage-card usage-trend-card" role="group" aria-label={zh ? '用量趋势' : 'Usage trend'}>
        <div className="usage-trend-head">
          <div className="usage-card-title-group">
            <h3 className="usage-card-title">
              {metric === 'cost' ? (zh ? '费用趋势' : 'Cost over time') : (zh ? 'Token 趋势' : 'Tokens over time')}
            </h3>
            <span className="usage-trend-subtitle">
              {metric === 'cost' ? (zh ? '按来源堆叠' : 'By source') : (zh ? '按类型堆叠' : 'By type')}
              {' · '}{hourly ? (zh ? '每小时' : 'Hourly') : (zh ? '每天' : 'Daily')}
            </span>
          </div>
          <div className="usage-trend-head-right">
            {stats && summary && summary.totalRequests > 0 && (
              <span className="usage-card-meta">
                {formatCount(summary.sessionCount)} {zh ? '个会话' : 'sessions'}
                {' · '}
                {metric === 'cost' ? `${formatTokens(summary.totalTokens)} tokens` : (allUnpriced ? '—' : formatCost(summary.totalCostUsd))}
              </span>
            )}
            <div className="usage-chart-mode-toggle" role="group" aria-label={zh ? '图表样式' : 'Chart style'} data-tauri-drag-region="false">
              <button
                type="button"
                aria-pressed={chartMode === 'bar'}
                className={`usage-chart-mode-btn${chartMode === 'bar' ? ' active' : ''}`}
                onClick={() => setChartMode('bar')}
                title={zh ? '柱状图' : 'Bar chart'}
                aria-label={zh ? '柱状图' : 'Bar chart'}
                data-tauri-drag-region="false"
              >
                <BarChart3 size={13} aria-hidden="true" />
              </button>
              <button
                type="button"
                aria-pressed={chartMode === 'area'}
                className={`usage-chart-mode-btn${chartMode === 'area' ? ' active' : ''}`}
                onClick={() => setChartMode('area')}
                title={zh ? '面积图' : 'Area chart'}
                aria-label={zh ? '面积图' : 'Area chart'}
                data-tauri-drag-region="false"
              >
                <Activity size={13} aria-hidden="true" />
              </button>
            </div>
          </div>
        </div>

        <TrendChart
          points={trend}
          lang={lang}
          metric={metric}
          chartMode={chartMode}
          sources={chartSources}
          otherLabel={otherSources > 0 ? (zh ? `其他 ${otherSources} 个来源` : `${otherSources} other sources`) : undefined}
          highlightId={hoverSource}
          onHoverSource={setHoverSource}
          onToggleSource={toggleProviderFilter}
          activeProvider={activeProvider}
          range={range}
          hasActiveFilters={activeFilters > 0}
          onChangeRange={updateRange}
          onResetFilters={resetFilters}
        />

        <TrendStats points={trend} metric={metric} lang={lang} hourly={hourly} summary={summary} />
      </section>

      <div className={`usage-bento-row ${providerRows.length === 0 ? 'usage-bento-row--single' : ''}`}>
        {providerRows.length > 0 && (
          <SourceShareCard
            rows={providerRows}
            metric={metric}
            lang={lang}
            activeId={activeProvider}
            hoverId={hoverSource}
            onToggle={toggleProviderFilter}
            onHover={setHoverSource}
          />
        )}
        <TokenCompositionCard totals={summary} lang={lang} />
      </div>
    </div>
  )

  const emptyAction = activeFilters > 0 ? (
    <Button size="sm" onClick={resetFilters} data-tauri-drag-region="false">
      {zh ? '清除筛选' : 'Clear filters'}
    </Button>
  ) : range !== 'all' ? (
    <Button
      size="sm"
      onClick={() => updateRange(range === 'today' || range === '1d' ? '7d' : 'all')}
      data-tauri-drag-region="false"
    >
      {range === 'today' || range === '1d' ? (zh ? '查看近 7 日' : 'View last 7 days') : (zh ? '查看全部范围' : 'View all time')}
    </Button>
  ) : undefined

  const breakdownCount = viewMode === 'logs'
    ? totalLogs
    : viewMode === 'providers'
      ? sortedProviderRows.length
      : sortedModelRows.length

  const breakdown = (
    <section className="usage-card" aria-label={zh ? '用量明细' : 'Usage breakdown'}>
      <div className="usage-card-head">
        <div className="usage-card-title-group">
          <h3 className="usage-card-title">{zh ? '明细' : 'Breakdown'}</h3>
          {stats && <span className="usage-card-pill">{formatCount(breakdownCount)}</span>}
        </div>
        <Seg
          value={viewMode}
          onChange={setViewMode}
          ariaLabel={zh ? '明细维度' : 'Breakdown view'}
          options={[
            { id: 'models', label: zh ? '模型' : 'Models' },
            { id: 'providers', label: 'Provider' },
            { id: 'logs', label: zh ? '请求日志' : 'Logs' },
          ]}
        />
      </div>

      <div className={`usage-table-surface ${busy ? 'usage-busy' : ''}`}>
        {viewMode === 'logs' && <LogsTable logs={stats?.logs ?? []} lang={lang} emptyAction={emptyAction} />}
        {viewMode === 'providers' && (
          <GroupTable
            rows={sortedProviderRows}
            lang={lang}
            type="provider"
            metric={metric}
            sortKey={effectiveSortKey}
            sortDir={effectiveSortDir}
            onSort={handleGroupSort}
            activeFilterValue={activeProvider}
            onSelectRow={toggleProviderFilter}
            providerColorById={providerColorById}
            emptyAction={emptyAction}
          />
        )}
        {viewMode === 'models' && (
          <GroupTable
            rows={sortedModelRows}
            lang={lang}
            type="model"
            metric={metric}
            sortKey={effectiveSortKey}
            sortDir={effectiveSortDir}
            onSort={handleGroupSort}
            activeFilterValue={activeModel}
            onSelectRow={toggleModelFilter}
            emptyAction={emptyAction}
          />
        )}
      </div>

      {stats && viewMode === 'logs' && totalLogs > 0 && (
        <div className="usage-pagination">
          <span className="tabular-nums">
            {zh
              ? `显示 ${pageRangeLabel(logPageIndex, LOG_PAGE_SIZE, totalLogs)} 条`
              : `Showing ${pageRangeLabel(logPageIndex, LOG_PAGE_SIZE, totalLogs)}`}
          </span>
          <div className="flex items-center gap-1">
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setLogPageIndex(page => Math.max(0, page - 1))}
              disabled={!canGoPrev}
              data-tauri-drag-region="false"
            >
              <ChevronLeft size={12} />
              {zh ? '上一页' : 'Prev'}
            </Button>
            <span className="min-w-12 text-center tabular-nums">
              {logPageIndex + 1} / {pageCount}
            </span>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setLogPageIndex(page => Math.min(pageCount - 1, page + 1))}
              disabled={!canGoNext}
              data-tauri-drag-region="false"
            >
              {zh ? '下一页' : 'Next'}
              <ChevronRight size={12} />
            </Button>
          </div>
        </div>
      )}
    </section>
  )

  const notes = (
    <footer className="usage-notes">
      <Info size={13} className="mt-[3px] shrink-0 text-[var(--text-faint)]" aria-hidden="true" />
      <div className="min-w-0 flex-1 space-y-1">
        <p className="m-0">
          <span>{zh ? '费用按 LiteLLM API 价格估算，或由 CLI 上报；' : 'Cost is estimated from LiteLLM API prices or reported by the CLI. '}</span>
          <span>{zh ? '不代表订阅账单或实际扣费。' : 'Not a subscription bill or actual charge.'}</span>
        </p>
        {(summary?.unpricedRequests ?? 0) > 0 && (
          <p className="m-0 text-[var(--text)]" role="status">
            {zh
              ? `${summary?.unpricedRequests} 条记录未计价；Token 已计入，费用合计不包含这些记录。`
              : `${summary?.unpricedRequests} records are unpriced. Tokens are included; their cost is not.`}
          </p>
        )}
        <details>
          <summary className="w-fit cursor-pointer select-none font-medium text-[var(--text-muted)] hover:text-[var(--text)]">
            {syncing ? (zh ? '正在同步 CLI 用量…' : 'Syncing CLI usage…') : (zh ? 'CLI 用量来源' : 'CLI usage sources')}
          </summary>
          {scan?.sources && scan.sources.length > 0 && (
            <div className="usage-notes-sources" role="status">
              {scan.sources.map(item => (
                <div key={item.id} className="usage-source-chip">
                  <span className="font-medium text-[var(--text)]">{item.label}</span>
                  <span>
                    {item.id === 'cursor'
                      ? (zh ? 'Cursor 账户账单' : 'Cursor account billing history')
                      : `${item.files} ${zh ? '个历史文件' : 'history files'}`}
                    {item.skipped > 0 ? ` · ${item.skipped} ${zh ? '行无法读取' : 'unreadable lines'}` : ''}
                  </span>
                  {item.errors.map(message => <span key={message} className="break-all text-[var(--danger)]">{message}</span>)}
                </div>
              ))}
            </div>
          )}
          <p className="mb-0 mt-1.5">
            {zh
              ? '刷新会同步本机历史，包括 Antigravity CLI、桌面端和 T3 托管会话。配置 CURSOR_API_KEY 后也会同步该账户的用量。'
              : 'Refresh syncs local history, including Antigravity CLI, desktop, and T3-managed sessions. Set CURSOR_API_KEY to include usage from that account.'}
          </p>
        </details>
      </div>
    </footer>
  )

  return (
    <div className="usage-stats-page" aria-busy={busy}>
      {error && <ErrorNotice message={error} />}
      {toolbar}
      {view === 'app' && overview}
      {breakdown}
      {view === 'app' && notes}
    </div>
  )
}
