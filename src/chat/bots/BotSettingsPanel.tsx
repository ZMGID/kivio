import { useEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import { ArrowLeft, ArrowUpRight, Check, Copy, FolderOpen, Library, Pause, Save, ShieldAlert, Sparkles, Trash2, X } from 'lucide-react'
import { api, isTauriRuntime, type Settings } from '../../api/tauri'
import { getSettingsCached, peekSettings, subscribeSettings } from '../../api/settingsCache'
import {
  DEFAULT_BOT_TOOL_POLICY,
  type BotApprovalPolicyMode,
  type BotToolPolicy,
  type TidyUpFrequency,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { Select, Toggle } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { copyToClipboard } from '../../utils/clipboard'
import { APPROVAL_POLICY_OPTIONS, DEFAULT_APPROVAL_POLICY } from '../approvalPolicies'
import { kbListLibraries, onKbIndex, type KnowledgeLibrary } from '../knowledgeBase'
import { BotAvatarEditor } from './BotAvatar'
import { BotImSection } from '../../settings/public/im'
import { BotRuntimeFields } from './BotRuntimeFields'
import { BotUsageSection } from './BotUsageSection'
import { BotVaultSection } from './BotVaultSection'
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
  const [settingsSnapshot, setSettingsSnapshot] = useState<Settings | null>(() => peekSettings())
  const [globalApprovalPolicy, setGlobalApprovalPolicy] = useState<string>(
    () => peekSettings()?.chatTools?.approvalPolicy || DEFAULT_APPROVAL_POLICY,
  )

  useEffect(() => {
    const apply = (settings: Settings) => {
      setSettingsSnapshot(settings)
      setGlobalApprovalPolicy(settings.chatTools?.approvalPolicy || DEFAULT_APPROVAL_POLICY)
    }
    const unsub = subscribeSettings(apply)
    let cancelled = false
    if (active && isTauriRuntime()) {
      void getSettingsCached()
        .then((settings) => {
          if (!cancelled) apply(settings)
        })
        .catch(() => {})
    }
    return () => {
      cancelled = true
      unsub()
    }
  }, [active])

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

  const effectiveRuntime = pendingRuntime ?? bot.runtime
  const defaultRuntimeKind = settingsSnapshot?.chat?.defaultAgentRuntime?.kind
  const usesBuiltinRuntime = effectiveRuntime.followDefault
    ? defaultRuntimeKind !== 'external'
    : effectiveRuntime.agentRuntime.kind !== 'external'

  const toolPolicy: BotToolPolicy = {
    approvalPolicy: bot.toolPolicy?.approvalPolicy ?? DEFAULT_BOT_TOOL_POLICY.approvalPolicy,
    gateIrreversibleActions:
      bot.toolPolicy?.gateIrreversibleActions ?? DEFAULT_BOT_TOOL_POLICY.gateIrreversibleActions,
    allowedTools: bot.toolPolicy?.allowedTools ?? DEFAULT_BOT_TOOL_POLICY.allowedTools,
  }

  const formatPolicyLabel = (value: string) => {
    const match = APPROVAL_POLICY_OPTIONS.find((option) => option.value === value)
    if (zh) return match?.label ?? value
    if (value === 'always_confirm') return 'Ask every time'
    if (value === 'readonly_auto_sensitive_confirm') return 'Auto read, ask sensitive'
    return 'Full access'
  }

  const approvalPolicyOptions = [
    {
      value: 'inherit',
      label: zh
        ? `跟随全局（${formatPolicyLabel(globalApprovalPolicy)}）`
        : `Follow global (${formatPolicyLabel(globalApprovalPolicy)})`,
    },
    ...APPROVAL_POLICY_OPTIONS.map((option) => ({
      value: option.value,
      label: formatPolicyLabel(option.value),
    })),
  ]

  const saveToolPolicy = (patch: Partial<BotToolPolicy>) => {
    void savePatch({
      toolPolicy: {
        ...toolPolicy,
        ...patch,
      },
    })
  }

  const mountedKbCount = (bot.knowledgeBaseIds ?? []).filter((id) =>
    libraries.some((item) => item.id === id),
  ).length

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      {onBack && (
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[color-mix(in_srgb,var(--text)_6%,transparent)] px-3.5 pb-2 pt-2.5">
          <div className="flex min-w-0 items-center gap-1.5">
            <IconButton
              size="xs"
              variant="ghost"
              label={zh ? '返回主页' : 'Back to Home'}
              onClick={onBack}
            >
              <ArrowLeft size={14} strokeWidth={1.85} />
            </IconButton>
            <span className="text-[13px] font-semibold tracking-[-0.01em] text-[var(--text)]">
              {zh ? 'Bot 设置' : 'Bot Settings'}
            </span>
          </div>
        </div>
      )}
      <div className="custom-scrollbar min-h-0 flex-1 space-y-4 overflow-y-auto px-3.5 pb-7 pt-3 text-[12.5px]">
        {/* 1. 身份名片（微渐变底 + 无框直编名称 + 清晰简介） */}
        <section
          className="kv-bot-profile-card p-3.5"
          style={{ '--bot-accent': bot.color } as CSSProperties}
        >
          <div className="flex items-center gap-3">
            <BotAvatarEditor
              avatar={bot.avatar}
              color={bot.color}
              size={48}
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
                  className="kv-bot-name-bare-input kv-bot-name-bare-input--compact"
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
              <div className="mt-1 flex min-w-0 flex-wrap items-center gap-1.5">
                <span className="kv-bot-meta-chip font-mono">@{bot.slug}</span>
                {bot.paused && (
                  <span className="kv-bot-paused-chip">
                    <Pause size={10} />
                    <span>{zh ? '已暂停' : 'Paused'}</span>
                  </span>
                )}
              </div>
            </div>
          </div>
          {bot.soulSummary && (
            <p className="mt-2.5 line-clamp-2 border-t border-[color-mix(in_srgb,var(--text)_6%,transparent)] pt-2.5 text-[11.5px] leading-relaxed text-[var(--text-muted)]">
              {bot.soulSummary}
            </p>
          )}
        </section>

        {/* 2. 底层大脑（智能体与模型） */}
        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              {zh ? '底层大脑' : 'Agent Brain & Model'}
            </span>
          </div>
          <div className="kv-bot-panel-card space-y-2 p-3">
            <BotRuntimeFields
              value={effectiveRuntime}
              onChange={nextRuntime => {
                void saveBotRuntime(botId, nextRuntime)
                  .then(() => onBotUpdated?.(botId))
                  .catch(err => notifyError(botErrorMessage(err)))
              }}
            />
            {usesBuiltinRuntime && (
              <div className="space-y-2.5 border-t border-[color-mix(in_srgb,var(--text)_6%,transparent)] pt-2.5">
                <div className="space-y-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[12px] font-medium text-[var(--text)]">
                      {zh ? '专属工具审批策略' : 'Per-Bot Tool Approval'}
                    </span>
                    <span className="kv-bot-meta-chip">
                      {toolPolicy.approvalPolicy === 'inherit'
                        ? zh ? '继承全局' : 'Inherited'
                        : zh ? '独立策略' : 'Bot-scoped'}
                    </span>
                  </div>
                  <Select
                    ariaLabel={zh ? '专属工具审批策略' : 'Per-Bot Tool Approval'}
                    value={toolPolicy.approvalPolicy}
                    onChange={(val) =>
                      saveToolPolicy({ approvalPolicy: val as BotApprovalPolicyMode })
                    }
                    options={approvalPolicyOptions}
                  />
                </div>

                <div className="flex items-start justify-between gap-2.5 pt-0.5">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <ShieldAlert size={12.5} className="shrink-0 text-[var(--accent)]" aria-hidden="true" />
                      <span className="text-[12px] font-medium text-[var(--text)]">
                        {zh ? '不可逆外部操作强制确认' : 'Gate irreversible external actions'}
                      </span>
                    </div>
                    <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
                      {zh
                        ? '对外发消息、公开发布、强制推送或破坏性删除默认先出确认草稿，即使本 Bot 选了自动放行。'
                        : 'Requires draft confirmation before external sends, publishing, force pushes, or destructive deletes—even under Full access.'}
                    </p>
                  </div>
                  <div className="pt-0.5">
                    <Toggle
                      ariaLabel={zh ? '不可逆外部操作强制确认' : 'Gate irreversible external actions'}
                      checked={toolPolicy.gateIrreversibleActions}
                      onChange={(checked) =>
                        saveToolPolicy({ gateIrreversibleActions: checked })
                      }
                    />
                  </div>
                </div>

                {toolPolicy.allowedTools.length > 0 && (
                  <div className="space-y-1.5 pt-0.5">
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-[11px] font-medium text-[var(--text-muted)]">
                        {zh ? '已永久放行的工具' : 'Always-allowed tools'}
                      </span>
                      <span className="kv-bot-meta-chip tabular-nums">
                        {toolPolicy.allowedTools.length}
                      </span>
                    </div>
                    <div className="flex flex-wrap gap-1">
                      {toolPolicy.allowedTools.map((sig) => (
                        <span
                          key={sig}
                          className="kv-bot-meta-chip inline-flex items-center gap-1 font-mono"
                        >
                          <span className="max-w-[180px] truncate">{sig}</span>
                          <button
                            type="button"
                            aria-label={zh ? `撤销放行 ${sig}` : `Revoke ${sig}`}
                            className="opacity-65 hover:opacity-100"
                            onClick={() =>
                              saveToolPolicy({
                                allowedTools: toolPolicy.allowedTools.filter((item) => item !== sig),
                              })
                            }
                          >
                            <X size={10.5} />
                          </button>
                        </span>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
            <p className="text-[11px] leading-relaxed text-[var(--text-muted)]">
              {zh
                ? '切换后同步至主对话与子话题，记忆、技能与事项原样保留。'
                : 'Syncs Home & Topic chats while preserving memory, skills, and items.'}
            </p>
          </div>
        </section>

        {/* 2.5 用量与 Prefix Cache 命中率 */}
        <BotUsageSection botId={bot.id} active={active} lang={lang} />

        {/* 3. 专属技能（skills/） */}
        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              <span>{zh ? '专属技能' : 'Exclusive Skills'}</span>
              {(bot.exclusiveSkills?.length ?? 0) > 0 && (
                <span className="kv-bot-meta-chip">{bot.exclusiveSkills?.length ?? 0}</span>
              )}
            </span>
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
          <div className="kv-bot-panel-card">
            {(bot.exclusiveSkills?.length ?? 0) === 0 ? (
              <p className="px-3 py-3 text-[11.5px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '暂无专属技能。可在对话中沉淀固定工作流，或直接放入家目录 skills/。'
                  : 'No exclusive skills yet. Ask this Bot to save repeatable workflows or add folders under skills/.'}
              </p>
            ) : (
              <div className="custom-scrollbar kv-bot-panel-divide max-h-52 overflow-y-auto">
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
                    className="kv-bot-panel-row kv-bot-panel-row--top kv-bot-panel-row--interactive group"
                  >
                    <div className="flex min-w-0 flex-1 items-start gap-2.5">
                      <span className="kv-bot-icon-tile mt-0.5" aria-hidden="true">
                        <Sparkles size={13.5} strokeWidth={1.8} />
                      </span>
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
                    </div>
                    <ArrowUpRight
                      size={13.5}
                      aria-hidden="true"
                      className="mt-1 shrink-0 text-[var(--text-muted)] opacity-40 transition-opacity duration-[var(--kv-dur-fast)] group-hover:opacity-100 group-focus-visible:opacity-100"
                    />
                  </button>
                ))}
              </div>
            )}
          </div>
        </section>

        {/* 4. 关联知识库（RAG） */}
        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              <span>{zh ? '关联知识库' : 'Knowledge Bases'}</span>
              {mountedKbCount > 0 && (
                <span className="kv-bot-meta-chip">
                  {zh ? `已挂载 ${mountedKbCount}` : `${mountedKbCount}`}
                </span>
              )}
            </span>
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
          <div className="kv-bot-panel-card">
            {libraries.length === 0 ? (
              <p className="px-3 py-3 text-[11.5px] leading-relaxed text-[var(--text-muted)]">
                {zh
                  ? '暂无知识库。创建并挂载后，将自动开放知识库检索能力。'
                  : 'No knowledge bases yet. Create and mount one to enable retrieval.'}
              </p>
            ) : (
              <div className="custom-scrollbar kv-bot-panel-divide max-h-52 overflow-y-auto">
                {libraries.map((lib) => {
                  const currentIds = (bot.knowledgeBaseIds ?? []).filter((id) =>
                    libraries.some((item) => item.id === id),
                  )
                  const checked = currentIds.includes(lib.id)
                  return (
                    <div key={lib.id} className="kv-bot-panel-row">
                      <div className="flex min-w-0 flex-1 items-center gap-2.5">
                        <span className="kv-bot-icon-tile" aria-hidden="true">
                          <Library size={13.5} strokeWidth={1.8} />
                        </span>
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[12px] font-medium text-[var(--text)]">
                            {lib.name}
                          </div>
                          <div className="text-[11px] tabular-nums text-[var(--text-muted)]">
                            {zh ? `${lib.docCount} 篇文档` : `${lib.docCount} docs`}
                          </div>
                        </div>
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
          </div>
        </section>

        {/* 5. 记忆与运行 */}
        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              {zh ? '记忆与运行' : 'Memory & Runtime'}
            </span>
          </div>
          <div className="kv-bot-panel-card kv-bot-panel-divide">
            <div className="kv-bot-panel-row kv-bot-panel-row--top">
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="text-[12.5px] font-medium text-[var(--text)]">
                    {zh ? '继承全局个人偏好' : 'Inherit Global Preferences'}
                  </span>
                  <span className="kv-bot-meta-chip">{zh ? 'L1 只读' : 'Read-only'}</span>
                </div>
                <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
                  {zh
                    ? '读取全局称呼与界面偏好，绝不反向修改全局记忆。'
                    : 'Reads global preferences without mutating global memory.'}
                </p>
              </div>
              <div className="pt-0.5">
                <Toggle
                  ariaLabel={zh ? '继承全局个人偏好' : 'Inherit global preferences'}
                  checked={bot.inheritGlobalL1}
                  onChange={(checked) => void savePatch({ inheritGlobalL1: checked })}
                />
              </div>
            </div>

            <div className="px-3 py-2.5">
              <div className="flex items-start justify-between gap-2.5">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="text-[12.5px] font-medium text-[var(--text)]">
                      {zh ? '夜间自动整理记忆' : 'Nightly Memory Tidy-Up'}
                    </span>
                    <span className="kv-bot-meta-chip">Tidy-Up</span>
                  </div>
                  <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
                    {zh
                      ? '凌晨空闲时合并重复项、归档过期笔记并下沉专题。'
                      : 'Merges duplicates and archives stale dated notes overnight.'}
                  </p>
                </div>
                <div className="pt-0.5">
                  <Toggle
                    ariaLabel={zh ? '夜间自动整理记忆' : 'Nightly Tidy-Up'}
                    checked={bot.tidyUp.enabled}
                    onChange={(checked) =>
                      void savePatch({ tidyUp: { ...bot.tidyUp, enabled: checked } })
                    }
                  />
                </div>
              </div>
              <SmoothCollapse open={bot.tidyUp.enabled}>
                <div className="kv-bot-panel-inset mt-2.5 space-y-2">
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

            <div className="kv-bot-panel-row kv-bot-panel-row--top">
              <div className="min-w-0 flex-1">
                <div className="text-[12.5px] font-medium text-[var(--text)]">
                  {zh ? '暂停此数字员工' : 'Pause Bot'}
                </div>
                <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
                  {zh
                    ? '暂停期间不响应定时任务、跨 Bot 唤醒与后台整理。'
                    : 'Suspends scheduled runs, peer wakeups, and Tidy-Up.'}
                </p>
              </div>
              <div className="pt-0.5">
                <Toggle
                  ariaLabel={zh ? '暂停此数字员工' : 'Pause Bot'}
                  checked={bot.paused}
                  onChange={(checked) => void savePatch({ paused: checked })}
                />
              </div>
            </div>
          </div>
        </section>

        {/* 6. 外部消息渠道（1 Bot <-> N IM 渠道） */}
        <BotImSection botId={bot.id} lang={lang} />

        {/* 6.5 本地安全凭据箱（Vault，0600 私有文件，零明文入上下文） */}
        <BotVaultSection botId={bot.id} active={active} lang={lang} />

        {/* 7. 独立家目录 */}
        <section>
          <div className="kv-bot-section-head">
            <span className="kv-bot-section-title">
              {zh ? '独立家目录' : 'Home Directory'}
            </span>
            <div className="flex items-center gap-0.5">
              <Button size="sm" variant="ghost" onClick={() => void handleCopyPath()}>
                {copiedPath ? <Check size={12} className="text-emerald-600" /> : <Copy size={12} />}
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
                <FolderOpen size={12} />
                <span>{zh ? '打开目录' : 'Open'}</span>
              </Button>
            </div>
          </div>
          <div className="kv-bot-panel-card px-3 py-2.5">
            <p className="select-text break-all font-mono text-[11px] leading-relaxed text-[var(--text-muted)]">
              {bot.homePath}
            </p>
          </div>
        </section>

        {/* 8. 删除区 */}
        <section>
          <div className="kv-bot-panel-card">
            <div className="kv-bot-panel-row">
              <div className="min-w-0 flex-1">
                <div className="text-[12.5px] font-medium text-[var(--text)]">
                  {zh ? '删除数字员工' : 'Delete Bot'}
                </div>
                <p className="mt-0.5 text-[11px] leading-relaxed text-[var(--text-muted)]">
                  {zh ? '永久移除家目录、记忆与事项记录' : 'Permanently removes home folder, memory, and items'}
                </p>
              </div>
              <div className="shrink-0">
                <Button size="sm" variant="danger" onClick={() => void handleDelete()}>
                  <Trash2 size={12.5} />
                  <span>{zh ? '删除此 Bot' : 'Delete Bot'}</span>
                </Button>
              </div>
            </div>
          </div>
        </section>
      </div>
    </div>
  )
}
