import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

import { ApprovalCard } from './ApprovalCard'

describe('ApprovalCard', () => {
  it('shows an external CLI command as readable approval detail', () => {
    const detail = 'npm test\n' + '-- --run\n'.repeat(200) + 'end of command'
    render(<ApprovalCard title="允许执行？" detail={detail} actions={[]} />)
    const preview = screen.getByRole('region', { name: '允许执行？' })
    expect(preview.textContent).toBe(detail)
    preview.focus()
    expect(preview).toHaveFocus()
  })

  it('dispatches shortcuts only to the focused approval and leaves composer focus alone', () => {
    const denyTool = vi.fn()
    const allowTool = vi.fn()
    const denySession = vi.fn()
    const allowSession = vi.fn()
    const composer = <textarea aria-label="Composer" />
    const { rerender } = render(<>{composer}</>)
    const input = screen.getByRole('textbox', { name: 'Composer' })
    input.focus()
    rerender(<>
      {composer}
      <ApprovalCard title="Tool approval" detail="Tool details" actions={[
        { label: 'Deny tool', onSelect: denyTool },
        { label: 'Allow tool', primary: true, onSelect: allowTool },
      ]} />
      <ApprovalCard title="Session consent" actions={[
        { label: 'Deny session', onSelect: denySession },
        { label: 'Allow session', primary: true, onSelect: allowSession },
      ]} />
    </>)
    expect(input).toHaveFocus()
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true })
    fireEvent.keyDown(input, { key: 'Escape' })
    fireEvent.keyDown(input, { key: '2' })
    input.blur()
    fireEvent.keyDown(document.body, { key: '2' })
    for (const action of [denyTool, allowTool, denySession, allowSession]) expect(action).not.toHaveBeenCalled()

    const session = screen.getByRole('button', { name: /Allow session/ })
    session.focus()
    fireEvent.keyDown(session, { key: 'Enter', ctrlKey: true, isComposing: true })
    fireEvent.keyDown(session, { key: 'Enter', ctrlKey: true, repeat: true })
    fireEvent.keyDown(session, { key: 'Enter', ctrlKey: true, shiftKey: true })
    expect(allowSession).not.toHaveBeenCalled()
    fireEvent.keyDown(session, { key: 'Enter', ctrlKey: true })
    expect(allowSession).toHaveBeenCalledOnce()
    expect(allowTool).not.toHaveBeenCalled()

    const detail = screen.getByRole('region', { name: 'Tool approval' })
    detail.focus()
    fireEvent.keyDown(detail, { key: '2' })
    fireEvent.keyDown(detail, { key: 'Escape' })
    expect(allowTool).toHaveBeenCalledOnce()
    expect(denyTool).toHaveBeenCalledOnce()
    expect(denySession).not.toHaveBeenCalled()
  })

  it('展示提交错误，并阻止禁用动作被鼠标或快捷键重复触发', () => {
    const deny = vi.fn()
    const approve = vi.fn()

    render(
      <ApprovalCard
        title="工具审批"
        detail="命令详情"
        error="提交失败，请重试"
        actions={[
          { label: '拒绝', disabled: true, onSelect: deny },
          { label: '允许', primary: true, disabled: true, onSelect: approve },
        ]}
      />,
    )

    expect(screen.getByRole('alert')).toHaveTextContent('提交失败，请重试')
    fireEvent.click(screen.getByRole('button', { name: /拒绝/ }))
    fireEvent.click(screen.getByRole('button', { name: /允许/ }))
    const detail = screen.getByRole('region', { name: '工具审批' })
    detail.focus()
    fireEvent.keyDown(detail, { key: 'Escape' })
    fireEvent.keyDown(detail, { key: 'Enter', ctrlKey: true })
    fireEvent.keyDown(detail, { key: '1' })
    fireEvent.keyDown(detail, { key: '2' })

    expect(deny).not.toHaveBeenCalled()
    expect(approve).not.toHaveBeenCalled()
  })

  it('展示安全提醒告警条，且与命令详情分行呈现', () => {
    render(
      <ApprovalCard
        title="允许执行 rm -rf build？"
        warning="允许后本会话将自动放行任意 shell 命令"
        detail="rm -rf build"
        actions={[
          { label: '拒绝', onSelect: vi.fn() },
          { label: '允许一次', primary: true, onSelect: vi.fn() },
        ]}
      />,
    )

    expect(screen.getByRole('note')).toHaveTextContent('允许后本会话将自动放行任意 shell 命令')
    expect(screen.getByRole('region', { name: '允许执行 rm -rf build？' })).toHaveTextContent('rm -rf build')
  })
})
