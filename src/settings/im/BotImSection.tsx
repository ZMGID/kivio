import { useMemo, useState } from 'react'
import { Pencil, Plus, Settings2 } from 'lucide-react'
import { api } from '../../api/tauri'
import {
  IM_PLATFORMS,
  getImPlatformMeta,
  type ImChannelSummary,
  type ImPlatform,
} from '../../api/imContracts'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { Toggle } from '../public/controls'
import { ImChannelModal } from './ImChannelModal'
import { ImPlatformBadge, ImPlatformGlyph } from './ImPlatformIcon'
import {
  imErrorMessage,
  statusBadgeInfo,
  useImBotsList,
  useImSnapshot,
  usePendingImPairings,
} from './imStore'
import './im.css'

/**
 * Inline IM channels section inside `BotSettingsPanel.tsx` (1 Bot <-> N IM Channels).
 * Shares the exact same `imStore` state with `Settings -> 消息渠道` (`#chat/settings?tab=im`).
 */
export function BotImSection({ botId, lang }: { botId: string; lang: Lang }) {
  const zh = lang === 'zh'
  const routingLabels = {
    smart: zh ? '智能路由' : 'Smart',
    home_chat: zh ? '主对话' : 'Home',
    per_external_thread: zh ? '独立子话题' : 'Per-thread',
  }
  const { snapshot, loading } = useImSnapshot()
  const { bots } = useImBotsList()
  const { pairings } = usePendingImPairings(snapshot.pairings)

  const [modalOpen, setModalOpen] = useState(false)
  const [editing, setEditing] = useState<ImChannelSummary | null>(null)
  const [defaultPlatform, setDefaultPlatform] = useState<ImPlatform>('feishu')
  const [busyId, setBusyId] = useState<string | null>(null)

  const channels = useMemo(
    () => snapshot.channels.filter((c) => c.botId === botId),
    [snapshot.channels, botId],
  )

  const pendingPairingsCount = pairings.filter((p) => channels.some((ch) => ch.id === p.channelId)).length

  const openImSettings = () => {
    window.location.hash = '#chat/settings?tab=im'
  }

  const openAddPlatform = (platform: ImPlatform) => {
    setEditing(null)
    setDefaultPlatform(platform)
    setModalOpen(true)
  }

  const handleToggle = async (ch: ImChannelSummary, enabled: boolean) => {
    setBusyId(ch.id)
    try {
      await api.imUpdateChannel(ch.id, { enabled })
    } catch (err) {
      notifyError(imErrorMessage(err, zh))
    } finally {
      setBusyId(null)
    }
  }

  return (
    <section>
      <div className="mb-1.5 flex min-h-[24px] items-center justify-between gap-2 px-0.5">
        <div className="flex min-w-0 items-center gap-1.5">
          <span className="text-[11.5px] font-medium tracking-[0.01em] text-[var(--text-muted)]">
            {zh ? '外部消息渠道' : 'External IM Channels'}
          </span>
          {channels.length > 0 && (
            <span className="inline-flex shrink-0 items-center rounded-full bg-[color-mix(in_srgb,var(--text)_6%,transparent)] px-1.5 py-0.5 text-[10.5px] font-medium leading-none tabular-nums text-[var(--text-muted)]">
              {zh ? `${channels.length} 个` : `${channels.length}`}
            </span>
          )}
          {pendingPairingsCount > 0 && (
            <Button size="sm" variant="ghost" onClick={openImSettings}>
              <span className="kv-im-warning-pill">
                {zh ? `${pendingPairingsCount} 待配对` : `${pendingPairingsCount} pending`}
              </span>
            </Button>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          <Button size="sm" variant="ghost" onClick={() => openAddPlatform('feishu')}>
            <Plus size={12} />
            <span>{zh ? '添加' : 'Add'}</span>
          </Button>
          <Button
            size="sm"
            variant="ghost"
            onClick={openImSettings}
          >
            <Settings2 size={12} />
            <span>{zh ? '管理' : 'Manage'}</span>
          </Button>
        </div>
      </div>

      {channels.length === 0 && loading ? (
        <div className="kv-im-bot-list px-3 py-3">
          <p role="status" className="text-[11.5px] text-[var(--text-muted)]">
            {zh ? '正在加载消息渠道…' : 'Loading IM channels…'}
          </p>
        </div>
      ) : channels.length === 0 ? (
        <div className="kv-im-bot-list space-y-2.5 p-3">
          <p className="text-[11.5px] leading-relaxed text-[var(--text-muted)]">
            {zh
              ? '此 Bot 支持接入 13 大平台，可同时连接多个渠道。'
              : 'All 13 platforms can connect to this Bot simultaneously.'}
          </p>
          <div className="kv-im-mini-add-row">
            {IM_PLATFORMS.map((p) => (
              <button
                key={p.id}
                type="button"
                className="kv-im-mini-add-chip"
                data-im-platform={p.id}
                onClick={() => openAddPlatform(p.id)}
              >
                <ImPlatformGlyph platform={p.id} size={15} />
                <span>+ {zh ? p.shortTag : p.enShortTag ?? p.enName.split(' ')[0]}</span>
              </button>
            ))}
          </div>
        </div>
      ) : (
        <div className="kv-im-bot-list divide-y divide-[var(--theme-surface-border)]/70">
          {channels.map((ch) => {
            const meta = getImPlatformMeta(ch.platform)
            const badge = statusBadgeInfo(ch.health.status, zh)
            return (
              <div
                key={ch.id}
                className="kv-im-bot-list-row"
              >
                <div className="flex min-w-0 flex-1 items-center gap-2">
                  <ImPlatformBadge platform={ch.platform} size="sm" />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate font-medium text-[var(--text)]">
                        {ch.displayName}
                      </span>
                      <span className="shrink-0 text-[10.5px] text-[var(--text-muted)]">
                        {zh ? meta.shortTag : meta.enName}
                      </span>
                    </div>
                    {ch.health.status === 'error' && ch.health.lastError && (
                      <p className="m-0 mt-0.5 truncate text-[11px] text-danger" title={ch.health.lastError}>
                        {ch.health.lastError}
                      </p>
                    )}
                    <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-[var(--text-muted)]">
                      <span className={`inline-flex items-center gap-1 ${badge.textClass}`}>
                        <span className={`kv-im-status-dot ${badge.dotClass}`} />
                        <span>{badge.label}</span>
                      </span>
                      <span>· {routingLabels[ch.sessionRouting]}</span>
                    </div>
                  </div>
                </div>
                <div className="flex shrink-0 items-center gap-1.5">
                  {ch.health.status === 'error' && (
                    <Button size="sm" variant="ghost" onClick={openImSettings}>
                      {zh ? '去设置修复' : 'Fix in Settings'}
                    </Button>
                  )}
                  <IconButton
                    size="xs"
                    variant="ghost"
                    label={zh ? '编辑渠道' : 'Edit channel'}
                    onClick={() => {
                      setEditing(ch)
                      setDefaultPlatform(ch.platform)
                      setModalOpen(true)
                    }}
                  >
                    <Pencil size={12} />
                  </IconButton>
                  <Toggle
                    ariaLabel={zh ? `启停 ${ch.displayName}` : `Toggle ${ch.displayName}`}
                    checked={ch.enabled}
                    disabled={busyId === ch.id}
                    onChange={(next) => void handleToggle(ch, next)}
                  />
                </div>
              </div>
            )
          })}
        </div>
      )}

      <ImChannelModal
        open={modalOpen}
        lang={lang}
        bots={bots}
        editing={editing}
        defaultBotId={botId}
        defaultPlatform={defaultPlatform}
        onClose={() => setModalOpen(false)}
      />
    </section>
  )
}
