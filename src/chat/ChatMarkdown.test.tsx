import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { ChatMarkdown } from './ChatMarkdown'
import { setBotsSnapshotLocal } from './bots/botsStore'
import { clearComposerPluginsLocal, setComposerPluginsLocal } from './composerPluginsStore'
import { OpenDelegatedConversation } from './delegation'
import { onDockPreviewRequest } from './dock/dockPreview'
import { clearSettledMarkdownCache, settledMarkdownCacheSize } from './settledMarkdownCache'

describe('ChatMarkdown settled cache', () => {
  it('reuses a bounded settled normalization entry across remounts', () => {
    clearSettledMarkdownCache()
    const content = 'A settled answer with **markdown**.'
    const first = render(<ChatMarkdown content={content} />)
    first.unmount()
    render(<ChatMarkdown content={content} />)
    expect(settledMarkdownCacheSize()).toBe(1)
  })

  it('preserves literal source and trailing blank lines in long fenced code blocks', async () => {
    const line = '\tconst sample = "<em>literal &amp; text</em>" // **code**'
    const source = Array.from({ length: 24 }, () => line).join('\n') + '\n'
    const content = ['```ts', source, '```', '', '```ts title=example', source, '```'].join('\n')
    const { container } = render(<ChatMarkdown content={content} />)
    await waitFor(() => expect(container.querySelectorAll('figure pre code span').length).toBeGreaterThan(0))
    const blocks = [...container.querySelectorAll('figure pre code')]
    expect(blocks.map(block => block.textContent)).toEqual([source, source])
    expect(container.querySelector('figure em')).toBeNull()
  })

  it('keeps nested list blocks and email autolinks on the full parser while accelerating flat inline blocks', () => {
    const content = [
      '- **关键约束**：复用 `Virtualizer` 测高快照。',
      '',
      '- ## Nested heading inside list',
      '',
      '- 1. Nested ordered item',
      '',
      'Contact team@example.com for details.',
    ].join('\n')
    const { container } = render(<ChatMarkdown content={content} />)
    expect(container.querySelector('ul li h2')?.textContent).toBe('Nested heading inside list')
    expect(container.querySelector('ul li ol li')?.textContent).toBe('Nested ordered item')
    expect(container.querySelector('a[href="mailto:team@example.com"]')?.textContent).toBe('team@example.com')
    expect(container.querySelector('[data-streamdown="strong"]')?.textContent).toBe('关键约束')
  })
})

// 回归测试：ChatMarkdown 因 props 变化（如 artifacts/citations 换引用）重渲时，公式节点
// 仍应保留在文档中，避免切换对话时出现「原始 LaTeX → 公式」的闪烁。
describe('ChatMarkdown 公式稳定性', () => {
  it('artifacts 换引用重渲时，公式节点不被 remount', async () => {
    const { container, rerender } = render(
      <ChatMarkdown content={'目标函数 $Z_1$ 最小化'} artifacts={[]} />,
    )
    await waitFor(() => expect(container.querySelector('.katex-mathml annotation')).not.toBeNull())
    const before = container.querySelector('.katex')
    expect(before).not.toBeNull()

    // 模拟切模型/思考等级时上层重渲传入的新 artifacts 引用（内容不变）。
    rerender(<ChatMarkdown content={'目标函数 $Z_1$ 最小化'} artifacts={[]} />)
    const after = container.querySelector('.katex')

    expect(after).toBe(before) // 同一个 DOM 节点 = 未 remount
  })
})

describe('ChatMarkdown artifact 图片', () => {
  it('places files and images by exact ID and resolves artifacts arriving after the text', () => {
    const content = 'Before\n\n![Selected](artifact:art_second)\n\nBetween\n\n[Video](artifact:art_video)\n\nAfter'
    const { container, rerender } = render(<ChatMarkdown content={content} artifacts={[]} />)
    expect(screen.getAllByRole('status')).toHaveLength(2)
    rerender(<ChatMarkdown content={content} artifacts={[
      { id: 'art_first', name: 'same.png', mime_type: 'image/png', data_url: 'data:image/png;base64,AAAA' },
      { id: 'art_second', name: 'same.png', mime_type: 'image/png', data_url: 'data:image/png;base64,BBBB' },
      { id: 'art_video', name: 'demo.mp4', mime_type: 'video/mp4', path: '/work/demo.mp4' },
    ]} />)
    const image = container.querySelector('img')!
    const video = screen.getByRole('button', { name: '打开文件 demo.mp4' })
    expect(image).toHaveAttribute('src', 'data:image/png;base64,BBBB')
    expect(image.compareDocumentPosition(screen.getByText('Between')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(screen.getByText('Between').compareDocumentPosition(video) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(video.compareDocumentPosition(screen.getByText('After')) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(screen.queryByRole('status')).not.toBeInTheDocument()
    expect(container.querySelector('p div')).toBeNull()
    fireEvent.click(video)
  })

  it('does not send malformed artifact references to local file handling', () => {
    render(<ChatMarkdown content={'[Bad file](artifact:../../secrets)'} />)
    expect(screen.getByRole('status')).toHaveTextContent('文件不可用')
    expect(screen.queryByRole('link')).not.toBeInTheDocument()
  })

  it('renders reference-style artifact links as file cards', () => {
    render(<ChatMarkdown content={'[Report][result]\n\n[result]: artifact:art_report'} artifacts={[
      { id: 'art_report', name: 'report.pdf', mime_type: 'application/pdf', path: '/work/report.pdf' },
    ]} />)
    expect(screen.getByRole('button', { name: '打开文件 report.pdf' })).toBeVisible()
  })

  it('Streamdown 清洗前保留相对图片路径，并映射到 artifact data URL', () => {
    const { container } = render(
      <ChatMarkdown
        content={'![结果图](assets/chart.png)'}
        artifacts={[{
          name: 'assets/chart.png',
          mimeType: 'image/png',
          dataUrl: 'data:image/png;base64,AAAA',
        }]}
      />,
    )

    expect(container.querySelector('img')).toHaveAttribute('src', 'data:image/png;base64,AAAA')
  })

  it('renders consecutive markdown images with their corresponding artifacts', () => {
    const { container } = render(
      <ChatMarkdown
        content={'![a](one.png)\n\n![b](two.png)'}
        artifacts={[
          { name: 'one.png', mimeType: 'image/png', dataUrl: 'data:image/png;base64,AAAA' },
          { name: 'two.png', mimeType: 'image/png', dataUrl: 'data:image/png;base64,BBBB' },
        ]}
      />,
    )
    const images = container.querySelectorAll('img')
    expect(images).toHaveLength(2)
    expect(images[0]).toHaveAttribute('src', 'data:image/png;base64,AAAA')
    expect(images[1]).toHaveAttribute('src', 'data:image/png;base64,BBBB')
  })
})

describe('ChatMarkdown 标题目录锚点', () => {
  it('registers a settled answer outline and renders stable heading ids', async () => {
    const onChange = vi.fn()
    const { container, unmount } = render(
      <ChatMarkdown
        content={'# Start\n\n## Next'}
        outlineSource={{ ownerMessageId: 'answer-1', sourceId: 'answer-1', onChange }}
      />,
    )
    await waitFor(() => {
      expect(container.querySelector('h1')).toHaveAttribute('id', 'user-content-chat-heading-answer-1-0')
      expect(container.querySelector('h2')).toHaveAttribute('id', 'user-content-chat-heading-answer-1-1')
      expect(onChange).toHaveBeenCalledWith(expect.objectContaining({
        ownerMessageId: 'answer-1',
        sourceId: 'answer-1',
        items: expect.arrayContaining([
          expect.objectContaining({ title: 'Start', depth: 1 }),
          expect.objectContaining({ title: 'Next', depth: 2 }),
        ]),
      }))
    })
    unmount()
    expect(onChange).toHaveBeenLastCalledWith({ ownerMessageId: 'answer-1', sourceId: 'answer-1', items: null })
  })
})

describe('ChatMarkdown 行内统一对象（Bot、本地文件、命令与技能）', () => {
  it('collapses redundant Bot name + @slug pairs and renders clickable avatar + name, file, skill, and command entities without breaking code identifiers', () => {
    setBotsSnapshotLocal({
      bots: [
        {
          id: 'bot_daily',
          slug: 'daily-assistant-2',
          name: '日常全能助理',
          avatar: { kind: 'mascot', id: 'blob' },
          color: '#2563eb',
          homeConversationId: 'conv_daily',
          runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
          inheritGlobalL1: true,
          paused: false,
          firstRun: false,
          tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
          itemsStaleDays: 7,
          itemsSeenEventId: 0,
          connector: null,
          sortOrder: 0,
          createdAt: 1,
          updatedAt: 1,
          homePath: '/tmp/daily',
          soulSummary: '日常事务',
          needsYouCount: 0,
          workingCount: 0,
          waitingCount: 0,
          unseenItemActivity: false,
        },
        {
          id: 'bot_xiaod',
          slug: 'd',
          name: '小D',
          avatar: { kind: 'mascot', id: 'otter' },
          color: '#1d8f65',
          homeConversationId: 'conv_xiaod',
          runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
          inheritGlobalL1: true,
          paused: false,
          firstRun: false,
          tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
          itemsStaleDays: 7,
          itemsSeenEventId: 0,
          connector: null,
          sortOrder: 1,
          createdAt: 1,
          updatedAt: 1,
          homePath: '/tmp/xiaod',
          soulSummary: '文书管家',
          needsYouCount: 0,
          workingCount: 0,
          waitingCount: 0,
          unseenItemActivity: false,
        },
      ],
    })
    const openConversation = vi.fn()
    const dockPreview = vi.fn(() => true)
    const unsubscribe = onDockPreviewRequest(dockPreview)
    setComposerPluginsLocal([
      {
        id: 'kivio-mcp:figma',
        name: 'Figma',
        kind: 'plugin',
        status: 'connected',
        settingsTarget: 'mcp',
      },
    ])
    try {
      const markdown = [
        '- **日常全能助理**（`@daily-assistant-2`）：在线，可参考 `src/chat/InputBar.tsx#L42` 与 @Figma 插件',
        '- **小D**（`@d`）：支持 `$caveman` 技能与 `/plan` 命令，保留 `console.log`、`process.env` 与 `$HOME` 代码样式',
      ].join('\n')
      const { container } = render(
        <OpenDelegatedConversation.Provider value={openConversation}>
          <ChatMarkdown content={markdown} conversationId="conv_main" />
        </OpenDelegatedConversation.Provider>,
      )

      const dailyBtn = container.querySelector('button[data-bot-mention="bot_daily"]')!
      const xiaodBtn = container.querySelector('button[data-bot-mention="bot_xiaod"]')!
      expect(dailyBtn).toHaveTextContent('日常全能助理')
      expect(xiaodBtn).toHaveTextContent('小D')
      expect(container.textContent).not.toContain('daily-assistant-2')
      expect(container.textContent).not.toContain('(@d)')
      expect(container.querySelector('p div, li div')).toBeNull()

      const figmaSpan = container.querySelector('[data-plugin-mention="kivio-mcp:figma"]')!
      expect(figmaSpan).toHaveTextContent('Figma')
      expect(figmaSpan).not.toHaveTextContent('@')

      fireEvent.click(dailyBtn)
      expect(openConversation).toHaveBeenCalledWith('conv_daily')

      const fileBtn = container.querySelector('button[data-entity-kind="file"]')!
      expect(fileBtn).toHaveTextContent('InputBar.tsx#L42')
      fireEvent.click(fileBtn)
      expect(dockPreview).toHaveBeenCalledWith('src/chat/InputBar.tsx', { line: 42, conversationId: 'conv_main' })

      expect(container.querySelector('[data-entity-kind="skill"]')).toHaveTextContent('caveman')
      expect(container.querySelector('[data-entity-kind="command"]')).toHaveTextContent('plan')

      const inlineCodes = [...container.querySelectorAll('code[data-streamdown="inline-code"]')].map((el) => el.textContent)
      expect(inlineCodes).toEqual(['console.log', 'process.env', '$HOME'])
    } finally {
      unsubscribe()
      clearComposerPluginsLocal()
      setBotsSnapshotLocal({ bots: [] })
    }
  })

  it('renders Codex file citations, sandbox:/ links, and follow-up chips interactively', () => {
    const dockPreview = vi.fn()
    const onSendPrompt = vi.fn()
    const unsubscribe = onDockPreviewRequest(dockPreview)
    try {
      const { getByRole } = render(
        <ChatMarkdown
          conversationId="conv_codex"
          onSendPrompt={onSendPrompt}
          content={[
            'Inspect :codex-file-citation{path="sandbox:/repo/src/app.ts" line_range_start=42 line_range_end=50} now.',
            '',
            ':codex-followup[Run tests]{prompt="Run cargo test"}',
          ].join('\n')}
        />,
      )
      fireEvent.click(getByRole('link', { name: /app\.ts:42-50/ }))
      expect(dockPreview).toHaveBeenCalledWith('/repo/src/app.ts', { line: 42, conversationId: 'conv_codex' })

      fireEvent.click(getByRole('button', { name: 'Run tests' }))
      expect(onSendPrompt).toHaveBeenCalledWith('Run cargo test')
    } finally {
      unsubscribe()
    }
  })
})
