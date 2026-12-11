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

      expect(screen.getByRole('heading', { name: '保留空文件夹结构' })).toBeInTheDocument()
      expect(screen.getAllByText('保留空文件夹结构').length).toBeGreaterThanOrEqual(2)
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

      // 顶栏「带回主对话」将本次旁路问答结论带回主输入框
      fireEvent.click(screen.getByRole('button', { name: '带回主对话' }))
      expect(insertedQuotes[1]).toContain('意思是目录骨架保留，只清掉了可重新生成的产物。')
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
    const contextToggle = screen.getByRole('button', { name: '主对话' })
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
    expect(screen.getByRole('heading', { name: '帮我确认一下' })).toBeInTheDocument()
    expect(screen.getAllByText('帮我确认一下').length).toBeGreaterThanOrEqual(2)
  })

  it('clears sourceMessageId when removing pending quote, shows Retry on pre-token cancel, and formats English bring-back with ASCII colons', async () => {
    let resolveListen!: () => void
    let listenResolved = false
    vi.spyOn(chatApi, 'onSideAskStream').mockImplementation(async (cb) => {
      streamListener = cb
      await new Promise<void>((resolve) => {
        resolveListen = () => {
          listenResolved = true
          resolve()
        }
      })
      return () => {
        if (streamListener === cb) streamListener = null
      }
    })

    const streamCalls: Array<{ requestId: string; sourceMessageId?: string | null }> = []
    let resolveStream!: (value: Awaited<ReturnType<typeof chatApi.sideAskStream>>) => void
    vi.spyOn(chatApi, 'sideAskStream').mockImplementation((req) => {
      expect(listenResolved).toBe(true)
      streamCalls.push({ requestId: req.requestId, sourceMessageId: req.sourceMessageId })
      return new Promise((resolve) => { resolveStream = resolve })
    })

    const onRequestHandled = vi.fn()
    const inserted: string[] = []
    const unsub = onComposerInsert((text) => inserted.push(text))

    try {
      render(
        <SideAskPanel
          active
          lang="en"
          conversationId="conv-en"
          defaultProviderId="p1"
          defaultModel="gpt-5"
          request={{ quote: 'stale quote', sourceMessageId: 'msg-99', nonce: 7 }}
          onRequestHandled={onRequestHandled}
        />,
      )

      expect(onRequestHandled).toHaveBeenCalledWith(7)

      // Removing the quote must also clear sourceMessageId
      fireEvent.click(screen.getByRole('button', { name: 'Remove quote' }))
      const input = screen.getByLabelText('Side ask input')
      fireEvent.change(input, { target: { value: 'Fresh question' } })
      fireEvent.keyDown(input, { key: 'Enter' })

      // Stream must wait until onSideAskStream subscription resolves
      await act(async () => { await Promise.resolve() })
      expect(streamCalls).toHaveLength(0)

      await act(async () => { resolveListen() })
      await waitFor(() => expect(streamCalls).toHaveLength(1))
      expect(streamCalls[0].sourceMessageId).toBeNull()

      // Cancel before any token arrives -> Retry button must still be rendered
      act(() => {
        streamListener?.({
          requestId: streamCalls[0].requestId,
          kind: 'done',
          reason: 'cancelled',
          full: '',
        })
        resolveStream({
          requestId: streamCalls[0].requestId,
          reason: 'cancelled',
          content: '',
          reasoning: '',
          providerId: 'p1',
          model: 'gpt-5',
        })
      })

      const retryBtn = await screen.findByRole('button', { name: 'Retry' })
      fireEvent.click(retryBtn)
      await waitFor(() => expect(streamCalls).toHaveLength(2))

      act(() => {
        streamListener?.({
          requestId: streamCalls[1].requestId,
          kind: 'done',
          reason: 'done',
          full: 'Clear answer',
        })
        resolveStream({
          requestId: streamCalls[1].requestId,
          reason: 'done',
          content: 'Clear answer',
          reasoning: '',
          providerId: 'p1',
          model: 'gpt-5',
        })
      })

      expect(await screen.findByText('Clear answer')).toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: 'Add to chat' }))
      expect(inserted[0]).toBe('Side question: Fresh question\n\nConclusion:\nClear answer')
    } finally {
      unsub()
    }
  })
})
