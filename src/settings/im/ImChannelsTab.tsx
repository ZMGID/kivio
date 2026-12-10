import { useEffect, useMemo, useState } from 'react'
import {
  Check,
  ChevronDown,
  Loader2,
  QrCode,
  MessageSquareMore,
  Pencil,
  Plus,
  RefreshCw,
  ShieldAlert,
  Sparkles,
  Terminal,
  Trash2,
  X,
} from 'lucide-react'
import { api } from '../../api/tauri'
import {
  IM_PLATFORMS,
  getImPlatformMeta,
  isImSegmentationEnabled,
  isImStreamingEnabled,
  type ImChannelSummary,
  type ImPairingRequest,
  type ImPlatform,
} from '../../api/imContracts'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { SearchInput, Select, Toggle } from '../public/controls'
import { ImChannelModal } from './ImChannelModal'
import { ImPlatformBadge } from './ImPlatformIcon'
import {
  imErrorMessage,
  needsWechatRescan,
  publishImSnapshot,
  refreshImSnapshot,
  statusBadgeInfo,
  useImBotsList,
  useImSnapshot,
  usePendingImPairings,
} from './imStore'
import './im.css'

type CenterTab = 'all' | 'online' | 'pairings'

const SLASH_COMMANDS = [
  ['/new', '开启新话题', 'Start a new topic'],
  ['/stop', '停止当前回复', 'Stop the current reply'],
  ['/approve', '批准本次操作', 'Approve this action'],
  ['/always', '始终允许此操作', 'Always allow this action'],
  ['/deny', '拒绝本次操作', 'Deny this action'],
  ['/status', '查看当前状态', 'Show current status'],
  ['/help', '查看指令帮助', 'Show command help'],
] as const

function formatRelativeTime(unixSecs: number | null | undefined, zh: boolean): string | null {
  if (!unixSecs) return null
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSecs)
  if (diff < 60) return zh ? '刚刚活跃' : 'Just now'
  if (diff < 3600) {
    const mins = Math.floor(diff / 60)
    return zh ? `${mins} 分钟前活跃` : `${mins}m ago`
  }
  if (diff < 86400) {
    const hrs = Math.floor(diff / 3600)
    return zh ? `${hrs} 小时前活跃` : `${hrs}h ago`
  }
  const days = Math.floor(diff / 86400)
  return zh ? `${days} 天前活跃` : `${days}d ago`
}

export function ImChannelsTab({ lang }: { lang: Lang }) {
  const zh = lang === 'zh'
  const routingLabels = {
    smart: zh ? '智能路由' : 'Smart',
    home_chat: zh ? '主对话' : 'Home Chat',
    per_external_thread: zh ? '独立子话题' : 'Per-Thread',
  }
  const { snapshot, loading } = useImSnapshot()
  const { bots, loading: botsLoading, refreshBots } = useImBotsList()
  const { pairings, now } = usePendingImPairings(snapshot.pairings)
  const addChannelHint = botsLoading
    ? (zh ? '正在加载 Bot…' : 'Loading Bots…')
    : (zh ? '请先在「Bots」中创建一个数字员工' : 'Create a Bot in the sidebar first')

  const [tab, setTab] = useState<CenterTab>('all')
  const [query, setQuery] = useState('')
  const [platformFilter, setPlatformFilter] = useState<string>('all')
  const [modalOpen, setModalOpen] = useState(false)
  const [editing, setEditing] = useState<ImChannelSummary | null>(null)
  const [initialPlatform, setInitialPlatform] = useState<ImPlatform>('feishu')
  const [busyIds, setBusyIds] = useState(() => new Set<string>())
  const [refreshing, setRefreshing] = useState(false)

  useEffect(() => {
    void refreshImSnapshot().catch(() => {})
  }, [])

  const connectedCount = useMemo(
    () => snapshot.channels.filter((c) => c.health.status === 'connected').length,
    [snapshot.channels],
  )

  const visibleChannels = useMemo(() => {
    const q = query.trim().toLowerCase()
    return snapshot.channels.filter((ch) => {
      if (tab === 'online' && ch.health.status !== 'connected') return false
      if (platformFilter !== 'all' && ch.platform !== platformFilter) return false
      if (!q) return true
      const meta = getImPlatformMeta(ch.platform)
      const haystack = `${ch.displayName} ${meta.zhName} ${meta.enName} ${ch.botName ?? ''} ${ch.health.botUsername ?? ''}`.toLowerCase()
      return haystack.includes(q)
    })
  }, [snapshot.channels, tab, platformFilter, query])

  const openCreateModal = (platform: ImPlatform = 'feishu') => {
    setEditing(null)
    setInitialPlatform(platform)
    setModalOpen(true)
  }

  const openEditModal = (channel: ImChannelSummary) => {
    setEditing(channel)
    setInitialPlatform(channel.platform)
    setModalOpen(true)
  }

  const handleRefresh = async () => {
    if (refreshing) return
    setRefreshing(true)
    try {
      await Promise.all([refreshImSnapshot(), refreshBots()])
    } catch (err) {
      notifyError(imErrorMessage(err, zh))
    } finally {
      setRefreshing(false)
    }
  }

  const runMutation = async (id: string, mutate: () => Promise<unknown>) => {
    if (busyIds.has(id)) return
    setBusyIds((current) => new Set(current).add(id))
    try {
      await mutate()
    } catch (err) {
      notifyError(imErrorMessage(err, zh))
    } finally {
      setBusyIds((current) => {
        const next = new Set(current)
        next.delete(id)
        return next
      })
    }
  }

  const handleRebindBot = (ch: ImChannelSummary, nextBotId: string) => {
    if (!nextBotId || nextBotId === ch.botId) return
    void runMutation(ch.id, () => api.imUpdateChannel(ch.id, { botId: nextBotId }))
  }

  const handleReconnect = (ch: ImChannelSummary) =>
    runMutation(ch.id, () => api.imReconnectChannel(ch.id).then(publishImSnapshot))

  const handleDelete = async (ch: ImChannelSummary) => {
    const ok = await confirmDialog({
      title: zh ? `删除消息渠道「${ch.displayName}」？` : `Delete "${ch.displayName}"?`,
      message: zh
        ? '删除后将断开长连接并清除本机保存的渠道凭据，Bot 本身及已有聊天记录不受影响。'
        : 'Disconnects the channel and deletes local channel credentials. Bot history is preserved.',
      confirmLabel: zh ? '确认删除' : 'Delete',
      cancelLabel: zh ? '取消' : 'Cancel',
      danger: true,
    })
    if (ok) await runMutation(ch.id, () => api.imDeleteChannel(ch.id))
  }

  const handlePairing = (req: ImPairingRequest, approve: boolean) => {
    if (req.expiresAt * 1000 <= Date.now()) return
    const respond = approve ? api.imApprovePairing : api.imRejectPairing
    return runMutation(req.code, () => respond(req.code).then(publishImSnapshot))
  }

  const botOptions = bots.map((b) => ({
    value: b.id,
    label: b.name,
  }))

  const renderPairingPanel = () => {
    if (pairings.length === 0) {
      if (loading) return null
      if (tab !== 'pairings') return null
      return (
        <section className="kv-im-empty-card">
          <ShieldAlert size={22} className="mb-2.5 text-[var(--text-muted)]" />
          <h3 className="m-0 text-[14px] font-semibold text-[var(--text)]">
            {zh ? '当前没有待审批的配对请求' : 'No pending pairing requests'}
          </h3>
          <p className="m-0 mt-1.5 max-w-[440px] text-[12.5px] leading-relaxed text-[var(--text-muted)]">
            {zh
              ? '开启「陌生人 6 位配对码保护」后，未在白名单的发送者首次给 Bot 发消息时会在此出现，核对配对码后一键批准即可。'
              : 'When pairing protection is enabled, unknown senders appear here for one-click allowlisting.'}
          </p>
        </section>
      )
    }
    return (
      <section className="kv-im-pairing-panel space-y-2.5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-[13px] font-semibold text-[var(--text)]">
            <ShieldAlert size={15} className="text-warning" />
            <span>
              {zh
                ? `待审批陌生人配对（${pairings.length}）`
                : `Pending Pairing Requests (${pairings.length})`}
            </span>
          </div>
          <span className="text-[11.5px] text-[var(--text-muted)]">
            {zh ? '核对对方发来的 6 位配对码后批准' : 'Verify the 6-digit code before approving'}
          </span>
        </div>
        <div className="divide-y divide-[var(--theme-surface-border)]/70">
          {pairings.map((req) => {
            const meta = getImPlatformMeta(req.platform)
            const channel = snapshot.channels.find((c) => c.id === req.channelId)
            const minutesLeft = Math.ceil((req.expiresAt - now) / 60)
            return (
              <div
                key={req.code}
                className="flex flex-wrap items-center justify-between gap-3 py-2.5 text-[12.5px]"
              >
                <div className="flex min-w-0 flex-1 items-center gap-2.5">
                  <ImPlatformBadge platform={req.platform} size="sm" />
                  <div className="min-w-0 flex-1 space-y-0.5">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="kv-im-pairing-code">{req.code}</span>
                      <span className="font-medium text-[var(--text)]">
                        {req.senderName || req.senderId}
                      </span>
                      <span className="text-[11.5px] text-[var(--text-muted)]">
                        · {zh ? meta.zhName : meta.enName}
                        {channel ? ` (${channel.displayName})` : ''}
                      </span>
                      <span className="text-[11.5px] tabular-nums text-warning">
                        {zh ? `剩余 ${minutesLeft} 分钟` : `${minutesLeft} min left`}
                      </span>
                    </div>
                    {req.sampleText && (
                      <p className="m-0 truncate text-[11.5px] text-[var(--text-muted)]">
                        “{req.sampleText}”
                      </p>
                    )}
                  </div>
                </div>
                <div className="flex items-center gap-1.5">
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={busyIds.has(req.code)}
                    onClick={() => void handlePairing(req, true)}
                  >
                    <Check size={12.5} />
                    <span>{zh ? '批准加入白名单' : 'Approve'}</span>
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busyIds.has(req.code)}
                    onClick={() => void handlePairing(req, false)}
                  >
                    <X size={12.5} />
                    <span>{zh ? '拒绝' : 'Reject'}</span>
                  </Button>
                </div>
              </div>
            )
          })}
        </div>
      </section>
    )
  }

  return (
    <div className="kv-im-tab-root">
      {/* Top Action & Filter Bar */}
      <div className="kv-im-toolbar-row">
        <div
          className="kv-im-segments"
          role="tablist"
          aria-label={zh ? '消息渠道筛选' : 'IM channel views'}
        >
          {([
            ['all', zh ? '全部渠道' : 'All', snapshot.channels.length],
            ['online', zh ? '在线' : 'Online', connectedCount],
            ['pairings', zh ? '待配对' : 'Pairings', pairings.length],
          ] as const).map(([id, label, count]) => (
            <button
              key={id}
              type="button"
              role="tab"
              className="kv-im-segment"
              aria-selected={tab === id}
              onClick={() => setTab(id)}
            >
              <span>{label}</span>
              <span className={`kv-im-segment-count ${id === 'pairings' && count > 0 ? 'kv-im-warning-pill' : 'text-[var(--text-muted)]'}`}>
                {count}
              </span>
            </button>
          ))}
        </div>

        <div className="flex items-center gap-2">
          <IconButton
            size="sm"
            variant="ghost"
            label={zh ? '刷新状态' : 'Refresh'}
            onClick={() => void handleRefresh()}
          >
            <RefreshCw size={14} className={refreshing ? 'animate-spin' : ''} />
          </IconButton>
          <Button
            size="sm"
            variant="primary"
            disabled={bots.length === 0}
            title={bots.length === 0 ? addChannelHint : undefined}
            onClick={() => openCreateModal('feishu')}
          >
            <Plus size={13.5} strokeWidth={1.8} />
            <span>{zh ? '添加消息渠道' : 'Add Channel'}</span>
          </Button>
        </div>
      </div>

      <details className="kv-im-command-reference group px-3.5 py-2.5 text-[12px]">
        <summary className="flex cursor-pointer list-none items-center gap-2 font-medium text-[var(--text)]">
          <Terminal size={13.5} className="shrink-0 text-[var(--accent)]" aria-hidden="true" />
          <span className="flex-1">{zh ? 'IM 快捷指令参考' : 'IM Slash Commands'}</span>
          <span className="text-[11px] font-normal text-[var(--text-muted)]">
            {zh ? '7 条指令' : '7 commands'}
          </span>
          <ChevronDown size={14} className="shrink-0 text-[var(--text-muted)] group-open:rotate-180" aria-hidden="true" />
        </summary>
        <dl className="mb-0 mt-2.5 grid gap-x-4 gap-y-2 border-t border-[var(--theme-surface-border)]/80 pt-2.5 sm:grid-cols-2">
          {SLASH_COMMANDS.map(([command, zhDescription, enDescription]) => (
            <div key={command} className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <dt><code className="kv-im-cmd-keycap">{command}</code></dt>
              <dd className="m-0 text-[11.5px] text-[var(--text-muted)]">{zh ? zhDescription : enDescription}</dd>
            </div>
          ))}
        </dl>
      </details>

      {(tab === 'all' || tab === 'pairings') && renderPairingPanel()}
      {tab === 'online' && pairings.length > 0 && (
        <div className="kv-im-pairing-panel flex flex-wrap items-center justify-between gap-2">
          <span className="inline-flex items-center gap-2 text-[12px] font-medium text-warning">
            <ShieldAlert size={14} className="shrink-0" />
            {zh ? `${pairings.length} 个配对请求待审批` : `${pairings.length} pending pairing requests`}
          </span>
          <Button size="sm" variant="ghost" onClick={() => setTab('pairings')}>
            {zh ? '查看待配对' : 'View pairings'}
          </Button>
        </div>
      )}

      {(loading || (tab !== 'pairings' && botsLoading)) && snapshot.channels.length === 0 ? (
        <section role="status" className="kv-im-empty-card text-[12px] text-[var(--text-muted)]">
          <Loader2 size={18} className="mb-2 animate-spin" aria-hidden="true" />
          {zh ? '正在加载消息渠道…' : 'Loading IM channels…'}
        </section>
      ) : tab === 'pairings' ? null : snapshot.channels.length === 0 ? (
        <section className="kv-im-empty-card">
          <div className="kv-im-empty-medallion" aria-hidden="true">
            <MessageSquareMore size={22} />
          </div>
          <h3 className="m-0 text-[15.5px] font-semibold tracking-tight text-[var(--text)]">
            {zh ? '把你的 Kivio Bot 接入常用聊天软件' : 'Connect your Kivio Bots to IM'}
          </h3>
          <p className="m-0 mt-1.5 max-w-[520px] text-[12.5px] leading-relaxed text-[var(--text-muted)]">
            {bots.length === 0
              ? zh
                ? '先在左侧「Bots」中创建一个数字员工，即可从 13 大平台中选择要接入的渠道。'
                : 'Create a Bot in the sidebar to connect channels from any of the 13 platforms.'
              : zh
                ? '13 大平台均无需公网 IP。同一个 Bot 可接入多个渠道。'
                : 'All 13 platforms work without a public IP. A Bot can connect to multiple channels.'}
          </p>

          <div className="kv-im-quick-grid">
            {IM_PLATFORMS.map((p) => (
              <button
                key={p.id}
                type="button"
                className="kv-im-quick-card"
                data-im-platform={p.id}
                disabled={bots.length === 0}
                onClick={() => openCreateModal(p.id)}
              >
                <ImPlatformBadge platform={p.id} size="lg" />
                <div className="space-y-1">
                  <div className="text-[12.5px] font-semibold text-[var(--text)]">
                    {zh ? p.zhName : p.enName}
                  </div>
                  <div className="kv-im-quick-tag">
                    {p.supportsQrOnboarding
                      ? zh
                        ? '扫码一键接入'
                        : 'QR Setup'
                      : p.supportsStreaming
                        ? zh
                          ? '原生流式回复'
                          : 'Streaming'
                        : zh ? p.zhSummary : p.enSummary}
                  </div>
                </div>
              </button>
            ))}
          </div>
        </section>
      ) : (
        <>
          {/* Search & Platform Filter */}
          {snapshot.channels.length > 0 && (
            <div className="flex flex-wrap items-center gap-2">
              <div className="min-w-[200px] flex-1">
                <SearchInput
                  value={query}
                  onChange={setQuery}
                  clearLabel={zh ? '清空搜索' : 'Clear search'}
                  placeholder={zh ? '搜索渠道名称、Bot 或平台…' : 'Search channels, Bots, or platforms…'}
                />
              </div>
              <div className="w-36">
                <Select
                  ariaLabel={zh ? '按平台筛选' : 'Filter by platform'}
                  value={platformFilter}
                  onChange={setPlatformFilter}
                  options={[
                    { value: 'all', label: zh ? '全部平台' : 'All Platforms' },
                    ...IM_PLATFORMS.map((p) => ({
                      value: p.id,
                      label: zh ? p.zhName : p.enName,
                    })),
                  ]}
                />
              </div>
            </div>
          )}

          {visibleChannels.length === 0 ? (
            <section className="kv-im-empty-card">
              <Sparkles size={20} className="mb-2 text-[var(--text-muted)]" />
              <h3 className="m-0 text-[14px] font-semibold text-[var(--text)]">
                {tab === 'online'
                  ? zh
                    ? '当前没有在线的消息渠道'
                    : 'No online channels right now'
                  : zh
                    ? '没有匹配的消息渠道'
                    : 'No matching channels'}
              </h3>
              <p className="m-0 mt-1 text-[12px] text-[var(--text-muted)]">
                {tab === 'online'
                  ? zh
                    ? '开启渠道开关或检查网络与凭据后，在线渠道会立即显示在这里。'
                    : 'Enable a channel or check credentials to bring it online.'
                  : zh
                    ? '试试清空搜索关键词或切换平台筛选条件。'
                    : 'Try clearing the search query or switching filters.'}
              </p>
            </section>
          ) : (
            <div className="kv-im-grid">
              {visibleChannels.map((ch) => {
                const meta = getImPlatformMeta(ch.platform)
                const { qqMarkdown, segmentedReply, realtimeSegmenting, t2iMode = 'auto' } = ch.platformOptions
                const streamingEnabled = isImStreamingEnabled(meta, ch.streamReply, qqMarkdown)
                const showSegmentation = isImSegmentationEnabled(ch.platform, segmentedReply)
                  && (!streamingEnabled || ch.platform === 'qq')
                const realtimeBubbles = realtimeSegmenting !== false && t2iMode !== 'always'
                const plainText = ch.platform === 'wechat' || ch.platform === 'onebot' || ch.platform === 'imessage'
                  || (ch.platform === 'qq' && qqMarkdown === false)
                const showT2i = t2iMode === 'always' || (t2iMode === 'auto' && plainText)
                const badge = statusBadgeInfo(ch.health.status, zh)
                const busy = busyIds.has(ch.id)
                const rescan = needsWechatRescan(ch)
                const activeHint = formatRelativeTime(ch.health.lastMessageAt, zh)
                const statusBadgeTone = ch.health.status === 'connected'
                  ? 'kv-im-status-badge--connected'
                  : ch.health.status === 'error'
                    ? 'kv-im-status-badge--error'
                    : ch.health.status === 'connecting' || ch.health.status === 'reconnecting'
                      ? 'kv-im-status-badge--warning'
                      : ''
                return (
                  <article
                    key={ch.id}
                    data-im-platform={ch.platform}
                    className={`kv-im-card ${!ch.enabled ? 'kv-im-card--disabled' : ''}`}
                  >
                    <div className="kv-im-card-body">
                      <div className="flex items-start justify-between gap-3">
                        <div className="flex min-w-0 flex-1 items-center gap-3">
                          <ImPlatformBadge platform={ch.platform} size="md" />
                          <div className="min-w-0 flex-1">
                            <h3 className="m-0 truncate text-[13.5px] font-semibold tracking-tight text-[var(--text)]">
                              {ch.displayName}
                            </h3>
                            <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11.5px]">
                              <span className={`kv-im-status-badge ${statusBadgeTone} ${badge.textClass}`}>
                                <span
                                  className={`kv-im-status-dot ${badge.dotClass} ${
                                    ch.health.status === 'connected' ? 'kv-im-status-dot--live' : ''
                                  }`}
                                />
                                <span>{badge.label}</span>
                              </span>
                              <span className="text-[var(--text-muted)]">
                                {zh ? meta.zhName : meta.enName}
                              </span>
                              {ch.health.botUsername && (
                                <span className="truncate font-mono text-[11px] text-[var(--text-muted)]">
                                  · {ch.health.botUsername}
                                </span>
                              )}
                            </div>
                          </div>
                        </div>
                        <Toggle
                          ariaLabel={zh ? `启停 ${ch.displayName}` : `Toggle ${ch.displayName}`}
                          checked={ch.enabled}
                          disabled={busy}
                          onChange={(enabled) => void runMutation(ch.id, () => api.imUpdateChannel(ch.id, { enabled }))}
                        />
                      </div>

                      <div className="kv-im-bot-row">
                        <span className="shrink-0 whitespace-nowrap text-[11.5px] font-medium text-[var(--text-muted)]">
                          {zh ? '归属 Bot' : 'Bot'}
                        </span>
                        <div className="min-w-0 max-w-44 flex-1">
                          <Select
                            ariaLabel={zh ? '切换归属 Bot' : 'Rebind Bot'}
                            value={ch.botId}
                            disabled={busy || botOptions.length === 0}
                            onChange={(nextId) => void handleRebindBot(ch, nextId)}
                            options={
                              botOptions.some((o) => o.value === ch.botId)
                                ? botOptions
                                : [
                                    { value: ch.botId, label: ch.botName || ch.botId },
                                    ...botOptions,
                                  ]
                            }
                          />
                        </div>
                      </div>

                      <div className="flex flex-wrap gap-1.5">
                        <span className="kv-im-pill">{routingLabels[ch.sessionRouting]}</span>
                        <span className="kv-im-pill">
                          {zh
                            ? `白名单 ${ch.allowedSenders.length} 人`
                            : `${ch.allowedSenders.length} allowed`}
                        </span>
                        {streamingEnabled && (
                          <span className="kv-im-pill kv-im-pill--accent">
                            {zh ? '流式回复' : 'Streaming'}
                          </span>
                        )}
                        {showSegmentation && (
                          <span className="kv-im-pill">
                            {realtimeBubbles ? (zh ? '实时分段' : 'Live Bubbles') : (zh ? '拟人分段' : 'Segmented')}
                          </span>
                        )}
                        {showT2i && (
                          <span className="kv-im-pill">{zh ? '文转图' : 'Text-to-Image'}</span>
                        )}
                        {ch.proactivePush && meta.supportsProactivePush && (
                          <span className="kv-im-pill">{zh ? '主动推送' : 'Proactive'}</span>
                        )}
                      </div>

                      {(ch.health.lastError || rescan) && (
                        <div className="kv-im-error-bar flex-wrap items-center">
                          <span title={ch.health.lastError ?? undefined} className="line-clamp-2 min-w-24 flex-1 break-words">
                            {ch.health.lastError || (zh ? '请重新扫码登录微信' : 'Scan again to sign in to WeChat')}
                          </span>
                          <div className="ml-auto flex shrink-0 flex-wrap items-center gap-1">
                            {ch.enabled && (
                              <Button size="sm" variant="ghost" disabled={busy} onClick={() => void handleReconnect(ch)}>
                                {zh ? '重试' : 'Retry'}
                              </Button>
                            )}
                            {rescan && (
                              <Button size="sm" disabled={busy} onClick={() => openEditModal(ch)}>
                                <QrCode size={13} />
                                {zh ? '重新扫码' : 'Scan again'}
                              </Button>
                            )}
                          </div>
                        </div>
                      )}
                    </div>

                    <div className="kv-im-card-foot">
                      <span className="truncate text-[11px] text-[var(--text-muted)]">
                        {activeHint ?? (zh ? '等待首条消息' : 'Awaiting first message')}
                      </span>
                      <div className="flex items-center gap-1">
                        {ch.enabled && (
                          <IconButton
                            size="xs"
                            variant="ghost"
                            label={zh ? '重新连接' : 'Reconnect'}
                            disabled={busy}
                            onClick={() => void handleReconnect(ch)}
                          >
                            <RefreshCw size={13} className={busy ? 'animate-spin' : ''} />
                          </IconButton>
                        )}
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => openEditModal(ch)}
                        >
                          <Pencil size={12} />
                          <span>{zh ? '配置' : 'Configure'}</span>
                        </Button>
                        <IconButton
                          size="xs"
                          variant="danger"
                          label={zh ? '删除渠道' : 'Delete channel'}
                          disabled={busy}
                          onClick={() => void handleDelete(ch)}
                        >
                          <Trash2 size={13} />
                        </IconButton>
                      </div>
                    </div>
                  </article>
                )
              })}

              {bots.length > 0 && tab === 'all' && !query.trim() && platformFilter === 'all' && (
                <button
                  type="button"
                  className="kv-im-add-dashed"
                  onClick={() => openCreateModal('feishu')}
                >
                  <Plus size={18} strokeWidth={1.75} />
                  <span>{zh ? '接入新消息渠道' : 'Connect Another Channel'}</span>
                </button>
              )}
            </div>
          )}
        </>
      )}

      <ImChannelModal
        open={modalOpen}
        lang={lang}
        bots={bots}
        editing={editing}
        defaultPlatform={initialPlatform}
        onClose={() => setModalOpen(false)}
      />
    </div>
  )
}
