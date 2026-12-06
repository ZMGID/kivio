import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { FixedVirtualList } from './FixedVirtualList'

const renderRow = (index: number) => <div>row-{index}</div>

describe('FixedVirtualList 行高模式', () => {
  it('默认固定行高：行容器写死 height，行为与旧调用点一致', () => {
    render(<FixedVirtualList count={3} rowHeight={20} renderRow={renderRow} />)
    const row = screen.getByText('row-0').parentElement!
    expect(row).toHaveAttribute('data-index', '0')
    expect(row.style.height).toBe('20px')
  })

  it('measure 模式：不写死 height，交给 react-virtual 测量真实高度', () => {
    render(<FixedVirtualList count={3} rowHeight={20} measure renderRow={renderRow} />)
    const row = screen.getByText('row-0').parentElement!
    expect(row).toHaveAttribute('data-index', '0')
    expect(row.style.height).toBe('')
    expect(screen.getByText('row-2')).toBeInTheDocument()
  })
})
