import { useEffect, useMemo, useRef, useState } from 'react'
import { BadgeCheck, Clock, Sparkles, X } from 'lucide-react'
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
        tpl.name.toLowerCase().includes(q) ||
        tpl.line.toLowerCase().includes(q) ||
        tpl.purpose.toLowerCase().includes(q)
      )
    })
  }, [templates, category, query])

  const activeTemplate = useMemo(
    () => filtered.find((t) => t.id === selectedId) ?? filtered[0] ?? null,
    [filtered, selectedId],
  )

  if (!open) return null

  return (
    <dialog
      ref={dialogRef}
      className="kv-modal kv-bot-templates-modal"
      aria-label="Bot 模板库"
      onCancel={(e) => {
        e.preventDefault()
        onClose()
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose()
      }}
    >
      {/* 左侧栏：搜索 + 分类 + 模板列表 */}
      <div className="flex min-h-0 flex-col border-r border-neutral-200/80 bg-neutral-50/60 dark:border-neutral-800 dark:bg-neutral-900/50">
        <div className="space-y-2.5 border-b border-neutral-200/70 p-3 dark:border-neutral-800">
          <div className="flex items-center justify-between">
            <span className="text-[13px] font-semibold text-neutral-900 dark:text-neutral-100">
              选择数字员工模板
            </span>
          </div>
          <SearchInput
            value={query}
            onChange={setQuery}
            clearLabel="清空搜索"
            placeholder="搜索模板职责…"
          />
          <div className="flex flex-wrap gap-1">
            {(['all', 'daily', 'coding', 'content'] as const).map((cat) => (
              <button
                key={cat}
                type="button"
                onClick={() => setCategory(cat)}
                className={`rounded-full px-2.5 py-0.5 text-[11px] font-medium transition-colors ${
                  category === cat
                    ? 'bg-neutral-900 text-white dark:bg-neutral-100 dark:text-neutral-900'
                    : 'bg-neutral-200/60 text-neutral-600 hover:bg-neutral-200 dark:bg-neutral-800 dark:text-neutral-400'
                }`}
              >
                {CATEGORY_LABELS[cat]}
              </button>
            ))}
          </div>
        </div>

        <div className="custom-scrollbar flex-1 space-y-1 overflow-y-auto p-2">
          {filtered.length === 0 ? (
            <div className="flex flex-col items-center gap-2.5 px-4 py-10 text-center">
              <p className="text-[13px] font-medium text-neutral-700 dark:text-neutral-300">
                没有匹配「{query.trim()}」的模板
              </p>
              <p className="text-[12px] text-neutral-500">
                可以直接创建一个空白数字员工，把你的需求填进职责框即可。
              </p>
              <div className="flex gap-2">
                {onBlankWithQuery && query.trim() && (
                  <Button
                    size="sm"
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
                  className={`group flex cursor-pointer items-center gap-2.5 rounded-xl px-2.5 py-2 transition-colors ${
                    selected
                      ? 'bg-white shadow-2xs ring-1 ring-neutral-200/90 dark:bg-neutral-800 dark:ring-neutral-700'
                      : 'hover:bg-neutral-200/45 dark:hover:bg-neutral-800/50'
                  }`}
                >
                  <BotAvatar
                    avatar={{ kind: 'mascot', id: tpl.mascot }}
                    color={tpl.color}
                    size={34}
                  />
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-[13px] font-medium text-neutral-900 dark:text-neutral-100">
                      {tpl.name}
                    </div>
                    <div className="truncate text-[11.5px] text-neutral-500">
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
      <div className="flex min-h-0 flex-col bg-white dark:bg-neutral-900">
        <div className="flex items-start justify-between border-b border-neutral-200/70 px-6 py-4 dark:border-neutral-800">
          {activeTemplate ? (
            <div className="flex min-w-0 items-center gap-3.5">
              <BotAvatar
                avatar={{ kind: 'mascot', id: activeTemplate.mascot }}
                color={activeTemplate.color}
                size={52}
              />
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <h2 className="truncate text-[16px] font-semibold text-neutral-900 dark:text-neutral-100">
                    {activeTemplate.name}
                  </h2>
                  <BadgeCheck size={15} className="shrink-0 text-blue-500" aria-label="内置精选模板" />
                </div>
                <p className="mt-0.5 text-[12px] text-neutral-500">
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
            <div className="custom-scrollbar flex-1 space-y-5 overflow-y-auto px-6 py-5">
              <p className="text-[13.5px] leading-relaxed text-neutral-700 dark:text-neutral-200">
                {activeTemplate.purpose}
              </p>

              {/* 对话效果预览 */}
              <section className="rounded-xl border border-neutral-200/80 bg-neutral-50/75 p-3.5 dark:border-neutral-800 dark:bg-neutral-800/40">
                <div className="mb-2 flex items-center gap-1.5 text-[11.5px] text-neutral-500">
                  <BotAvatar
                    avatar={{ kind: 'mascot', id: activeTemplate.mascot }}
                    color={activeTemplate.color}
                    size={18}
                  />
                  <span className="font-medium text-neutral-800 dark:text-neutral-200">
                    {activeTemplate.name}
                  </span>
                  <span>在主对话中的汇报示例</span>
                </div>
                <div className="space-y-1.5 text-[12.5px] leading-relaxed text-neutral-700 dark:text-neutral-200">
                  {activeTemplate.examples.map((ex, idx) => (
                    <p key={idx}>• {ex}</p>
                  ))}
                </div>
              </section>

              {/* 首次对话会先做什么 */}
              <section className="space-y-1">
                <h3 className="text-[12px] font-medium text-neutral-500">创建后首轮交互</h3>
                <p className="text-[13px] leading-relaxed text-neutral-800 dark:text-neutral-200">
                  {activeTemplate.firstChat}
                </p>
              </section>

              {/* 随附技能与预置定时任务 */}
              {(activeTemplate.skills.length > 0 || activeTemplate.schedules.length > 0) && (
                <section className="space-y-2">
                  <h3 className="text-[12px] font-medium text-neutral-500">
                    随附配置（定时任务默认关闭，聊清楚后再开启）
                  </h3>
                  <ul className="divide-y divide-neutral-200/70 rounded-xl border border-neutral-200/80 px-3.5 dark:divide-neutral-800 dark:border-neutral-800">
                    {activeTemplate.skills.map((skill) => (
                      <li key={skill.id} className="flex items-start justify-between gap-3 py-2.5">
                        <div className="flex items-start gap-2.5">
                          <Sparkles size={14} className="mt-0.5 shrink-0 text-blue-500" />
                          <div>
                            <div className="font-mono text-[12px] font-medium text-neutral-900 dark:text-neutral-100">
                              {skill.name}
                            </div>
                            <div className="text-[11.5px] text-neutral-500">{skill.line}</div>
                          </div>
                        </div>
                        <span className="shrink-0 text-[11px] text-neutral-400">专属技能</span>
                      </li>
                    ))}
                    {activeTemplate.schedules.map((sched) => (
                      <li key={sched.id} className="flex items-start justify-between gap-3 py-2.5">
                        <div className="flex items-start gap-2.5">
                          <Clock size={14} className="mt-0.5 shrink-0 text-amber-500" />
                          <div>
                            <div className="text-[12.5px] font-medium text-neutral-900 dark:text-neutral-100">
                              {sched.whenLabel} · {sched.name}
                            </div>
                            <div className="text-[11.5px] text-neutral-500">{sched.whatLabel}</div>
                          </div>
                        </div>
                        <span className="shrink-0 rounded-full bg-neutral-100 px-2 py-0.5 text-[11px] text-neutral-500 dark:bg-neutral-800">
                          默认关闭
                        </span>
                      </li>
                    ))}
                  </ul>
                </section>
              )}
            </div>

            <div className="flex items-center justify-end gap-2 border-t border-neutral-200/70 px-6 py-3.5 dark:border-neutral-800">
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
