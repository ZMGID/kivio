import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
  type FormEvent,
} from 'react'
import { Clock, ImagePlus, LayoutGrid, Library, Sparkles, X } from 'lucide-react'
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
import { kbListLibraries, type KnowledgeLibrary } from '../knowledgeBase'
import { BotAvatarEditor } from './BotAvatar'
import { readAvatarImageFile } from './botAvatarUtils'
import { BotRuntimeFields } from './BotRuntimeFields'
import { BotTemplatesModal } from './BotTemplatesModal'
import { botErrorMessage, botUsingLook, resolveBotInkColor, suggestBotLook, useBotsSnapshot } from './botsStore'
import './bots.css'

const DEFAULT_RUNTIME_SELECTION: BotRuntimeSelection = {
  followDefault: true,
  agentRuntime: { kind: 'builtin' },
  providerId: null,
  model: null,
  thinkingLevel: null,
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
  const { bots } = useBotsSnapshot()
  const [name, setName] = useState('')
  const [purpose, setPurpose] = useState('')
  const [chosenLook, setChosenLook] = useState<{ avatar: BotAvatarType; color: string }>()
  const [runtime, setRuntime] = useState<BotRuntimeSelection>(DEFAULT_RUNTIME_SELECTION)
  const [template, setTemplate] = useState<BotTemplate | null>(null)
  const initialLook = useMemo(() => suggestBotLook(bots, template ? {
    avatar: { kind: 'mascot', id: template.mascot }, color: template.color,
  } : undefined), [bots, template])
  const { avatar, color } = chosenLook ?? initialLook
  const [keptSkills, setKeptSkills] = useState<Set<string>>(() => new Set())
  const [includeSchedules, setIncludeSchedules] = useState(true)
  const [libraries, setLibraries] = useState<KnowledgeLibrary[]>([])
  const [selectedKbIds, setSelectedKbIds] = useState<Set<string>>(() => new Set())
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

  useEffect(() => {
    if (!open) return
    let cancelled = false
    void kbListLibraries()
      .then((items) => {
        if (!cancelled) setLibraries(items)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [open])

  const resetForm = () => {
    setName('')
    setPurpose('')
    setChosenLook(undefined)
    setRuntime(DEFAULT_RUNTIME_SELECTION)
    setTemplate(null)
    setKeptSkills(new Set())
    setIncludeSchedules(true)
    setSelectedKbIds(new Set())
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
    setChosenLook(undefined)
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
    const conflict = botUsingLook(bots, { avatar, color })
    if (conflict) {
      notifyError(`「${conflict.name}」正在使用这个头像，请换一个。`)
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
        knowledgeBaseIds: selectedKbIds.size > 0 ? [...selectedKbIds] : null,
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
      setChosenLook({ avatar: { kind: 'image', dataUrl }, color })
    })
  }

  const handlePaste = (e: ClipboardEvent<HTMLDialogElement>) => {
    const item = Array.from(e.clipboardData.items).find((it) => it.type.startsWith('image/'))
    if (!item) return
    const file = item.getAsFile()
    if (!file) return
    e.preventDefault()
    readAvatarImageFile(file, (dataUrl) => {
      setChosenLook({ avatar: { kind: 'image', dataUrl }, color })
    })
  }

  const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform)
  const submitKeys = isMac ? ['⌘', '↵'] : ['Ctrl', '↵']

  if (!open) return null

  return (
    <>
      <dialog
        ref={dialogRef}
        className="kv-modal kv-bot-create-modal"
        style={{
          ['--new-bot-band' as string]: resolveBotInkColor(
            color,
            avatar.kind === 'mascot' ? avatar.id : null,
          ),
        }}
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
          <div className="kv-bot-drop-overlay pointer-events-none absolute inset-3 z-30 flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-[var(--accent)] bg-[var(--theme-surface)]/92 backdrop-blur-xs">
            <ImagePlus size={24} className="text-[var(--accent)]" />
            <span className="text-[13px] font-medium text-[var(--text)]">
              松开即可设为专属头像
            </span>
          </div>
        )}

        {/* 简洁顶栏 */}
        <div className="relative z-10 flex shrink-0 items-center justify-between">
          <h2 className="text-[14px] font-semibold text-[var(--text)]">新建 bot</h2>
          <IconButton size="sm" variant="ghost" label="关闭" onClick={handleClose}>
            <X size={15} />
          </IconButton>
        </div>

        <form onSubmit={handleFormSubmit} className="relative z-10 flex min-h-0 flex-1 flex-col gap-4">
          <div className="custom-scrollbar -mx-2 flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-2 pt-1">
            {/* 头像 + 纯净无框大字名称 */}
            <div className="flex items-center gap-3.5">
              <BotAvatarEditor
                avatar={avatar}
                color={color}
                size={60}
                disabled={submitting}
                onChange={(nextAvatar, nextColor) => {
                  setChosenLook({ avatar: nextAvatar, color: nextColor })
                }}
              />
              <div className="min-w-0 flex-1">
                <input
                  ref={nameInputRef}
                  type="text"
                  maxLength={64}
                  value={name}
                  placeholder="给它起个名字…"
                  aria-label="Bot 名称"
                  aria-invalid={nameError || undefined}
                  autoComplete="off"
                  spellCheck={false}
                  onChange={(e) => {
                    setName(e.target.value)
                    if (nameError && e.target.value.trim()) setNameError(false)
                  }}
                  className="kv-bot-name-bare-input"
                />
                {nameError ? (
                  <p role="alert" className="mt-1 text-[11.5px] font-medium text-[var(--danger)]">
                    请先填写名称
                  </p>
                ) : (
                  <p className="mt-1 truncate text-[12px] text-[var(--text-muted)]">
                    {template
                      ? `基于「${template.name}」模板 · 可随时自由修改`
                      : '独立家目录与长期记忆，首轮对话自动建档'}
                  </p>
                )}
              </div>
            </div>

            {/* 职责说明（单层原生输入框，不再外包卡片） */}
            <div className="space-y-1">
              <TextArea
                rows={3}
                maxRows={7}
                value={purpose}
                onChange={setPurpose}
                placeholder="它是谁，负责做什么（留空也可直接创建）"
              />
              {purpose.length >= 600 && (
                <p className="text-right text-[11px] tabular-nums text-[var(--text-muted)]">
                  {purpose.length} / 1000
                </p>
              )}
            </div>

            {/* 智能体与模型（直接平铺在画布上，彻底去除外层套娃框） */}
            <BotRuntimeFields
              label="智能体"
              value={runtime}
              onChange={setRuntime}
              compact
            />

            {/* 关联知识库（仅当本机已有知识库时展示，零套娃平铺行） */}
            {libraries.length > 0 && (
              <div className="space-y-1.5 border-t border-[var(--theme-surface-border)] pt-3.5">
                <div className="flex items-center justify-between text-[11.5px] text-[var(--text-muted)]">
                  <span>挂载知识库</span>
                  {selectedKbIds.size > 0 && (
                    <span className="tabular-nums">已选 {selectedKbIds.size} 个</span>
                  )}
                </div>
                <div className="custom-scrollbar max-h-36 divide-y divide-[var(--theme-surface-border)]/60 overflow-y-auto">
                  {libraries.map((lib) => (
                    <div
                      key={lib.id}
                      className="flex items-center justify-between gap-3 py-2 text-[12.5px]"
                    >
                      <div className="flex min-w-0 items-center gap-2">
                        <Library size={13.5} className="shrink-0 text-[var(--text-muted)]" />
                        <span className="truncate text-[var(--text)]">{lib.name}</span>
                        <span className="shrink-0 text-[11.5px] tabular-nums text-[var(--text-muted)]">
                          · {lib.docCount} 篇
                        </span>
                      </div>
                      <Toggle
                        ariaLabel={`挂载知识库 ${lib.name}`}
                        checked={selectedKbIds.has(lib.id)}
                        onChange={(checked) => {
                          setSelectedKbIds((prev) => {
                            const next = new Set(prev)
                            if (checked) next.add(lib.id)
                            else next.delete(lib.id)
                            return next
                          })
                        }}
                      />
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* 模板随附项：扁平分割行，零卡片嵌套 */}
            {template && (template.skills.length > 0 || template.schedules.length > 0) && (
              <div className="space-y-2 border-t border-[var(--theme-surface-border)] pt-3.5">
                <div className="flex items-center justify-between text-[11.5px] text-[var(--text-muted)]">
                  <span>随附配置</span>
                  <button
                    type="button"
                    onClick={() => setTemplate(null)}
                    className="text-[var(--text-muted)] transition-colors hover:text-[var(--text)]"
                  >
                    清除模板
                  </button>
                </div>

                <div className="divide-y divide-[var(--theme-surface-border)]/60">
                  {template.skills.map((skill) => (
                    <div
                      key={skill.id}
                      className="flex items-center justify-between gap-3 py-2 text-[12.5px]"
                    >
                      <div className="flex min-w-0 items-center gap-2">
                        <Sparkles size={13.5} className="shrink-0 text-[var(--text-muted)]" />
                        <span className="shrink-0 font-mono text-[12px] text-[var(--text)]">
                          {skill.name}
                        </span>
                        {skill.line && (
                          <span className="truncate text-[11.5px] text-[var(--text-muted)]">
                            · {skill.line}
                          </span>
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
                    <div className="flex items-center justify-between gap-3 py-2 text-[12.5px]">
                      <div className="flex min-w-0 items-center gap-2">
                        <Clock size={13.5} className="shrink-0 text-[var(--text-muted)]" />
                        <span className="truncate text-[var(--text)]">
                          预置 {template.schedules.length} 项定时任务（默认关闭）
                        </span>
                      </div>
                      <Toggle
                        ariaLabel="创建预置定时任务"
                        checked={includeSchedules}
                        onChange={setIncludeSchedules}
                      />
                    </div>
                  )}
                </div>
              </div>
            )}
          </div>

          {/* 底部动作行 */}
          <div className="flex shrink-0 items-center justify-between gap-2 pt-1">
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
