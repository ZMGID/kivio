import { useEffect, useMemo, useState } from 'react'
import { FolderOpen, Plug, Save, Trash2 } from 'lucide-react'
import { api } from '../../api/tauri'
import {
  externalCliSettingsApi,
  type DetectedExternalAgent,
} from '../../api/externalCliSettings'
import type {
  BotRuntimeSelection,
  TidyUpFrequency,
} from '../../api/botContracts'
import { Button } from '../../components/Button'
import { Checkbox, Input, Select, Toggle } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { BotAvatarEditor } from './BotAvatar'
import { botErrorMessage, findBotById, refreshBotsSnapshot, useBotsSnapshot } from './botsStore'

function runtimeSelectionToChoice(runtime: BotRuntimeSelection | undefined): string {
  if (!runtime || runtime.followDefault) return 'default'
  if (runtime.agentRuntime.kind === 'external') {
    const cliId =
      runtime.agentRuntime.externalAgentId ?? runtime.agentRuntime.external_agent_id ?? ''
    if (cliId) return `cli:${cliId}`
  }
  return 'builtin'
}

function choiceToRuntimeSelection(choice: string): BotRuntimeSelection {
  if (choice === 'default') {
    return {
      followDefault: true,
      agentRuntime: { kind: 'builtin' },
    }
  }
  if (choice === 'builtin') {
    return {
      followDefault: false,
      agentRuntime: { kind: 'builtin' },
    }
  }
  const cliId = choice.replace(/^cli:/, '')
  return {
    followDefault: false,
    agentRuntime: {
      kind: 'external',
      externalAgentId: cliId,
      external_agent_id: cliId,
    },
  }
}

export function BotSettingsPanel({
  botId,
  active,
  lang,
  onBotDeleted,
}: {
  botId: string
  active: boolean
  lang: Lang
  onBotDeleted?: (botId: string) => void
}) {
  const zh = lang === 'zh'
  const { bots } = useBotsSnapshot()
  const bot = useMemo(() => findBotById(bots, botId), [bots, botId])

  const [nameDraft, setNameDraft] = useState(bot?.name ?? '')
  const [cliAgents, setCliAgents] = useState<DetectedExternalAgent[]>([])
  const [deleteHomeFiles, setDeleteHomeFiles] = useState(false)
  const [savingName, setSavingName] = useState(false)

  // 只在切换 Bot（身份变化）时复位草稿：快照刷新会重建 bot 对象，
  // 若依赖 [bot] 会把用户正在编辑的名称重置掉；「同时彻底删除家目录」也需随 Bot 复位。
  useEffect(() => {
    setNameDraft(bot?.name ?? '')
    setDeleteHomeFiles(false)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bot?.id])

  useEffect(() => {
    if (!active) return
    void externalCliSettingsApi
      .detectExternalAgents(false)
      .then((list) => setCliAgents(list.filter((a) => a.available && !a.disabled)))
      .catch(() => {})
  }, [active])

  const runtimeOptions = useMemo(() => {
    const base = [
      { value: 'default', label: zh ? '跟随聊天默认' : 'Follow chat default' },
      { value: 'builtin', label: zh ? 'Kivio Agent（内置运行时）' : 'Kivio Agent (Built-in)' },
    ]
    for (const cli of cliAgents) {
      base.push({ value: `cli:${cli.id}`, label: cli.name })
    }
    return base
  }, [cliAgents, zh])

  if (!bot) {
    return (
      <div className="p-4 text-[12.5px] text-neutral-500">
        {zh ? '正在读取 Bot 配置…' : 'Loading bot settings…'}
      </div>
    )
  }

  const savePatch = async (patch: Parameters<typeof api.botsUpdate>[1]) => {
    try {
      await api.botsUpdate(bot.id, patch)
      await refreshBotsSnapshot()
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
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSavingName(false)
    }
  }

  const handleDelete = async () => {
    const confirmed = await confirmDialog({
      message: deleteHomeFiles
        ? zh
          ? `确定永久删除「${bot.name}」并彻底清除家目录（含 SOUL.md、MEMORY.md 与所有产出文件）吗？此操作不可恢复。`
          : `Permanently delete "${bot.name}" AND its entire home directory on disk?`
        : zh
          ? `确定删除数字员工「${bot.name}」吗？家目录文件将保留在磁盘上。`
          : `Delete bot "${bot.name}"? Its home directory files will remain on disk.`,
      confirmLabel: zh ? '删除' : 'Delete',
      danger: true,
    })
    if (!confirmed) return
    try {
      await api.botsDelete(bot.id, deleteHomeFiles)
      await refreshBotsSnapshot()
      onBotDeleted?.(bot.id)
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }

  return (
    <div className="custom-scrollbar min-h-0 flex-1 space-y-4 overflow-y-auto p-3.5 text-[12.5px]">
      {/* 形象与名称 */}
      <section className="space-y-3 rounded-xl border border-neutral-200/85 bg-white p-3 dark:border-neutral-800 dark:bg-neutral-900/70">
        <p className="text-[12px] font-semibold text-neutral-800 dark:text-neutral-100">
          {zh ? '身份与形象' : 'Identity'}
        </p>
        <div className="flex items-center gap-3">
          <BotAvatarEditor
            avatar={bot.avatar}
            color={bot.color}
            lang={lang}
            onChange={(nextAvatar, nextColor) => {
              void savePatch({ avatar: nextAvatar, color: nextColor })
            }}
          />
          <div className="min-w-0 flex-1 space-y-1.5">
            <Input
              value={nameDraft}
              onChange={setNameDraft}
              placeholder={zh ? 'Bot 名称' : 'Bot name'}
            />
            {nameDraft.trim() && nameDraft.trim() !== bot.name && (
              <div className="flex justify-end">
                <Button size="sm" variant="primary" disabled={savingName} onClick={() => void handleSaveName()}>
                  <Save size={12} />
                  <span>{zh ? '保存名称' : 'Save'}</span>
                </Button>
              </div>
            )}
          </div>
        </div>
      </section>

      {/* 底层智能体 */}
      <section className="space-y-2 rounded-xl border border-neutral-200/85 bg-white p-3 dark:border-neutral-800 dark:bg-neutral-900/70">
        <p className="text-[12px] font-semibold text-neutral-800 dark:text-neutral-100">
          {zh ? '底层大脑（智能体运行时）' : 'Agent Brain'}
        </p>
        <Select
          ariaLabel={zh ? '选择智能体运行时' : 'Select agent runtime'}
          value={runtimeSelectionToChoice(bot.runtime)}
          onChange={(choice) => void savePatch({ runtime: choiceToRuntimeSelection(choice) })}
          options={runtimeOptions}
        />
        <p className="text-[11px] leading-relaxed text-neutral-500">
          {zh
            ? '切换智能体时，家目录里的 SOUL.md、MEMORY.md、专属 Skills 与事项看板全部原样保留。'
            : 'Switching brains preserves SOUL.md, MEMORY.md, private skills, and Items.'}
        </p>
      </section>

      {/* 记忆与自治 */}
      <section className="space-y-3 rounded-xl border border-neutral-200/85 bg-white p-3 dark:border-neutral-800 dark:bg-neutral-900/70">
        <p className="text-[12px] font-semibold text-neutral-800 dark:text-neutral-100">
          {zh ? '记忆边界与夜间整理' : 'Memory & Autonomy'}
        </p>

        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="font-medium text-neutral-800 dark:text-neutral-200">
              {zh ? '继承全局个人偏好（L1 只读）' : 'Inherit Global Preferences (Read-only)'}
            </div>
            <p className="mt-0.5 text-[11px] leading-relaxed text-neutral-500">
              {zh
                ? '开启后可读取你的全局称呼与界面偏好，但绝不反向修改全局记忆。'
                : 'Reads your global L1 preferences without ever mutating global memory.'}
            </p>
          </div>
          <Toggle
            ariaLabel={zh ? '继承全局个人偏好' : 'Inherit global preferences'}
            checked={bot.inheritGlobalL1}
            onChange={(checked) => void savePatch({ inheritGlobalL1: checked })}
          />
        </div>

        <div className="border-t border-neutral-100 pt-2.5 dark:border-neutral-800">
          <div className="flex items-start justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="font-medium text-neutral-800 dark:text-neutral-200">
                {zh ? '夜间无工具记忆整理（Tidy-Up）' : 'Nightly Memory Tidy-Up'}
              </div>
              <p className="mt-0.5 text-[11px] leading-relaxed text-neutral-500">
                {zh
                  ? '凌晨空闲时自动合并重复项、归档过期笔记并下沉专题；长期规则硬锁保护。'
                  : 'Merges duplicates and archives stale dated notes overnight with standing-rule locks.'}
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
          {bot.tidyUp.enabled && (
            <div className="mt-2">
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
            </div>
          )}
        </div>
      </section>

      {/* 运行控制与家目录 */}
      <section className="space-y-3 rounded-xl border border-neutral-200/85 bg-white p-3 dark:border-neutral-800 dark:bg-neutral-900/70">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <div className="font-medium text-neutral-800 dark:text-neutral-200">
              {zh ? '暂停此数字员工' : 'Pause Bot'}
            </div>
            <p className="mt-0.5 text-[11px] leading-relaxed text-neutral-500">
              {zh
                ? '暂停期间不响应定时任务、跨 Bot 唤醒与后台记忆整理。'
                : 'Suspends scheduled runs, peer Bot wakeups, and background Tidy-Up.'}
            </p>
          </div>
          <Toggle
            ariaLabel={zh ? '暂停此数字员工' : 'Pause Bot'}
            checked={bot.paused}
            onChange={(checked) => void savePatch({ paused: checked })}
          />
        </div>

        <div className="border-t border-neutral-100 pt-2.5 dark:border-neutral-800">
          <span className="block text-[11px] font-medium text-neutral-500">
            {zh ? '独立家目录' : 'Isolated Home Directory'}
          </span>
          <p className="mt-1 break-all rounded-lg bg-neutral-50 px-2.5 py-1.5 font-mono text-[11px] text-neutral-600 dark:bg-neutral-800/60 dark:text-neutral-300">
            {bot.homePath}
          </p>
          <div className="mt-2 flex justify-end">
            <Button
              size="sm"
              onClick={() => void api.openLocalFile(bot.homePath).catch((err) => notifyError(botErrorMessage(err)))}
            >
              <FolderOpen size={13} />
              <span>{zh ? '在访达 / 资源管理器打开' : 'Open Folder'}</span>
            </Button>
          </div>
        </div>
      </section>

      {/* 单连接器预留槽位卡片 */}
      <section className="space-y-1.5 rounded-xl border border-dashed border-neutral-200 bg-neutral-50/70 p-3 dark:border-neutral-800 dark:bg-neutral-900/40">
        <div className="flex items-center justify-between gap-2">
          <span className="flex items-center gap-1.5 text-[12px] font-semibold text-neutral-800 dark:text-neutral-200">
            <Plug size={13} className="text-blue-500" />
            <span>{zh ? '外部渠道连接器（单槽位）' : 'External IM Connector (Single Slot)'}</span>
          </span>
          <span className="rounded-full bg-neutral-200/75 px-2 py-0.5 text-[10.5px] font-medium text-neutral-600 dark:bg-neutral-800 dark:text-neutral-400">
            {zh ? '即将推出' : 'Coming soon'}
          </span>
        </div>
        <p className="text-[11px] leading-relaxed text-neutral-500">
          {zh
            ? '每个数字员工预留 1 个独立外部 IM 接入位（飞书长连接 / 微信 / Telegram 等），入站安全围栏与静默 NO_REPLY 协议已就绪。'
            : 'Each Bot reserves 1 dedicated IM connector slot with inbound untrusted-message fencing.'}
        </p>
      </section>

      {/* 删除区 */}
      <section className="space-y-2.5 rounded-xl border border-red-200/70 bg-red-50/40 p-3 dark:border-red-900/50 dark:bg-red-950/20">
        <p className="text-[12px] font-semibold text-red-700 dark:text-red-300">
          {zh ? '危险操作' : 'Danger Zone'}
        </p>
        <Checkbox
          checked={deleteHomeFiles}
          onChange={(v) => setDeleteHomeFiles(v)}
        >
          {zh
            ? '同时从磁盘彻底删除家目录（含 SOUL.md、MEMORY.md 与产出文件）'
            : 'Also permanently delete home directory files from disk'}
        </Checkbox>
        <Button size="sm" variant="danger" onClick={() => void handleDelete()}>
          <Trash2 size={13} />
          <span>{zh ? '删除此 Bot' : 'Delete Bot'}</span>
        </Button>
      </section>
    </div>
  )
}
