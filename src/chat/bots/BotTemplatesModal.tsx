import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react'
import { BadgeCheck, Clock, Compass, Eye, FileCheck2, Sparkles, X } from 'lucide-react'
import { api } from '../../api/tauri'
import type { BotTemplate, BotTemplateCategory } from '../../api/botContracts'
import { Button, IconButton } from '../../components/Button'
import { SearchInput } from '../../settings/public/controls'
import { notifyError } from '../../components/appNoticeStore'
import { BotAvatar } from './BotAvatar'
import { botErrorMessage, resolveBotInkColor } from './botsStore'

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
      {/* 左侧目录栏：无框化分类标签与列表项 */}
      <div className="flex min-h-0 flex-col border-r border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)]">
        <div className="space-y-2.5 px-3.5 pb-2.5 pt-3.5">
          <div className="flex items-center justify-between">
            <span className="text-[13px] font-semibold text-[var(--text)]">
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
                  className={`rounded-md px-2 py-1 text-[11.5px] transition-colors duration-[var(--kv-dur-fast)] ${
                    active
                      ? 'bg-[var(--theme-surface-active)] font-medium text-[var(--text)]'
                      : 'text-[var(--text-muted)] hover:bg-[var(--bg-hover)] hover:text-[var(--text)]'
                  }`}
                >
                  {CATEGORY_LABELS[cat]}
                </button>
              )
            })}
          </div>
        </div>

        <div
          className="custom-scrollbar flex-1 space-y-0.5 overflow-y-auto px-2 pb-3"
          role="listbox"
          aria-label="数字员工模板列表"
        >
          {filtered.length === 0 ? (
            <div className="flex flex-col items-center gap-2.5 px-4 py-10 text-center">
              <p className="text-[13px] font-medium text-[var(--text)]">
                没有匹配「{query.trim()}」的模板
              </p>
              <p className="text-[12px] leading-relaxed text-[var(--text-muted)]">
                可以直接创建一个空白数字员工，把你的需求填进职责说明即可。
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
                  className={`group flex cursor-pointer items-center gap-2.5 rounded-lg px-2.5 py-2 transition-colors duration-[var(--kv-dur-fast)] ${
                    selected
                      ? 'bg-[var(--theme-surface-active)]'
                      : 'hover:bg-[var(--bg-hover)]'
                  }`}
                >
                  <BotAvatar
                    avatar={{ kind: 'mascot', id: tpl.mascot }}
                    color={tpl.color}
                    size={34}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-[13px] font-medium text-[var(--text)]">
                      {tpl.name}
                    </div>
                    <div className="truncate text-[11.5px] text-[var(--text-muted)]">
                      {tpl.line}
                    </div>
                  </div>
                </div>
              )
            })
          )}
        </div>
      </div>

      {/* 右侧详情预览区：呼吸感排版 + 单层柔和底块，彻底取消盒中盒 */}
      <div
        className="relative flex min-h-0 flex-col overflow-hidden bg-[var(--theme-surface)]"
        style={{
          ['--tpl-band' as string]: resolveBotInkColor(
            activeTemplate?.color,
            activeTemplate?.mascot,
          ),
        }}
      >
        <div className="kv-bot-template-band" aria-hidden="true" />

        <div className="relative z-10 flex items-start justify-between px-6 pb-3 pt-5">
          {activeTemplate ? (
            <div className="flex min-w-0 items-center gap-3.5">
              <BotAvatar
                avatar={{ kind: 'mascot', id: activeTemplate.mascot }}
                color={activeTemplate.color}
                size={52}
              />
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <h2 className="truncate text-[17px] font-semibold text-[var(--text)]">
                    {activeTemplate.name}
                  </h2>
                  <BadgeCheck size={15} className="shrink-0 text-blue-500" aria-label="内置精选模板" />
                </div>
                <p className="mt-0.5 text-[12px] text-[var(--text-muted)]">
                  {CATEGORY_LABELS[activeTemplate.category]}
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
              className="kv-bot-card-in custom-scrollbar relative z-10 flex-1 space-y-5 overflow-y-auto px-6 pb-6 pt-1"
            >
              <p className="text-[13.5px] leading-relaxed text-[var(--text)]">
                {activeTemplate.purpose}
              </p>

              {/* 关注 / 执行 / 交付：扁平分割行，不再放三个小方框 */}
              {(activeTemplate.watches || activeTemplate.does || activeTemplate.reports) && (
                <div className="divide-y divide-[var(--theme-surface-border)]/60 border-y border-[var(--theme-surface-border)]/60 text-[12.5px]">
                  <div className="grid grid-cols-[84px_minmax(0,1fr)] items-baseline gap-3 py-2.5">
                    <span className="inline-flex items-center gap-1.5 text-[12px] text-[var(--text-muted)]">
                      <Eye size={13} className="shrink-0" />
                      <span>关注范围</span>
                    </span>
                    <span className="text-[var(--text)]">{activeTemplate.watches}</span>
                  </div>
                  <div className="grid grid-cols-[84px_minmax(0,1fr)] items-baseline gap-3 py-2.5">
                    <span className="inline-flex items-center gap-1.5 text-[12px] text-[var(--text-muted)]">
                      <Compass size={13} className="shrink-0" />
                      <span>执行方式</span>
                    </span>
                    <span className="text-[var(--text)]">{activeTemplate.does}</span>
                  </div>
                  <div className="grid grid-cols-[84px_minmax(0,1fr)] items-baseline gap-3 py-2.5">
                    <span className="inline-flex items-center gap-1.5 text-[12px] text-[var(--text-muted)]">
                      <FileCheck2 size={13} className="shrink-0" />
                      <span>交付形态</span>
                    </span>
                    <span className="text-[var(--text)]">{activeTemplate.reports}</span>
                  </div>
                </div>
              )}

              {/* 真实汇报示例：单层无框柔和底块，内部不再套气泡框 */}
              {activeTemplate.examples.length > 0 && (
                <section className="space-y-2">
                  <h3 className="text-[11.5px] font-medium text-[var(--text-muted)]">
                    主对话汇报示例
                  </h3>
                  {activeTemplate.examples.map((ex, idx) => (
                    <div
                      key={idx}
                      className="rounded-lg bg-[var(--theme-surface-soft)] px-3.5 py-3"
                    >
                      <div className="flex items-center gap-2 text-[12px]">
                        <BotAvatar
                          avatar={{ kind: 'mascot', id: activeTemplate.mascot }}
                          color={activeTemplate.color}
                          size={18}
                        />
                        <span className="font-medium text-[var(--text)]">
                          {activeTemplate.name}
                        </span>
                      </div>
                      <p className="mt-1.5 text-[13px] leading-relaxed text-[var(--text)]">
                        {ex}
                      </p>
                    </div>
                  ))}
                </section>
              )}

              {/* 首轮交互：纯排版段落 */}
              <section className="space-y-1">
                <h3 className="text-[11.5px] font-medium text-[var(--text-muted)]">
                  创建后首轮交互
                </h3>
                <p className="text-[13px] leading-relaxed text-[var(--text)]">
                  {activeTemplate.firstChat}
                </p>
              </section>

              {/* 随附技能与定时任务：纯分割行列表，零外框 */}
              {(activeTemplate.skills.length > 0 || activeTemplate.schedules.length > 0) && (
                <section className="space-y-1.5">
                  <h3 className="text-[11.5px] font-medium text-[var(--text-muted)]">
                    随附配置
                  </h3>
                  <ul className="divide-y divide-[var(--theme-surface-border)]/60">
                    {activeTemplate.skills.map((skill) => (
                      <li
                        key={skill.id}
                        className="grid grid-cols-[16px_minmax(0,1fr)_auto] items-start gap-x-2.5 py-2 text-[12.5px]"
                      >
                        <Sparkles size={14} className="mt-0.5 text-[var(--text-muted)]" />
                        <div className="min-w-0">
                          <span className="block font-mono text-[12px] text-[var(--text)]">
                            {skill.name}
                          </span>
                          <span className="block text-[11.5px] text-[var(--text-muted)]">
                            {skill.line}
                          </span>
                        </div>
                        <span className="text-[11.5px] text-[var(--text-muted)]">技能</span>
                      </li>
                    ))}
                    {activeTemplate.schedules.map((sch) => (
                      <li
                        key={sch.id}
                        className="grid grid-cols-[16px_minmax(0,1fr)_auto] items-start gap-x-2.5 py-2 text-[12.5px]"
                      >
                        <Clock size={14} className="mt-0.5 text-[var(--text-muted)]" />
                        <div className="min-w-0">
                          <span className="block text-[var(--text)]">
                            {sch.whenLabel} · {sch.name}
                          </span>
                          <span className="block text-[11.5px] text-[var(--text-muted)]">
                            {sch.whatLabel}
                          </span>
                        </div>
                        <span className="text-[11.5px] text-[var(--text-muted)]">默认关闭</span>
                      </li>
                    ))}
                  </ul>
                </section>
              )}
            </div>

            <div className="relative z-10 flex shrink-0 items-center justify-end gap-2 border-t border-[var(--theme-surface-border)] bg-[var(--theme-surface)] px-6 py-3">
              <Button variant="ghost" size="sm" onClick={onClose}>
                取消
              </Button>
              <Button
                variant="primary"
                size="sm"
                onClick={() => onSelectTemplate(activeTemplate)}
              >
                使用此模板…
              </Button>
            </div>
          </>
        ) : null}
      </div>
    </dialog>
  )
}
