import { useEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { Clock, LayoutGrid, Sparkles, X } from 'lucide-react'
import { api } from '../../api/tauri'
import {
  externalCliSettingsApi,
  type DetectedExternalAgent,
} from '../../api/externalCliSettings'
import type {
  BotAvatar as BotAvatarType,
  BotCreatedResult,
  BotRuntimeSelection,
  BotTemplate,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { KeyBadge, Select, TextArea, Toggle } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import { BotAvatarEditor } from './BotAvatar'
import { BotTemplatesModal } from './BotTemplatesModal'
import { BOT_MASCOTS, botErrorMessage } from './botsStore'
import './bots.css'

function pickInitialMascot(seed: number) {
  const entry = BOT_MASCOTS[seed % BOT_MASCOTS.length]
  return {
    avatar: { kind: 'mascot' as const, id: entry.id },
    color: entry.defaultColor,
  }
}

export function NewBotModal({
  open,
  lang,
  onClose,
  onCreated,
}: {
  open: boolean
  lang: Lang
  onClose: () => void
  onCreated: (result: BotCreatedResult) => void
}) {
  const zh = lang === 'zh'
  const dialogRef = useRef<HTMLDialogElement>(null)
  const nameInputRef = useRef<HTMLInputElement>(null)
  const [seedCounter, setSeedCounter] = useState(0)
  const initialLook = useMemo(() => pickInitialMascot(seedCounter), [seedCounter])

  const [name, setName] = useState('')
  const [purpose, setPurpose] = useState('')
  const [avatar, setAvatar] = useState<BotAvatarType>(initialLook.avatar)
  const [color, setColor] = useState<string>(initialLook.color)
  const [runtimeChoice, setRuntimeChoice] = useState<string>('default')
  const [cliAgents, setCliAgents] = useState<DetectedExternalAgent[]>([])
  const [template, setTemplate] = useState<BotTemplate | null>(null)
  const [keptSkills, setKeptSkills] = useState<Set<string>>(() => new Set())
  const [includeSchedules, setIncludeSchedules] = useState(true)
  const [templatesOpen, setTemplatesOpen] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [nameError, setNameError] = useState(false)

  useEffect(() => {
    const node = dialogRef.current
    if (!node) return
    if (open) {
      if (!node.open) node.showModal()
      window.setTimeout(() => nameInputRef.current?.focus(), 20)
      void externalCliSettingsApi
        .detectExternalAgents(false)
        .then((list) => setCliAgents(list.filter((a) => a.available && !a.disabled)))
        .catch(() => {})
    } else if (node.open) {
      node.close()
    }
  }, [open])

  const resetForm = () => {
    const nextSeed = seedCounter + 1
    setSeedCounter(nextSeed)
    const look = pickInitialMascot(nextSeed)
    setName('')
    setPurpose('')
    setAvatar(look.avatar)
    setColor(look.color)
    setRuntimeChoice('default')
    setTemplate(null)
    setKeptSkills(new Set())
    setIncludeSchedules(true)
    setNameError(false)
  }

  const handleClose = () => {
    if (submitting) return
    resetForm()
    onClose()
  }

  const applyTemplate = (tpl: BotTemplate) => {
    setTemplate(tpl)
    setName(tpl.name)
    setPurpose(tpl.purpose)
    setAvatar({ kind: 'mascot', id: tpl.mascot })
    setColor(tpl.color)
    setKeptSkills(new Set(tpl.skills.map((s) => s.id)))
    setIncludeSchedules(true)
    setNameError(false)
    setTemplatesOpen(false)
    window.setTimeout(() => nameInputRef.current?.focus(), 30)
  }

  const runtimeOptions = useMemo(() => {
    const base = [
      { value: 'default', label: zh ? '聊天默认' : 'Chat default' },
      { value: 'builtin', label: zh ? 'Kivio Agent（内置运行时）' : 'Kivio Agent (Built-in)' },
    ]
    for (const cli of cliAgents) {
      base.push({
        value: `cli:${cli.id}`,
        label: cli.name,
      })
    }
    return base
  }, [cliAgents, zh])

  const buildRuntimeSelection = (): BotRuntimeSelection => {
    if (runtimeChoice === 'default') {
      return {
        followDefault: true,
        agentRuntime: { kind: 'builtin' },
      }
    }
    if (runtimeChoice === 'builtin') {
      return {
        followDefault: false,
        agentRuntime: { kind: 'builtin' },
      }
    }
    const cliId = runtimeChoice.replace(/^cli:/, '')
    return {
      followDefault: false,
      agentRuntime: {
        kind: 'external',
        externalAgentId: cliId,
        external_agent_id: cliId,
      },
    }
  }

  const submitCreate = async () => {
    if (submitting) return
    const trimmedName = name.trim()
    if (!trimmedName) {
      setNameError(true)
      nameInputRef.current?.focus()
      return
    }
    setSubmitting(true)
    try {
      const created = await api.botsCreate({
        name: trimmedName,
        purpose: purpose.trim() || null,
        avatar,
        color,
        runtime: buildRuntimeSelection(),
        inheritGlobalL1: true,
        templateId: template?.id ?? null,
        selectedSkills: template ? [...keptSkills] : null,
        includeSchedules: template ? includeSchedules : true,
      })
      resetForm()
      onCreated(created)
    } catch (err) {
      notifyError(botErrorMessage(err))
    } finally {
      setSubmitting(false)
    }
  }

  const handleFormSubmit = (e: FormEvent) => {
    e.preventDefault()
    void submitCreate()
  }

  const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform)
  const submitKeys = isMac ? ['⌘', '↵'] : ['Ctrl', '↵']

  if (!open) return null

  return (
    <>
      <dialog
        ref={dialogRef}
        className="kv-modal kv-bot-create-modal"
        style={{ ['--new-bot-band' as string]: color }}
        aria-label={zh ? '新建 bot' : 'New bot'}
        onCancel={(e) => {
          e.preventDefault()
          handleClose()
        }}
        onClick={(e) => {
          if (e.target === e.currentTarget) handleClose()
        }}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
            e.preventDefault()
            void submitCreate()
          }
        }}
      >
        <div className="kv-bot-create-band" aria-hidden="true" />

        {/* 标题行 */}
        <div className="relative z-10 flex items-center justify-between">
          <h2 className="text-[15px] font-semibold text-neutral-900 dark:text-neutral-100">
            {zh ? '新建 bot' : 'New bot'}
          </h2>
          <IconButton size="sm" variant="ghost" label={zh ? '关闭' : 'Close'} onClick={handleClose}>
            <X size={15} />
          </IconButton>
        </div>

        <form onSubmit={handleFormSubmit} className="relative z-10 flex min-h-0 flex-1 flex-col gap-3.5">
          {/* 头像 + 名称 */}
          <div className="flex items-center gap-3.5 pt-1">
            <BotAvatarEditor
              avatar={avatar}
              color={color}
              lang={lang}
              disabled={submitting}
              onChange={(nextAvatar, nextColor) => {
                setAvatar(nextAvatar)
                setColor(nextColor)
              }}
            />
            <div className="min-w-0 flex-1">
              <input
                ref={nameInputRef}
                type="text"
                maxLength={64}
                value={name}
                placeholder={zh ? '名称' : 'Name'}
                aria-label={zh ? 'Bot 名称' : 'Bot name'}
                aria-invalid={nameError || undefined}
                onChange={(e) => {
                  setName(e.target.value)
                  if (nameError && e.target.value.trim()) setNameError(false)
                }}
                className="kv-bot-name-bare-input"
              />
              {nameError && (
                <p role="alert" className="mt-1 px-1 text-[11.5px] text-red-500">
                  {zh ? '请先填写一个名称' : 'Please enter a name first'}
                </p>
              )}
            </div>
          </div>

          {/* 它是谁，负责做什么 */}
          <div>
            <TextArea
              rows={4}
              value={purpose}
              onChange={setPurpose}
              placeholder={zh ? '它是谁，负责做什么（留空也可直接创建，首轮对话会自动引导建档）' : 'Who is it and what does it handle? (Leave blank to create now — the first chat will help set it up.)'}
            />
            {purpose.length >= 800 && (
              <p className="mt-1 text-right text-[11px] tabular-nums text-neutral-400">
                {purpose.length} / 1000
              </p>
            )}
          </div>

          {/* 智能体选择 */}
          <div className="space-y-1">
            <span className="block text-[11.5px] font-medium text-neutral-500">{zh ? '智能体' : 'Agent'}</span>
            <Select
              ariaLabel={zh ? '选择底层智能体运行时' : 'Select agent runtime'}
              value={runtimeChoice}
              onChange={setRuntimeChoice}
              options={runtimeOptions}
            />
          </div>

          {/* 选用模板后的随附技能与默认关闭定时任务开关 */}
          {template && (template.skills.length > 0 || template.schedules.length > 0) && (
            <div className="space-y-2 rounded-xl border border-neutral-200/80 bg-neutral-50/70 p-3 dark:border-neutral-800 dark:bg-neutral-800/40">
              <div className="flex items-center justify-between text-[11.5px] text-neutral-500">
                <span>{zh ? `来自模板「${template.name}」的随附配置` : `Included with the “${template.name}” template`}</span>
                <button
                  type="button"
                  onClick={() => setTemplate(null)}
                  className="text-neutral-400 hover:text-neutral-600"
                >
                  {zh ? '清除模板标记' : 'Clear template'}
                </button>
              </div>
              {template.skills.map((skill) => (
                <div key={skill.id} className="flex items-center justify-between gap-2 text-[12px]">
                  <span className="flex min-w-0 items-center gap-1.5 truncate text-neutral-700 dark:text-neutral-200">
                    <Sparkles size={13} className="shrink-0 text-blue-500" />
                    <span className="font-mono">{skill.name}</span>
                  </span>
                  <Toggle
                    ariaLabel={zh ? `启用技能 ${skill.name}` : `Enable skill ${skill.name}`}
                    checked={keptSkills.has(skill.id)}
                    onChange={(checked) => {
                      setKeptSkills((prev) => {
                        const next = new Set(prev)
                        if (checked) next.add(skill.id)
                        else next.delete(skill.id)
                        return next
                      })
                    }}
                  />
                </div>
              ))}
              {template.schedules.length > 0 && (
                <div className="flex items-center justify-between gap-2 text-[12px]">
                  <span className="flex min-w-0 items-center gap-1.5 truncate text-neutral-700 dark:text-neutral-200">
                    <Clock size={13} className="shrink-0 text-amber-500" />
                    <span>
                      {zh
                        ? `预置 ${template.schedules.length} 项定时任务（默认关闭）`
                        : `${template.schedules.length} preset scheduled task${template.schedules.length > 1 ? 's' : ''} (off by default)`}
                    </span>
                  </span>
                  <Toggle
                    ariaLabel={zh ? '创建预置定时任务' : 'Create preset scheduled tasks'}
                    checked={includeSchedules}
                    onChange={setIncludeSchedules}
                  />
                </div>
              )}
            </div>
          )}

          {/* 底部栏：模板 + 创建 ⌘↵ */}
          <div className="mt-1 flex items-center justify-end gap-2 pt-1">
            <Button
              variant="ghost"
              size="sm"
              disabled={submitting}
              onClick={() => setTemplatesOpen(true)}
            >
              <LayoutGrid size={14} />
              <span>{template ? (zh ? '更换模板' : 'Change template') : zh ? '模板' : 'Templates'}</span>
            </Button>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={submitting}
            >
              <span>{submitting ? (zh ? '创建中…' : 'Creating…') : zh ? '创建' : 'Create'}</span>
              <KeyBadge>{submitKeys.join('')}</KeyBadge>
            </Button>
          </div>
        </form>
      </dialog>

      <BotTemplatesModal
        open={templatesOpen}
        lang={lang}
        onClose={() => setTemplatesOpen(false)}
        onSelectTemplate={applyTemplate}
        onBlankWithQuery={(q) => {
          setPurpose(q)
          setTemplatesOpen(false)
        }}
      />
    </>
  )
}
