import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react'
import { BadgeCheck, Clock, Compass, Eye, FileCheck2, MessageSquare, Sparkles, X } from 'lucide-react'
import { api } from '../../api/tauri'
import type { BotTemplate, BotTemplateCategory } from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { SearchInput } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import { BotAvatar } from './BotAvatar'
import { botErrorMessage } from './botsStore'

const CATEGORY_LABELS: Record<'all' | BotTemplateCategory, string> = {
  all: '全部',
  daily: '日常与效率',
  coding: '研发与项目',
  content: '内容与数据',
}

export function BotTemplatesModal({
  open,
  onClose,
  onSelectTemplate,
  onBlankWithQuery,
}: {
  open: boolean
  onClose: () => void
  onSelectTemplate: (template: BotTemplate) => void
  onBlankWithQuery?: (query: string) => void
}) {
  const dialogRef = useRef<HTMLDialogElement>(null)
  const [templates, setTemplates] = useState<BotTemplate[]>([])
  const [query, setQuery] = useState('')
  const [category, setCategory] = useState<'all' | BotTemplateCategory>('all')
  const [selectedId, setSelectedId] = useState<string | null>(null)

  useEffect(() => {
    const node = dialogRef.current
    if (!node) return
    if (open) {
      if (!node.open) node.showModal()
      void api
        .botsListTemplates()
        .then((list) => {
          setTemplates(list)
          if (list.length > 0) {
            setSelectedId((prev) => prev ?? list[0].id)
          }
        })
        .catch((err) => notifyError(botErrorMessage(err)))
    } else if (node.open) {
      node.close()
    }
  }, [open])

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    return templates.filter((tpl) => {
      if (category !== 'all' && tpl.category !== category) return false
      if (!q) return true
      return (
        tpl.name.toLowerCase().includes(q)
        || tpl.line.toLowerCase().includes(q)
        || tpl.purpose.toLowerCase().includes(q)
        || tpl.watches.toLowerCase().includes(q)
        || tpl.does.toLowerCase().includes(q)
      )
    })
  }, [templates, category, query])

  const activeTemplate = useMemo(
    () => filtered.find((t) => t.id === selectedId) ?? filtered[0] ?? null,
    [filtered, selectedId],
  )

  const handleKeyDown = (e: KeyboardEvent<HTMLDialogElement>) => {
    if (filtered.length === 0) return
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      const target = e.target as HTMLElement | null
      if (target && target.tagName === 'TEXTAREA') return
      e.preventDefault()
      const idx = filtered.findIndex((t) => t.id === activeTemplate?.id)
      const delta = e.key === 'ArrowDown' ? 1 : -1
      const nextIdx = (Math.max(0, idx) + delta + filtered.length) % filtered.length
      setSelectedId(filtered[nextIdx].id)
    } else if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && activeTemplate) {
      e.preventDefault()
      onSelectTemplate(activeTemplate)
    }
  }

  if (!open) return null

  return (
    <dialog
      ref={dialogRef}
      className="kv-modal kv-bot-templates-modal"
      aria-label="Bot 模板库"
      onKeyDown={handleKeyDown}
      onCancel={(e) => {
        e.preventDefault()
        onClose()
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose()
      }}
    >
      {/* 左侧栏：搜索 + 分类 + 模板列表 */}
      <div className="flex min-h-0 flex-col border-r border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)]">
        <div className="space-y-2.5 border-b border-[var(--theme-surface-border)] p-3.5">
          <div className="flex items-center justify-between">
            <span className="text-[13.5px] font-semibold text-[var(--text)]">
              选择数字员工模板
            </span>
            <span className="text-[11px] tabular-nums text-[var(--text-muted)]">
              {filtered.length} 款
            </span>
          </div>
          <SearchInput
            value={query}
            onChange={setQuery}
            clearLabel="清空搜索"
            placeholder="搜索模板职责…"
          />
          <div className="flex flex-wrap gap-1">
            {(['all', 'daily', 'coding', 'content'] as const).map((cat) => {
              const active = category === cat
              return (
                <button
                  key={cat}
                  type="button"
                  aria-pressed={active}
                  onClick={() => setCategory(cat)}
                  className={`rounded-full px-2.5 py-0.5 text-[11px] font-medium transition-all duration-[var(--kv-dur-fast)] ${
                    active
                      ? 'bg-[var(--text)] text-[var(--theme-surface)] shadow-2xs'
                      : 'border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
                  }`}
                >
                  {CATEGORY_LABELS[cat]}
                </button>
              )
            })}
          </div>
        </div>

        <div className="custom-scrollbar flex-1 space-y-1.5 overflow-y-auto p-2.5" role="listbox" aria-label="数字员工模板列表">
          {filtered.length === 0 ? (
            <div className="kv-bot-card-in flex flex-col items-center gap-2.5 px-4 py-10 text-center">
              <p className="text-[13px] font-medium text-[var(--text)]">
                没有匹配「{query.trim()}」的模板
              </p>
              <p className="text-[12px] leading-relaxed text-[var(--text-muted)]">
                可以直接创建一个空白数字员工，把你的需求填进职责框即可。
              </p>
              <div className="flex gap-2">
                {onBlankWithQuery && query.trim() && (
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() => {
                      onBlankWithQuery(query.trim())
                      onClose()
                    }}
                  >
                    用「{query.trim()}」直接创建
                  </Button>
                )}
                <Button size="sm" variant="ghost" onClick={() => setQuery('')}>
                  清空搜索
                </Button>
              </div>
            </div>
          ) : (
            filtered.map((tpl) => {
              const selected = activeTemplate?.id === tpl.id
              return (
                <div
                  key={tpl.id}
                  role="option"
                  aria-selected={selected}
                  onClick={() => setSelectedId(tpl.id)}
                  onDoubleClick={() => onSelectTemplate(tpl)}
                  className={`group flex cursor-pointer items-center gap-2.5 rounded-xl px-2.5 py-2 transition-all duration-[var(--kv-dur-fast)] ${
                    selected
                      ? 'bg-[var(--theme-surface)] shadow-xs ring-1 ring-[var(--accent)]/35'
                      : 'hover:bg-[var(--bg-hover)]'
                  }`}
                >
                  <BotAvatar
                    avatar={{ kind: 'mascot', id: tpl.mascot }}
                    color={tpl.color}
                    size={36}
                    className="transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] group-hover:scale-105"
                  />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate text-[13px] font-semibold text-[var(--text)]">
                        {tpl.name}
                      </span>
                      {tpl.skills.length > 0 && (
                        <Sparkles size={11} className="shrink-0 text-blue-500/80" />
                      )}
                    </div>
                    <div className="mt-0.5 truncate text-[11.5px] text-[var(--text-muted)]">
                      {tpl.line}
                    </div>
                  </div>
                </div>
              )
            })
          )}
        </div>
      </div>

      {/* 右侧详情预览区 */}
      <div
        className="relative flex min-h-0 flex-col overflow-hidden bg-[var(--theme-surface)]"
        style={{ ['--tpl-band' as string]: activeTemplate?.color ?? '#bae6fd' }}
      >
        <div className="kv-bot-template-band" aria-hidden="true" />

        <div className="relative z-10 flex items-start justify-between border-b border-[var(--theme-surface-border)] px-6 py-4">
          {activeTemplate ? (
            <div className="flex min-w-0 items-center gap-3.5">
              <div className="rounded-2xl shadow-[0_0_0_3px_var(--theme-surface)]">
                <BotAvatar
                  avatar={{ kind: 'mascot', id: activeTemplate.mascot }}
                  color={activeTemplate.color}
                  size={54}
                />
              </div>
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <h2 className="truncate text-[16.5px] font-semibold text-[var(--text)]">
                    {activeTemplate.name}
                  </h2>
                  <BadgeCheck size={15} className="shrink-0 text-blue-500" aria-label="内置精选模板" />
                </div>
                <p className="mt-0.5 text-[12px] text-[var(--text-muted)]">
                  {CATEGORY_LABELS[activeTemplate.category]} · 内置精选模板
                </p>
              </div>
            </div>
          ) : (
            <div />
          )}
          <IconButton size="sm" variant="ghost" label="关闭模板库" onClick={onClose}>
            <X size={15} />
          </IconButton>
        </div>

        {activeTemplate ? (
          <>
            <div
              key={activeTemplate.id}
              className="kv-bot-card-in custom-scrollbar relative z-10 flex-1 space-y-4 overflow-y-auto px-6 py-5"
            >
              <p className="text-[13.5px] leading-relaxed text-[var(--text)]">
                {activeTemplate.purpose}
              </p>

              {/* 三维职责速览卡片 */}
              {(activeTemplate.watches || activeTemplate.does || activeTemplate.reports) && (
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                  <div className="rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)]/70 p-2.5">
                    <div className="flex items-center gap-1 text-[11px] font-medium text-[var(--text-muted)]">
                      <Eye size={12} className="text-sky-500" />
                      <span>关注范围</span>
                    </div>
                    <p className="mt-1 text-[12px] leading-snug text-[var(--text)]">
                      {activeTemplate.watches}
                    </p>
                  </div>
                  <div className="rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)]/70 p-2.5">
                    <div className="flex items-center gap-1 text-[11px] font-medium text-[var(--text-muted)]">
                      <Compass size={12} className="text-emerald-600" />
                      <span>执行方式</span>
                    </div>
                    <p className="mt-1 text-[12px] leading-snug text-[var(--text)]">
                      {activeTemplate.does}
                    </p>
                  </div>
                  <div className="rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)]/70 p-2.5">
                    <div className="flex items-center gap-1 text-[11px] font-medium text-[var(--text-muted)]">
                      <FileCheck2 size={12} className="text-violet-500" />
                      <span>交付形态</span>
                    </div>
                    <p className="mt-1 text-[12px] leading-snug text-[var(--text)]">
                      {activeTemplate.reports}
                    </p>
                  </div>
                </div>
              )}

              {/* 拟真对话效果预览 */}
              <section className="rounded-2xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] p-3.5">
                <div className="mb-2.5 flex items-center gap-1.5 text-[11.5px] text-[var(--text-muted)]">
                  <MessageSquare size={12.5} />
                  <span className="font-medium text-[var(--text)]">
                    {activeTemplate.name}
                  </span>
                  <span>在主对话中的真实汇报示例</span>
                </div>
                <div className="space-y-2">
                  {activeTemplate.examples.map((ex, idx) => (
                    <div key={idx} className="flex items-start gap-2.5">
                      <BotAvatar
                        avatar={{ kind: 'mascot', id: activeTemplate.mascot }}
                        color={activeTemplate.color}
                        size={24}
                        roundedFull
                        className="mt-0.5"
                      />
                      <div className="min-w-0 flex-1 rounded-2xl rounded-tl-sm border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-3 py-2 text-[12.5px] leading-relaxed text-[var(--text)] shadow-2xs">
                        {ex}
                      </div>
                    </div>
                  ))}
                </div>
              </section>

              {/* 首次对话会先做什么 */}
              <section className="rounded-xl border border-[var(--theme-surface-border)]/80 bg-[var(--theme-surface)] px-3.5 py-2.5">
                <h3 className="text-[11.5px] font-medium text-[var(--text-muted)]">创建后首轮交互</h3>
                <p className="mt-1 text-[12.5px] leading-relaxed text-[var(--text)]">
                  {activeTemplate.firstChat}
                </p>
              </section>

              {/* 随附技能与预置定时任务 */}
              {(activeTemplate.skills.length > 0 || activeTemplate.schedules.length > 0) && (
                <section className="space-y-2">
                  <h3 className="text-[11.5px] font-medium text-[var(--text-muted)]">
                    随附配置（定时任务默认关闭，聊清楚后再开启）
                  </h3>
                  <ul className="divide-y divide-[var(--theme-surface-border)] rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-3.5">
                    {activeTemplate.skills.map((skill) => (
                      <li key={skill.id} className="flex items-start justify-between gap-3 py-2.5">
                        <div className="flex items-start gap-2.5">
                          <Sparkles size={14} className="mt-0.5 shrink-0 text-blue-500" />
                          <div>
                            <div className="font-mono text-[12px] font-medium text-[var(--text)]">
                              {skill.name}
                            </div>
                            <div className="text-[11.5px] text-[var(--text-muted)]">{skill.line}</div>
                          </div>
                        </div>
                        <span className="shrink-0 rounded-full bg-blue-500/10 px-2 py-0.5 text-[10.5px] font-medium text-blue-700 dark:text-blue-300">
                          专属技能
                        </span>
                      </li>
                    ))}
                    {activeTemplate.schedules.map((sched) => (
                      <li key={sched.id} className="flex items-start justify-between gap-3 py-2.5">
                        <div className="flex items-start gap-2.5">
                          <Clock size={14} className="mt-0.5 shrink-0 text-amber-500" />
                          <div>
                            <div className="text-[12.5px] font-medium text-[var(--text)]">
                              {sched.whenLabel} · {sched.name}
                            </div>
                            <div className="text-[11.5px] text-[var(--text-muted)]">{sched.whatLabel}</div>
                          </div>
                        </div>
                        <span className="shrink-0 rounded-full bg-[var(--theme-surface-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--text-muted)] ring-1 ring-[var(--theme-surface-border)]">
                          默认关闭
                        </span>
                      </li>
                    ))}
                  </ul>
                </section>
              )}
            </div>

            <div className="relative z-10 flex items-center justify-end gap-2 border-t border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-6 py-3.5">
              <Button variant="ghost" onClick={onClose}>
                取消
              </Button>
              <Button variant="primary" onClick={() => onSelectTemplate(activeTemplate)}>
                使用此模板…
              </Button>
            </div>
          </>
        ) : null}
      </div>
    </dialog>
  )
}
