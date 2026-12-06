import type { Lang } from '../../components/i18n'
import { getMomoGeometry } from '../bots/botAvatarUtils'

function RealMomoGlyph({
  mascotId,
  toneClass,
  className = '',
}: {
  mascotId: string
  toneClass: string
  className?: string
}) {
  const { bodyD, eyes } = getMomoGeometry(mascotId)
  return (
    <svg viewBox="16 16 208 208" className={`kv-rh-momo-glyph ${toneClass} ${className}`} aria-hidden="true">
      <path d={bodyD} className="kv-rh-momo-body" />
      <g className="kv-rh-momo-eye">
        {eyes.map((d, idx) => (
          <path key={idx} d={d} />
        ))}
      </g>
    </svg>
  )
}

const MOMO_CREW_STAGE_ITEMS: ReadonlyArray<{
  id: string
  tone: string
  slotClass: string
}> = [
  { id: 'bunny', tone: 'kv-rh-tone-violet', slotClass: 'kv-rh-crew-slot--1' },
  { id: 'bolt', tone: 'kv-rh-tone-amber', slotClass: 'kv-rh-crew-slot--2' },
  { id: 'seahorse', tone: 'kv-rh-tone-ink', slotClass: 'kv-rh-crew-slot--3' },
  { id: 'sprout', tone: 'kv-rh-tone-teal', slotClass: 'kv-rh-crew-slot--4' },
  { id: 'dolphin', tone: 'kv-rh-tone-cobalt', slotClass: 'kv-rh-crew-slot--5' },
  { id: 'fox', tone: 'kv-rh-tone-orange', slotClass: 'kv-rh-crew-slot--6' },
  { id: 'sunbird', tone: 'kv-rh-tone-gold', slotClass: 'kv-rh-crew-slot--7' },
  { id: 'onigiri', tone: 'kv-rh-tone-rose', slotClass: 'kv-rh-crew-slot--8' },
  { id: 'drop', tone: 'kv-rh-tone-slate', slotClass: 'kv-rh-crew-slot--9' },
  { id: 'horns', tone: 'kv-rh-tone-cocoa', slotClass: 'kv-rh-crew-slot--10' },
]

/**
 * 排版 A（第 1 页 · Bots）：底部真实墨团头像错落堆叠 + 顶部实时工作与私信交接双浮卡。
 */
export function BotsPileVisual({ lang = 'zh' }: { lang?: Lang }) {
  const zh = lang === 'zh'
  return (
    <div className="kv-rh-bots-stage" aria-hidden="true">
      <div className="kv-rh-bots-hud">
        <div className="kv-rh-bot-live-card kv-rh-bot-live-card--primary">
          <div className="kv-rh-bot-live-head">
            <span className="kv-rh-bot-avatar-badge">
              <RealMomoGlyph mascotId="fox" toneClass="kv-rh-tone-orange" />
            </span>
            <div className="min-w-0 flex-1">
              <div className="kv-rh-bot-live-title-row">
                <span className="kv-rh-bot-live-name">{zh ? '研发巡检专员' : 'Repo Sentinel'}</span>
                <span className="kv-rh-bot-live-status">
                  <span className="kv-rh-bot-live-dot" />
                  {zh ? '工作中' : 'Working'}
                </span>
              </div>
              <div className="kv-rh-bot-live-sub">
                {zh ? '正在巡检 PR #91 · 自动跟进 3 项待办' : 'Checking PR #91 · 3 items tracked'}
              </div>
            </div>
          </div>
          <div className="kv-rh-bot-chip-row">
            <span className="kv-rh-bot-chip">SOUL.md</span>
            <span className="kv-rh-bot-chip">MEMORY.md</span>
            <span className="kv-rh-bot-chip kv-rh-bot-chip--accent">
              {zh ? '事项看板闭环' : 'Item Board'}
            </span>
          </div>
        </div>

        <div className="kv-rh-bot-live-card kv-rh-bot-live-card--handoff">
          <div className="kv-rh-handoff-avatars">
            <span className="kv-rh-bot-avatar-mini">
              <RealMomoGlyph mascotId="crown" toneClass="kv-rh-tone-gold" />
            </span>
            <span className="kv-rh-handoff-arrow">→</span>
            <span className="kv-rh-bot-avatar-mini">
              <RealMomoGlyph mascotId="owl" toneClass="kv-rh-tone-violet" />
            </span>
          </div>
          <div className="min-w-0 flex-1">
            <div className="kv-rh-handoff-label">
              {zh ? '员工私信交接 · @文档助手' : 'Bot Handoff · @Docs'}
            </div>
            <div className="kv-rh-handoff-text">
              {zh ? '架构校验通过，请同步更新发版摘要' : 'Checks passed, please sync release notes'}
            </div>
          </div>
        </div>
      </div>

      <div className="kv-rh-crew-pile">
        {MOMO_CREW_STAGE_ITEMS.map((item) => (
          <div key={item.id} className={`kv-rh-crew-slot ${item.slotClass}`}>
            <RealMomoGlyph mascotId={item.id} toneClass={item.tone} />
          </div>
        ))}
      </div>
    </div>
  )
}

/**
 * 排版 B（第 2 页 · 自动化工作流）：顶部节点能力标签带 + 底部居中宽幅全景画布窗（完整呈现横向节点连线）。
 */
export function AutomationStageVisual({ lang = 'zh' }: { lang?: Lang }) {
  const zh = lang === 'zh'
  return (
    <div className="kv-rh-auto-stage" aria-hidden="true">
      <div className="kv-rh-auto-topbar">
        <div className="kv-rh-auto-badge-main">
          <span className="kv-rh-auto-pulse" />
          <span>{zh ? 'Bot + 多节点自由编排' : 'Bots + Multi-Node Flows'}</span>
        </div>
        <div className="kv-rh-auto-tags">
          <span>{zh ? '数字员工' : 'Bots'}</span>
          <span>Agent</span>
          <span>{zh ? '条件分支' : 'Branching'}</span>
          <span>HTTP / CLI</span>
        </div>
      </div>

      <div className="kv-rh-auto-panorama-frame">
        <img
          src="/release-highlights/real-automation-flow.png"
          alt={zh ? 'Kivio 自动化节点编排画布' : 'Kivio automation workflow canvas'}
          className="kv-rh-window-shot"
          draggable={false}
        />
      </div>
    </div>
  )
}

/**
 * 排版 C（第 3 页 · 工作区板）：左侧大字号数字锚点 + 右侧斜切无边框看板窗口 + 底部胶囊。
 */
export function RealWindowStageVisual({
  lang,
  statKicker,
  statNumber,
  statCaption,
  screenshotSrc,
  altText,
  pillText,
}: {
  lang: Lang
  statKicker: { zh: string; en: string }
  statNumber: string
  statCaption: { zh: string; en: string }
  screenshotSrc: string
  altText: string
  pillText: { zh: string; en: string }
}) {
  const zh = lang === 'zh'
  return (
    <div className="kv-rh-app-stage">
      <div className="kv-rh-stat-callout">
        <span className="kv-rh-stat-kicker">{zh ? statKicker.zh : statKicker.en}</span>
        <span className="kv-rh-stat-number tabular-nums">{statNumber}</span>
        <span className="kv-rh-stat-caption">{zh ? statCaption.zh : statCaption.en}</span>
      </div>

      <div className="kv-rh-window-perspective">
        <img
          src={screenshotSrc}
          alt={altText}
          className="kv-rh-window-shot"
          draggable={false}
        />
      </div>

      <div className="kv-rh-floating-pill">
        <span className="kv-rh-floating-pill-dot" />
        <span className="truncate">{zh ? pillText.zh : pillText.en}</span>
      </div>
    </div>
  )
}

/**
 * 排版 D（第 4 页 · 官方插件库 & 全局秒搜）：左出血插件市场底窗 + 右下前景叠层真实 ⌘K 搜索弹窗 + 右上角标。
 */
export function EcosystemDualStageVisual({ lang = 'zh' }: { lang?: Lang }) {
  const zh = lang === 'zh'
  return (
    <div className="kv-rh-eco-stage" aria-hidden="true">
      <div className="kv-rh-eco-corner-pill">
        <span className="kv-rh-eco-corner-num tabular-nums">24</span>
        <span>{zh ? '款官方插件即装即用' : 'Official Plugins'}</span>
      </div>

      {/* 后景左出血：真实无边框插件市场 */}
      <div className="kv-rh-eco-back-window">
        <img
          src="/release-highlights/real-plugin-market.png"
          alt={zh ? 'Kivio 插件市场' : 'Kivio plugin marketplace'}
          className="kv-rh-window-shot"
          draggable={false}
        />
      </div>

      {/* 前景右下叠层：真实全局多词搜索弹窗 */}
      <div className="kv-rh-eco-front-search">
        <img
          src="/release-highlights/real-search-dialog.png"
          alt={zh ? 'Kivio 全局多词搜索' : 'Kivio multi-word search'}
          className="kv-rh-window-shot"
          draggable={false}
        />
      </div>
    </div>
  )
}
