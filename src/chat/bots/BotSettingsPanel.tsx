import { useEffect, useMemo, useRef, useState } from 'react'
import { ArrowLeft, Check, Copy, FolderOpen, Library, Pause, Plug, Save, Sparkles, Trash2 } from 'lucide-react'
import { api } from '../../api/tauri'
import type { TidyUpFrequency } from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { Select, Toggle } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { copyToClipboard } from '../../utils/clipboard'
import { kbListLibraries, onKbIndex, type KnowledgeLibrary } from '../knowledgeBase'
import { BotAvatarEditor } from './BotAvatar'
import { BotRuntimeFields } from './BotRuntimeFields'
import { SmoothCollapse } from './SmoothCollapse'
import { confirmAndDeleteBot, botErrorMessage, botUsingLook, findBotById, refreshBotsSnapshot, saveBotRuntime, useBotsSnapshot, usePendingBotRuntime } from './botsStore'

export function BotSettingsPanel({
  botId,
  active,
  lang,
  onBack,
  onBotUpdated,
  onBotDeleted,
}: {
  botId: string
  active: boolean
  lang: Lang
  onBack?: () => void
  onBotUpdated?: (botId: string) => void
  onBotDeleted?: (botId: string) => void
}) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])

  const pendingRuntime = usePendingBotRuntime(botId)
  const [nameDraft, setNameDraft] = useState(bot?.name ?? '')
  const [savingName, setSavingName] = useState(false)
  const [copiedPath, setCopiedPath] = useState(false)
  const [runningTidyNow, setRunningTidyNow] = useState(false)
  const [libraries, setLibraries] = useState<KnowledgeLibrary[]>([])

  useEffect(() => {
    if (!active) return
    void refreshBotsSnapshot()
    let cancelled = false
    const load = () => {
      void kbListLibraries()
        .then((items) => {
          if (!cancelled) setLibraries(items)
        })
        .catch(() => {})
    }
    load()
    let unlisten: (() => void) | undefined
    void onKbIndex(() => load()).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    }).catch(() => {})
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [active, botId])

  // 只有用户没在编辑名称时才跟随服务端同步草稿：快照刷新会重建 bot 对象，
  // 若无条件覆盖会把正在输入的名称重置掉。
  const nameDraftDirty = useRef(false)
  useEffect(() => {
    nameDraftDirty.current = false
  }, [botId])

  useEffect(() => {
    if (nameDraftDirty.current) return
    if (bot?.name) setNameDraft(bot.name)
  }, [botId, bot?.name])

  if (!bot) {
    return (
      <div className="p-4 text-[12.5px] text-[var(--text-muted)]">
        {zh ? '正在读取 Bot 配置…' : 'Loading bot settings…'}
      </div>
    )
  }

  const savePatch = async (patch: Parameters<typeof api.botsUpdate>[1]) => {
    try {
      await api.botsUpdate(bot.id, patch)
      await refreshBotsSnapshot()
      onBotUpdated?.(bot.id)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const handleSaveName = async () => {
    const trimmed = nameDraft.trim()
    if (!trimmed || trimmed === bot.name || savingName) return
    setSavingName(true)
    try {
      await api.botsUpdate(bot.id, { name: trimmed })
      await refreshBotsSnapshot()
      onBotUpdated?.(bot.id)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSavingName(false)
    }
  }

  const handleCopyPath = async () => {
    const ok = await copyToClipboard(bot.homePath)
    if (!ok) return
    setCopiedPath(true)
    window.setTimeout(() => setCopiedPath(false), 1800)
  }

  const handleRunTidyNow = async () => {
    if (runningTidyNow) return
    setRunningTidyNow(true)
    try {
      await api.botsRunTidyUpNow(bot.id)
      await refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setRunningTidyNow(false)
    }
  }

  const handleDelete = async () => {
    try {
      if (!await confirmAndDeleteBot(bot, zh)) return
      await refreshBotsSnapshot()
      onBotDeleted?.(bot.id)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  const nameChanged = Boolean(nameDraft.trim() && nameDraft.trim() !== bot.name)

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {onBack && (
        <div className="flex shrink-0 items-center gap-1.5 border-b border-[var(--theme-surface-border)]/70 px-2.5 py-2">
          <IconButton
            size="xs"
            variant="ghost"
            label={zh ? '返回主页' : 'Back to Home'}
            onClick={onBack}
          >
            <ArrowLeft size={14} strokeWidth={1.85} />
          </IconButton>
          <span className="text-[12.5px] font-semibold text-[var(--text)]">
            {zh ? 'Bot 设置' : 'Bot Settings'}
          </span>
        </div>
      )}
      <div className="custom-scrollbar min-h-0 flex-1 divide-y divide-[var(--theme-surface-border)] overflow-y-auto px-4 py-1 text-[12.5px]">
      {/* 1. 形象与无框直编名称（零外框） */}
      <section className="flex items-center gap-3.5 py-3.5">
        <BotAvatarEditor
          avatar={bot.avatar}
          color={bot.color}
          size={52}
          onChange={(nextAvatar, nextColor) => {
            const look = { avatar: nextAvatar, color: nextColor }
            const conflict = botUsingLook(bots, look, bot.id)
            if (conflict) {
              notifyError(zh ? `「${conflict.name}」正在使用这个头像，请换一个。` : `${conflict.name} already uses this avatar. Choose another.`)
              return
            }
            void savePatch(look)
          }}
        />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <input
              type="text"
              maxLength={64}
              value={nameDraft}
              onChange={(e) => {
                nameDraftDirty.current = true
                setNameDraft(e.target.value)
              }}
              placeholder={zh ? 'Bot 名称' : 'Bot name'}
              aria-label={zh ? 'Bot 名称' : 'Bot name'}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.nativeEvent.isComposing && nameChanged) {
                  e.preventDefault()
                  void handleSaveName()
                }
              }}
              className="kv-bot-name-bare-input !text-[16px] !leading-6"
            />
            {nameChanged && (
              <Button
                size="sm"
                variant="primary"
                disabled={savingName}
                onClick={() => void handleSaveName()}
              >
                <Save size={12} />
                <span>{zh ? '保存' : 'Save'}</span>
              </Button>
            )}
          </div>
          <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[11.5px] text-[var(--text-muted)]">
            <span className="shrink-0 font-mono">@{bot.slug}</span>
            {bot.paused && (
              <span className="inline-flex shrink-0 items-center gap-0.5 text-amber-700 dark:text-amber-300">
                <Pause size={10.5} />
                <span>{zh ? '已暂停' : 'Paused'}</span>
              </span>
            )}
            {bot.soulSummary && (
              <span className="min-w-0 truncate">· {bot.soulSummary}</span>
            )}
          </div>
        </div>
      </section>

      {/* 2. 底层大脑（智能体与模型） */}
      <section className="space-y-2 py-3.5">
        <p className="text-[12px] font-medium text-[var(--text)]">
          {zh ? '底层大脑（智能体与模型）' : 'Agent Brain & Model'}
        </p>
        <BotRuntimeFields
          value={pendingRuntime ?? bot.runtime}
          onChange={nextRuntime => {
            void saveBotRuntime(botId, nextRuntime)
              .then(() => onBotUpdated?.(botId))
              .catch(err => notifyError(botErrorMessage(err)))
          }}
        />
        <p className="text-[11px] leading-relaxed text-[var(--text-muted)]">
          {zh
            ? '切换后同步至主对话与全部活跃子话题；SOUL.md、MEMORY.md、技能与事项原样保留。'
            : 'Switching brains syncs Home & Topic chats while preserving memory, skills, and items.'}
        </p>
      </section>

      {/* 2.4 家目录专属技能（skills/） */}
      <section className="space-y-2.5 py-3.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5">
            <span className="text-[12px] font-medium text-[var(--text)]">
              {zh ? '专属技能' : 'Exclusive Skills'}
            </span>
            {(bot.exclusiveSkills?.length ?? 0) > 0 && (
              <span className="shrink-0 text-[11px] tabular-nums text-[var(--text-muted)]">
                · {zh ? `${bot.exclusiveSkills?.length ?? 0} 个` : `${bot.exclusiveSkills?.length ?? 0}`}
              </span>
            )}
          </div>
          <Button
            size="sm"
            variant="ghost"
            onClick={() =>
              void api
                .openLocalFile(bot.skillsPath || `${bot.homePath}/skills`)
                .catch((err) => notifyError(botErrorMessage(err)))
            }
          >
            <FolderOpen size={12} />
            <span>{zh ? '打开 skills 目录' : 'Open skills/'}</span>
          </Button>
        </div>
        <p className="text-[11px] leading-relaxed text-[var(--text-muted)]">
          {zh
            ? '位于家目录 skills/<名称>/SKILL.md，仅此 Bot 独享并按需读取；可在对话中让它把固定工作流沉淀于此，也可直接放入现成技能包。'
            : 'Stored in skills/<id>/SKILL.md inside this Bot’s home folder, isolated to this Bot and loaded on demand.'}
        </p>
        {(bot.exclusiveSkills?.length ?? 0) === 0 ? (
          <p className="text-[11.5px] text-[var(--text-muted)]">
            {zh
              ? '暂无专属技能，可在对话中让它沉淀固定 SOP，或点击右上角打开目录直接放入。'
              : 'No exclusive skills yet. Ask this Bot to save repeatable workflows or drop skill folders into skills/.'}
          </p>
        ) : (
          <div className="custom-scrollbar max-h-48 divide-y divide-[var(--theme-surface-border)]/60 overflow-y-auto">
            {(bot.exclusiveSkills ?? []).map((skill) => (
              <button
                key={skill.id}
                type="button"
                onClick={() =>
                  void api
                    .openLocalFile(skill.path)
                    .catch((err) => notifyError(botErrorMessage(err)))
                }
                title={skill.path}
                className="flex w-full items-start gap-2 py-2 text-left text-[12px] transition-colors hover:text-[var(--accent)]"
              >
                <Sparkles size={13} className="mt-0.5 shrink-0 text-[var(--text-muted)]" />
                <div className="min-w-0 flex-1">
                  <div className="truncate font-mono text-[12px] font-medium text-[var(--text)]">
                    {skill.name}
                  </div>
                  {skill.description && (
                    <p className="mt-0.5 line-clamp-2 text-[11px] leading-relaxed text-[var(--text-muted)]">
                      {skill.description}
                    </p>
                  )}
                </div>
              </button>
            ))}
          </div>
        )}
      </section>

      {/* 2.5 专属关联知识库（RAG） */}
      <section className="space-y-2.5 py-3.5">
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5">
            <span className="text-[12px] font-medium text-[var(--text)]">
              {zh ? '关联知识库' : 'Knowledge Bases'}
            </span>
            {(bot.knowledgeBaseIds?.length ?? 0) > 0 && (
              <span className="shrink-0 text-[11px] tabular-nums text-[var(--text-muted)]">
                · {zh ? `已挂载 ${bot.knowledgeBaseIds?.length ?? 0} 个` : `${bot.knowledgeBaseIds?.length ?? 0} mounted`}
              </span>
            )}
          </div>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              window.location.hash = '#chat/knowledge'
            }}
          >
            <Library size={12} />
            <span>{zh ? '管理知识库' : 'Manage'}</span>
          </Button>
        </div>
        <p className="text-[11px] leading-relaxed text-[var(--text-muted)]">
          {zh
            ? '挂载后自动为该 Bot 开启知识库检索工具，并在主对话、子话题与自动化执行中告知已挂载的知识库。'
            : 'Exposes knowledge search and informs this Bot of its mounted libraries across Home, Topic, and workflow runs.'}
        </p>
        {libraries.length === 0 ? (
          <p className="text-[11.5px] text-[var(--text-muted)]">
            {zh ? '尚未创建知识库，点击右上角「管理知识库」添加文档。' : 'No knowledge bases yet. Click Manage to create one.'}
          </p>
        ) : (
          <div className="custom-scrollbar max-h-48 divide-y divide-[var(--theme-surface-border)]/60 overflow-y-auto">
            {libraries.map((lib) => {
              const currentIds = (bot.knowledgeBaseIds ?? []).filter((id) =>
                libraries.some((item) => item.id === id),
              )
              const checked = currentIds.includes(lib.id)
              return (
                <div
                  key={lib.id}
                  className="flex items-center justify-between gap-3 py-2 text-[12px]"
                >
                  <div className="flex min-w-0 items-center gap-2">
                    <Library size={13} className="shrink-0 text-[var(--text-muted)]" />
                    <span className="truncate font-medium text-[var(--text)]">{lib.name}</span>
                    <span className="shrink-0 text-[11px] tabular-nums text-[var(--text-muted)]">
                      {zh ? `${lib.docCount} 篇` : `${lib.docCount} docs`}
                    </span>
                  </div>
                  <Toggle
                    ariaLabel={zh ? `挂载知识库 ${lib.name}` : `Mount knowledge base ${lib.name}`}
                    checked={checked}
                    onChange={(nextChecked) => {
                      const nextIds = nextChecked
                        ? [...currentIds, lib.id]
                        : currentIds.filter((id) => id !== lib.id)
                      void savePatch({ knowledgeBaseIds: nextIds })
                    }}
                  />
                </div>
              )
            })}
          </div>
        )}
      </section>

      {/* 3. 记忆边界与夜间整理 */}
      <section className="space-y-3.5 py-3.5">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="font-medium text-[var(--text)]">
              {zh ? '继承全局个人偏好（L1 只读）' : 'Inherit Global Preferences (Read-only)'}
            </div>
            <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
              {zh
                ? '读取全局称呼与界面偏好，绝不反向修改全局记忆。'
                : 'Reads global preferences without mutating global memory.'}
            </p>
          </div>
          <Toggle
            ariaLabel={zh ? '继承全局个人偏好' : 'Inherit global preferences'}
            checked={bot.inheritGlobalL1}
            onChange={(checked) => void savePatch({ inheritGlobalL1: checked })}
          />
        </div>

        <div>
          <div className="flex items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="font-medium text-[var(--text)]">
                {zh ? '夜间无工具记忆整理（Tidy-Up）' : 'Nightly Memory Tidy-Up'}
              </div>
              <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '凌晨空闲时合并重复项、归档过期笔记并下沉专题；长期规则硬锁保护。'
                  : 'Merges duplicates and archives stale dated notes overnight.'}
              </p>
            </div>
            <Toggle
              ariaLabel={zh ? '夜间自动整理记忆' : 'Nightly Tidy-Up'}
              checked={bot.tidyUp.enabled}
              onChange={(checked) =>
                void savePatch({ tidyUp: { ...bot.tidyUp, enabled: checked } })
              }
            />
          </div>
          <SmoothCollapse open={bot.tidyUp.enabled}>
            <div className="mt-2.5 space-y-2">
              <Select
                ariaLabel={zh ? '整理频率' : 'Tidy-Up frequency'}
                value={bot.tidyUp.every}
                onChange={(val) =>
                  void savePatch({
                    tidyUp: { ...bot.tidyUp, every: val as TidyUpFrequency },
                  })
                }
                options={[
                  { value: 'night', label: zh ? '每晚（03:00–08:00 空闲窗口）' : 'Every night' },
                  { value: 'week', label: zh ? '每周一次' : 'Once a week' },
                ]}
              />
              <div className="flex items-center justify-between gap-2 text-[11px] text-[var(--text-muted)]">
                <span className="truncate">
                  {bot.tidyUp.lastRunAt
                    ? zh
                      ? `上次整理：${new Date(bot.tidyUp.lastRunAt * 1000).toLocaleString()}`
                      : `Last run: ${new Date(bot.tidyUp.lastRunAt * 1000).toLocaleString()}`
                    : zh
                      ? '尚未执行过后台整理'
                      : 'Never run yet'}
                </span>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={runningTidyNow}
                  onClick={() => void handleRunTidyNow()}
                >
                  <Sparkles size={12} />
                  <span>
                    {runningTidyNow
                      ? zh
                        ? '整理中…'
                        : 'Tidying…'
                      : zh
                        ? '立即执行一次'
                        : 'Run now'}
                  </span>
                </Button>
              </div>
            </div>
          </SmoothCollapse>
        </div>
      </section>

      {/* 4. 运行控制与家目录 */}
      <section className="space-y-3.5 py-3.5">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="font-medium text-[var(--text)]">
              {zh ? '暂停此数字员工' : 'Pause Bot'}
            </div>
            <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
              {zh
                ? '暂停期间不响应定时任务、跨 Bot 唤醒与后台整理。'
                : 'Suspends scheduled runs, peer wakeups, and Tidy-Up.'}
            </p>
          </div>
          <Toggle
            ariaLabel={zh ? '暂停此数字员工' : 'Pause Bot'}
            checked={bot.paused}
            onChange={(checked) => void savePatch({ paused: checked })}
          />
        </div>

        <div className="space-y-1.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-[11.5px] text-[var(--text-muted)]">
              {zh ? '独立家目录' : 'Home Directory'}
            </span>
            <div className="flex items-center gap-1">
              <Button size="sm" variant="ghost" onClick={() => void handleCopyPath()}>
                {copiedPath ? <Check size={12.5} className="text-emerald-600" /> : <Copy size={12.5} />}
                <span>{copiedPath ? (zh ? '已复制' : 'Copied') : zh ? '复制路径' : 'Copy Path'}</span>
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() =>
                  void api
                    .openLocalFile(bot.homePath)
                    .catch((err) => notifyError(botErrorMessage(err)))
                }
              >
                <FolderOpen size={12.5} />
                <span>{zh ? '打开目录' : 'Open'}</span>
              </Button>
            </div>
          </div>
          <p className="select-text break-all font-mono text-[11px] leading-relaxed text-[var(--text-muted)]">
            {bot.homePath}
          </p>
        </div>
      </section>

      {/* 5. 外部渠道连接器（单槽位平铺说明） */}
      <section className="space-y-1 py-3.5">
        <div className="flex items-center justify-between gap-2">
          <span className="inline-flex items-center gap-1.5 font-medium text-[var(--text)]">
            <Plug size={13} className="text-[var(--text-muted)]" />
            <span>{zh ? '外部渠道连接器（单槽位）' : 'External IM Connector (Single Slot)'}</span>
          </span>
          <span className="text-[11px] text-[var(--text-muted)]">
            {zh ? '即将推出' : 'Coming soon'}
          </span>
        </div>
        <p className="text-[11px] leading-relaxed text-[var(--text-muted)]">
          {zh
            ? '预留 1 个独立外部 IM 接入位，入站安全围栏与静默 NO_REPLY 协议已就绪。'
            : 'Reserves 1 dedicated IM connector slot with inbound fencing.'}
        </p>
      </section>

      {/* 6. 删除区（平铺，不再套红底卡片） */}
      <section className="space-y-2.5 py-3.5">
        <div>
          <Button size="sm" variant="danger" onClick={() => void handleDelete()}>
            <Trash2 size={13} />
            <span>{zh ? '删除此 Bot' : 'Delete Bot'}</span>
          </Button>
        </div>
      </section>
      </div>
    </div>
  )
}
