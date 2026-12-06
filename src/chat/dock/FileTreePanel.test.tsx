import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { FileTreePanel } from './FileTreePanel'
import { dockApi } from './api'

vi.mock('./api', () => {
  const entries = ['README.md', 'App.tsx', 'package.json'].map(path => ({ path, kind: 'file', hidden: false }))
  return { dockApi: {
    fsList: (_workdir: string, path: string) => Promise.resolve({ entries: path ? [] : [{ path: 'src', kind: 'dir', hidden: false }, ...entries], hasMore: false }),
    fsSearch: vi.fn(() => Promise.resolve({ entries, truncated: false })),
  } }
})
vi.mock('./workspaceActivity', () => ({ workspaceActivity: { isAvailable: () => true, subscribe: () => () => {} } }))

describe('file tree icons', () => {
  it('updates folder artwork when the directory is expanded', async () => {
    const props = { workdir: '/project', active: true, lang: 'zh' as const, onExpandedChange: () => {} }
    const { rerender } = render(<FileTreePanel {...props} expandedPaths={[]} />)
    const row = (await screen.findByText('src')).closest('[role="button"]')!
    const folder = row.querySelector('svg')!
    expect(folder.querySelector('use')).toHaveAttribute('href', '#file-tree-icon-chevron')
    expect(row.querySelector('.lucide-folder')).toBeNull()
    expect(folder).toHaveAttribute('height', '16')
    expect(folder).toHaveStyle({ transform: 'rotate(-90deg)' })
    rerender(<FileTreePanel {...props} expandedPaths={['src']} />)
    expect(row.querySelector('svg')).not.toHaveStyle({ transform: 'rotate(-90deg)' })
  })

  it.each([false, true])('uses Pierre icons in tree and search rows (search: %s)', async searching => {
    render(<FileTreePanel workdir="/project" active lang="zh" expandedPaths={[]} onExpandedChange={() => {}} />)
    await screen.findByText('README.md')
    if (searching) {
      fireEvent.change(screen.getByRole('textbox'), { target: { value: 'read' } })
      await waitFor(() => expect(dockApi.fsSearch).toHaveBeenCalled())
    }
    for (const [name, token] of [['README.md', 'markdown'], ['App.tsx', 'react'], ['package.json', 'json']]) {
      const row = screen.getByText(name).closest('[role="button"]')
      expect(row?.querySelector('use')).toHaveAttribute('href', `#file-tree-builtin-${token}`)
    }
  })

  it('编辑行出错时行高可自然增长，不再被固定行高裁掉', async () => {
    render(<FileTreePanel workdir="/project" active lang="zh" expandedPaths={[]} onExpandedChange={() => {}} />)
    await screen.findByText('README.md')
    fireEvent.click(screen.getByRole('button', { name: '新建文件' }))
    const input = await screen.findByPlaceholderText('输入名称…')
    fireEvent.change(input, { target: { value: 'a/b' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(await screen.findByText('名称不能包含路径分隔符')).toBeInTheDocument()

    // 编辑行外层：minHeight 保留 ROW_HEIGHT，但不再写死 height，让错误文案把行撑高。
    const virtualRow = input.closest('[data-index]') as HTMLElement
    const rowBox = virtualRow.firstElementChild as HTMLElement
    expect(rowBox.style.height).toBe('')
    expect(rowBox.style.minHeight).not.toBe('')
    // 虚拟行本身也不再写死高度（measure 模式由 react-virtual 测量）。
    expect(virtualRow.style.height).toBe('')
  })
})
