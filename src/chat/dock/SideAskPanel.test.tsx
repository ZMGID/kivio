// @vitest-environment jsdom
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { chatApi, type SideAskStreamEvent } from '../api'
import { onComposerInsert } from '../composerInsert'
import { SideAskPanel } from './SideAskPanel'
import { resetSideAskSessionsForTest } from './sideAskStore'

vi.mock('../ModelSelector', () => ({
  ModelSelector: ({ currentModel, onModelChange }: {
    currentProviderId: string
    currentModel: string
    onModelChange: (providerId: string, model: string) => void
  }) => (
    <button type="button" onClick={() => onModelChange('p-alt', 'alt-model')}>
      {currentModel || 'default-model'}
    </button>
  ),
}))

vi.mock('../ChatMarkdown', () => ({
  ChatMarkdown: ({ content }: { content: string }) => <div data-testid="side-ask-md">{content}</div>,
}))

let streamListener: ((event: SideAskStreamEvent) => void) | null = null

beforeEach(() => {
  resetSideAskSessionsForTest()
  streamListener = null
  vi.spyOn(chatApi, 'onSideAskStream').mockImplementation(async (cb) => {
    streamListener = cb
    return () => {
      if (streamListener === cb) streamListener = null
    }
  })
  vi.spyOn(chatApi, 'cancelSideAsk').mockResolvedValue(true)
})

afterEach(() => {
  vi.restoreAllMocks()
  resetSideAskSessionsForTest()
})

describe('SideAskPanel', () => {
  it('streams reasoning + text deltas for a quoted selection and supports quoting the reply back to main chat', async () => {
    let resolveStream!: (value: Awaited<ReturnType<typeof chatApi.sideAskStream>>) => void
    const streamSpy = vi.spyOn(chatApi, 'sideAskStream').mockImplementation(
      () => new Promise((resolve) => { resolveStream = resolve }),
    )

    const insertedQuotes: string[] = []
    const unsubQuote = onComposerInsert((text) => insertedQuotes.push(text))

    try {
      render(
        <SideAskPanel
          active
          lang="zh"
          conversationId="conv-1"
          defaultProviderId="p1"
          defaultModel="gpt-5"
          request={{ quote: '保留空文件夹结构', sourceMessageId: 'msg-42', nonce: 1 }}
        />,
      )

      expect(screen.getByText('保留空文件夹结构')).toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: '解释这段' }))

      await waitFor(() => expect(streamSpy).toHaveBeenCalledTimes(1))
      const callArg = streamSpy.mock.calls[0][0]
      expect(callArg.conversationId).toBe('conv-1')
      expect(callArg.includeConversationContext).toBe(true)
      expect(callArg.sourceMessageId).toBe('msg-42')
      expect(callArg.messages[0]).toMatchObject({
        role: 'user',
        quotedText: '保留空文件夹结构',
      })

      act(() => {
        streamListener?.({ requestId: callArg.requestId, kind: 'reasoning', delta: '分析中…' })
        streamListener?.({ requestId: callArg.requestId, kind: 'delta', delta: '意思是目录骨架保留，' })
        streamListener?.({ requestId: callArg.requestId, kind: 'delta', delta: '只清掉了可重新生成的产物。' })
        streamListener?.({
          requestId: callArg.requestId,
          kind: 'done',
          reason: 'done',
          full: '意思是目录骨架保留，只清掉了可重新生成的产物。',
          reasoning: '分析中…',
        })
        resolveStream({
          requestId: callArg.requestId,
          reason: 'done',
          content: '意思是目录骨架保留，只清掉了可重新生成的产物。',
          reasoning: '分析中…',
          providerId: 'p1',
          model: 'gpt-5',
        })
      })

      expect(await screen.findByText('意思是目录骨架保留，只清掉了可重新生成的产物。')).toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: '引用回主对话' }))
      expect(insertedQuotes).toEqual(['意思是目录骨架保留，只清掉了可重新生成的产物。'])
    } finally {
      unsubQuote()
    }
  })

  it('cancels an active stream when clicking stop and isolates sessions per conversation', async () => {
    let activeReqId = ''
    vi.spyOn(chatApi, 'sideAskStream').mockImplementation((req) => {
      activeReqId = req.requestId
      return new Promise(() => {})
    })

    const view = render(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-a"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )

    // 关闭主对话上下文开关
    const contextToggle = screen.getByRole('button', { name: '结合主对话' })
    expect(contextToggle).toHaveAttribute('aria-pressed', 'true')
    fireEvent.click(contextToggle)
    expect(contextToggle).toHaveAttribute('aria-pressed', 'false')

    const input = screen.getByLabelText('旁路提问输入框')
    fireEvent.change(input, { target: { value: '帮我确认一下' } })
    fireEvent.keyDown(input, { key: 'Enter' })

    await waitFor(() => expect(activeReqId).not.toBe(''))
    expect(chatApi.sideAskStream).toHaveBeenCalledWith(
      expect.objectContaining({ includeConversationContext: false }),
    )

    fireEvent.click(screen.getByRole('button', { name: '停止生成' }))
    expect(chatApi.cancelSideAsk).toHaveBeenCalledWith(activeReqId)

    // 切换到另一条主对话：完全隔离，不串话
    view.rerender(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-b"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )
    expect(screen.queryByText('帮我确认一下')).not.toBeInTheDocument()

    // 切回原对话：记录依然保留
    view.rerender(
      <SideAskPanel
        active
        lang="zh"
        conversationId="conv-a"
        defaultProviderId="p1"
        defaultModel="gpt-5"
        request={null}
      />,
    )
    expect(screen.getByText('帮我确认一下')).toBeInTheDocument()
  })
})
