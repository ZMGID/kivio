import { useId, type KeyboardEvent } from 'react'
import { AlertTriangle, ShieldQuestion } from 'lucide-react'
import { Button } from '../components/Button'
import { useT } from '../components/i18n'

export type ApprovalAction = {
  label: string
  onSelect: () => void
  disabled?: boolean
  /** 主动作，额外响应 Ctrl/Cmd+Enter。 */
  primary?: boolean
  /** 按钮上跟在序号后的补充提示（如 `Ctrl+↵`）。 */
  hint?: string
}

interface ApprovalCardProps {
  title: string
  subtitle?: string
  /** 安全提醒（如外部 CLI 的 Allow Always 高危警告）。 */
  warning?: string
  /** 代码块正文（文件完整路径 / 命令）。 */
  detail?: string
  /** 第一项当作「拒绝」：靠左摆放，并绑定 Esc。 */
  actions: ApprovalAction[]
  error?: string
}

export function ApprovalCard({ title, subtitle, warning, detail, actions, error }: ApprovalCardProps) {
  const t = useT()
  const titleId = useId()
  const [deny, ...rest] = actions

  function handleKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const { currentTarget, target, key, ctrlKey, metaKey } = event
    if (event.defaultPrevented || event.nativeEvent.isComposing || event.repeat || event.altKey || event.shiftKey) return
    if (!(target instanceof HTMLElement) || !currentTarget.contains(target) ||
      !currentTarget.contains(currentTarget.ownerDocument.activeElement) || target.isContentEditable ||
      target.closest('input, textarea, select, [role="textbox"], [role="combobox"]')) return

    let action: ApprovalAction | undefined
    if (ctrlKey || metaKey) {
      if (key === 'Enter') action = actions.find(candidate => candidate.primary && !candidate.disabled)
    } else if (key === 'Escape') {
      action = deny
    } else if (/^[1-9]$/.test(key)) {
      action = actions[Number(key) - 1]
    }
    if (!action || action.disabled) return
    event.preventDefault()
    event.stopPropagation()
    action.onSelect()
  }

  return (
    <div role="group" aria-labelledby={titleId} onKeyDown={handleKeyDown} className="not-prose mx-auto mb-2 w-full rounded-md border border-neutral-200/70 bg-[var(--theme-surface)]/90 px-3 py-2.5 text-[12px] leading-5 text-neutral-700 [overflow-wrap:anywhere] shadow-[0_10px_28px_-26px_rgba(0,0,0,0.45),0_1px_2px_rgba(0,0,0,0.035)]">
      <div className="flex items-start gap-2">
        <ShieldQuestion size={16} className="mt-0.5 shrink-0 text-accent" />
        <div className="min-w-0 flex-1">
          <div id={titleId} className="text-[13px] font-semibold text-neutral-900">
            {title}
          </div>
          {subtitle && (
            <div className="mt-0.5 text-[12px] text-neutral-500">
              {subtitle}
            </div>
          )}
        </div>
      </div>
      {warning && (
        <div role="note" className="mt-2 flex items-start gap-1.5 rounded-md border border-warning/30 bg-warning/10 px-2.5 py-1.5 text-[11px] leading-5 text-warning">
          <AlertTriangle size={13} className="mt-0.5 shrink-0" aria-hidden />
          <div className="min-w-0 flex-1">
            <span className="font-medium">{t.approvalSecurityWarning}：</span>
            <span>{warning}</span>
          </div>
        </div>
      )}
      {detail && (
        <pre tabIndex={0} role="region" aria-labelledby={titleId} className="custom-scrollbar mt-2 max-h-40 overflow-x-hidden overflow-y-auto whitespace-pre-wrap rounded-md bg-neutral-100 px-2.5 py-2 text-[11px] leading-relaxed text-neutral-700 focus-visible:outline focus-visible:outline-2 focus-visible:outline-ring">
          {detail}
        </pre>
      )}
      {error && (
        <div className="mt-2 text-[12px] leading-5 text-danger" role="alert">
          {error}
        </div>
      )}
      <div className="mt-2.5 flex flex-wrap items-center gap-2">
        {deny && <ActionButton action={deny} index={0} />}
        <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-2">
          {rest.map((action, i) => (
            <ActionButton key={action.label} action={action} index={i + 1} />
          ))}
        </div>
      </div>
    </div>
  )
}

function ActionButton({ action, index }: { action: ApprovalAction; index: number }) {
  const shortcut = index === 0 ? ' Escape' : action.primary ? ' Control+Enter Meta+Enter' : ''
  return (
    <Button
      size="sm"
      variant={action.primary ? 'primary' : 'default'}
      aria-keyshortcuts={`${index + 1}${shortcut}`}
      onClick={action.onSelect}
      disabled={action.disabled}
    >
      <span>{action.label}</span>
      <span className="ml-1.5 opacity-55">{index + 1}</span>
      {action.hint && <span className="ml-1 opacity-45">{action.hint}</span>}
    </Button>
  )
}
