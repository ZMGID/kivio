import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
  type FormEvent,
} from 'react'
import { Clock, ImagePlus, LayoutGrid, Sparkles, X } from 'lucide-react'
import { api } from '../../api/tauri'
import type {
  BotAvatar as BotAvatarType,
  BotCreatedResult,
  BotRuntimeSelection,
  BotTemplate,
} from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { KeyBadge, TextArea, Toggle } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import { BotAvatarEditor } from './BotAvatar'
import { readAvatarImageFile } from './botAvatarUtils'
import { BotRuntimeFields } from './BotRuntimeFields'
import { BotTemplatesModal } from './BotTemplatesModal'
import { BOT_MASCOTS, botErrorMessage } from './botsStore'
import './bots.css'

const DEFAULT_RUNTIME_SELECTION: BotRuntimeSelection = {
  followDefault: true,
  agentRuntime: { kind: 'builtin' },
  providerId: null,
  model: null,
  thinkingLevel: null,
}

const QUICK_STARTER_PRESETS = [
  {
    name: '日常全能助理',
    mascot: 'sunbird',
    color: '#fde68a',
    purpose: '统筹日常优先事项、资料整理与跨天跟进，短平快任务直接完成，分叉节点请我拍板。',
  },
  {
    name: '研发项目管家',
    mascot: 'owl',
    color: '#ddd6fe',
    purpose: '管理代码仓库巡检、独立 worktree 子代理派工与测试验收，保持工程记忆清晰。',
  },
  {
    name: '数据分析参谋',
    mascot: 'dolphin',
    color: '#bae6fd',
    purpose: '负责 Python 数据统计计算与浅色可视化 HTML 看板交付，标注完整统计口径。',
  },
] as const

function pickInitialMascot(seed: number) {
  const entry = BOT_MASCOTS[seed % BOT_MASCOTS.length]
  return {
    avatar: { kind: 'mascot' as const, id: entry.id },
    color: entry.defaultColor,
  }
}

export function NewBotModal({
  open,
  onClose,
  onCreated,
}: {
  open: boolean
  onClose: () => void
  onCreated: (result: BotCreatedResult) => void
}) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const nameInputRef = useRef<HTMLInputElement>(null)
  const dragDepthRef = useRef(0)
  const [seedCounter, setSeedCounter] = useState(0)
  const initialLook = useMemo(() => pickInitialMascot(seedCounter), [seedCounter])

  const [name, setName] = useState('')
  const [purpose, setPurpose] = useState('')
  const [avatar, setAvatar] = useState<BotAvatarType>(initialLook.avatar)
  const [color, setColor] = useState<string>(initialLook.color)
  const [runtime, setRuntime] = useState<BotRuntimeSelection>(DEFAULT_RUNTIME_SELECTION)
  const [template, setTemplate] = useState<BotTemplate | null>(null)
  const [keptSkills, setKeptSkills] = useState<Set<string>>(() => new Set())
  const [includeSchedules, setIncludeSchedules] = useState(true)
  const [templatesOpen, setTemplatesOpen] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [nameError, setNameError] = useState(false)
  const [dragActive, setDragActive] = useState(false)

  useEffect(() => {
    const node = dialogRef.current
    if (!node) return
    if (open) {
      if (!node.open) node.showModal()
      window.setTimeout(() => nameInputRef.current?.focus(), 20)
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
    setRuntime(DEFAULT_RUNTIME_SELECTION)
    setTemplate(null)
    setKeptSkills(new Set())
    setIncludeSchedules(true)
    setNameError(false)
    setDragActive(false)
    dragDepthRef.current = 0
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
        runtime,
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

  const handleDragEnter = (e: DragEvent<HTMLDialogElement>) => {
    if (!Array.from(e.dataTransfer.types).includes('Files')) return
    e.preventDefault()
    dragDepthRef.current += 1
    setDragActive(true)
  }

  const handleDragLeave = (e: DragEvent<HTMLDialogElement>) => {
    e.preventDefault()
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1)
    if (dragDepthRef.current === 0) setDragActive(false)
  }

  const handleDrop = (e: DragEvent<HTMLDialogElement>) => {
    e.preventDefault()
    dragDepthRef.current = 0
    setDragActive(false)
    const file = e.dataTransfer.files?.[0]
    if (!file) return
    readAvatarImageFile(file, (dataUrl) => {
      setAvatar({ kind: 'image', dataUrl })
    })
  }

  const handlePaste = (e: ClipboardEvent<HTMLDialogElement>) => {
    const item = Array.from(e.clipboardData.items).find((it) => it.type.startsWith('image/'))
    if (!item) return
    const file = item.getAsFile()
    if (!file) return
    e.preventDefault()
    readAvatarImageFile(file, (dataUrl) => {
      setAvatar({ kind: 'image', dataUrl })
    })
  }

  const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform)
  const submitKeys = isMac ? ['⌘', '↵'] : ['Ctrl', '↵']
  const showQuickPresets = !name.trim() && !purpose.trim() && !template

  if (!open) return null

  return (
    <>
      <dialog
        ref={dialogRef}
        className="kv-modal kv-bot-create-modal"
        style={{ ['--new-bot-band' as string]: color }}
        aria-label="新建 bot"
        onCancel={(e) => {
          e.preventDefault()
          handleClose()
        }}
        onClick={(e) => {
          if (e.target === e.currentTarget) handleClose()
        }}
        onDragEnter={handleDragEnter}
        onDragOver={(e) => {
          if (dragActive) e.preventDefault()
        }}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
        onPaste={handlePaste}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
            e.preventDefault()
            void submitCreate()
          }
        }}
      >
        <div className="kv-bot-create-band" aria-hidden="true" />

        {dragActive && (
          <div className="kv-bot-drop-overlay pointer-events-none absolute inset-2.5 z-30 flex flex-col items-center justify-center gap-2 rounded-2xl border-2 border-dashed border-[var(--accent)] bg-[var(--theme-surface)]/88 backdrop-blur-xs">
            <ImagePlus size={26} className="text-[var(--accent)]" />
            <span className="text-[13px] font-semibold text-[var(--text)]">
              松开即可设为专属头像
            </span>
          </div>
        )}

        {/* 标题行 */}
        <div className="relative z-10 flex shrink-0 items-center justify-between">
          <div className="flex items-center gap-2">
            <h2 className="text-[15px] font-semibold text-[var(--text)]">
              新建 bot
            </h2>
            {template && (
              <span className="kv-bot-pop rounded-full bg-[var(--theme-surface)]/85 px-2 py-0.5 text-[11px] font-medium text-[var(--text-muted)] ring-1 ring-[var(--theme-surface-border)]">
                模板 · {template.name}
              </span>
            )}
          </div>
          <IconButton size="sm" variant="ghost" label="关闭" onClick={handleClose}>
            <X size={15} />
          </IconButton>
        </div>

        <form onSubmit={handleFormSubmit} className="relative z-10 flex min-h-0 flex-1 flex-col gap-3">
          <div className="custom-scrollbar flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-0.5 pt-1">
            {/* 头像 + 名称 + 灵感快捷胶囊 */}
            <div className="flex items-start gap-3.5">
              <BotAvatarEditor
                avatar={avatar}
                color={color}
                size={64}
                disabled={submitting}
                onChange={(nextAvatar, nextColor) => {
                  setAvatar(nextAvatar)
                  setColor(nextColor)
                }}
              />
              <div className="min-w-0 flex-1 pt-1">
                <input
                  ref={nameInputRef}
                  type="text"
                  maxLength={64}
                  value={name}
                  placeholder="给它起个名字…"
                  aria-label="Bot 名称"
                  aria-invalid={nameError || undefined}
                  onChange={(e) => {
                    setName(e.target.value)
                    if (nameError && e.target.value.trim()) setNameError(false)
                  }}
                  className="kv-bot-name-bare-input"
                />
                {nameError ? (
                  <p role="alert" className="mt-1 text-[11.5px] font-medium text-red-500">
                    请先填写一个名称
                  </p>
                ) : showQuickPresets ? (
                  <div className="mt-1.5 flex flex-wrap items-center gap-1">
                    {QUICK_STARTER_PRESETS.map((preset) => (
                      <button
                        key={preset.name}
                        type="button"
                        onClick={() => {
                          setName(preset.name)
                          setPurpose(preset.purpose)
                          setAvatar({ kind: 'mascot', id: preset.mascot })
                          setColor(preset.color)
                          setNameError(false)
                        }}
                        className="rounded-full border border-[var(--theme-surface-border)] bg-[var(--theme-surface)]/80 px-2 py-0.5 text-[11px] text-[var(--text-muted)] transition-all duration-[var(--kv-dur-fast)] hover:border-[var(--accent)]/40 hover:bg-[var(--theme-surface)] hover:text-[var(--text)]"
                      >
                        {preset.name}
                      </button>
                    ))}
                  </div>
                ) : (
                  <p className="mt-0.5 text-[11.5px] text-[var(--text-muted)]">
                    拥有独立家目录、受守卫长期记忆与事项看板
                  </p>
                )}
              </div>
            </div>

            {/* 它是谁，负责做什么 */}
            <div className="space-y-1">
              <TextArea
                rows={3}
                value={purpose}
                onChange={setPurpose}
                placeholder="它是谁，负责做什么（留空也可直接创建，首轮对话会自动引导建档）"
              />
              {purpose.length >= 600 && (
                <p className="text-right text-[11px] tabular-nums text-[var(--text-muted)]">
                  {purpose.length} / 1000
                </p>
              )}
            </div>

            {/* 智能体与可选模型配置 */}
            <div className="rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)]/60 p-3">
              <BotRuntimeFields
                label="智能体"
                value={runtime}
                onChange={setRuntime}
                compact
              />
            </div>

            {/* 选用模板后的随附技能与默认关闭定时任务开关 */}
            {template && (template.skills.length > 0 || template.schedules.length > 0) && (
              <div className="kv-bot-card-in space-y-2.5 rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] p-3">
                <div className="flex items-center justify-between text-[11.5px] text-[var(--text-muted)]">
                  <span className="font-medium">来自模板「{template.name}」的随附配置</span>
                  <button
                    type="button"
                    onClick={() => setTemplate(null)}
                    className="rounded px-1.5 py-0.5 text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
                  >
                    清除模板标记
                  </button>
                </div>
                {template.skills.map((skill) => (
                  <div
                    key={skill.id}
                    className="flex items-center justify-between gap-2.5 rounded-lg bg-[var(--theme-surface)] px-2.5 py-2 text-[12px] ring-1 ring-[var(--theme-surface-border)]/70"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5 text-[var(--text)]">
                        <Sparkles size={13} className="shrink-0 text-blue-500" />
                        <span className="truncate font-mono font-medium">{skill.name}</span>
                      </div>
                      {skill.line && (
                        <p className="mt-0.5 truncate pl-[19px] text-[11px] text-[var(--text-muted)]">
                          {skill.line}
                        </p>
                      )}
                    </div>
                    <Toggle
                      ariaLabel={`启用技能 ${skill.name}`}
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
                  <div className="flex items-center justify-between gap-2.5 rounded-lg bg-[var(--theme-surface)] px-2.5 py-2 text-[12px] ring-1 ring-[var(--theme-surface-border)]/70">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5 text-[var(--text)]">
                        <Clock size={13} className="shrink-0 text-amber-500" />
                        <span className="truncate font-medium">
                          预置 {template.schedules.length} 项定时任务（默认关闭）
                        </span>
                      </div>
                      <p className="mt-0.5 truncate pl-[19px] text-[11px] text-[var(--text-muted)]">
                        {template.schedules.map((s) => `${s.whenLabel} · ${s.name}`).join('；')}
                      </p>
                    </div>
                    <Toggle
                      ariaLabel="创建预置定时任务"
                      checked={includeSchedules}
                      onChange={setIncludeSchedules}
                    />
                  </div>
                )}
              </div>
            )}
          </div>

          {/* 底部栏：模板 + 创建 ⌘↵ */}
          <div className="flex shrink-0 items-center justify-between gap-2 border-t border-[var(--theme-surface-border)] pt-3">
            <Button
              variant="ghost"
              size="sm"
              disabled={submitting}
              onClick={() => setTemplatesOpen(true)}
            >
              <LayoutGrid size={14} />
              <span>{template ? '更换模板' : '模板'}</span>
            </Button>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={submitting}
            >
              <span>{submitting ? '创建中…' : '创建'}</span>
              <KeyBadge>{submitKeys.join('')}</KeyBadge>
            </Button>
          </div>
        </form>
      </dialog>

      <BotTemplatesModal
        open={templatesOpen}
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
