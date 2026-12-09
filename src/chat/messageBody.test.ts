import { describe, expect, it } from 'vitest'
import cases from '../../tests/fixtures/message-body.json'
import { hasExplicitOrSubstantiveAnswer, isSubstantiveAnswerText, messageBodySegments, messageBodyText } from './messageBody'
import type { ChatMessageSegment } from './types'
import type { ChatStreamPayload } from '../api/tauri'
import { createEmptyStreamSnapshot } from './conversationRuns'
import { applyStreamDeltaToSnapshot } from './streamApply'

describe('message body compatibility', () => {
  it('does not append the raw delta mirror during a real multi-step stream', () => {
    const snapshot = createEmptyStreamSnapshot()
    for (const [order, text] of ['Question?\n', 'Answer.'].entries()) {
      applyStreamDeltaToSnapshot(snapshot, { type: 'text_delta', delta: text } as ChatStreamPayload,
        { id: `step-${order}`, kind: 'text', phase: 'tool_loop', order })
    }
    expect(messageBodyText({ ...snapshot, role: 'assistant' })).toBe('Question?\n\nAnswer.')
    expect(messageBodySegments(snapshot).filter(s => s.kind === 'text')).toHaveLength(2)
    applyStreamDeltaToSnapshot(snapshot, { type: 'text_delta', delta: ' More.' } as ChatStreamPayload,
      { id: 'step-1', kind: 'text', phase: 'tool_loop', order: 1 })
    expect(messageBodyText({ ...snapshot, role: 'assistant' })).toBe('Question?\n\nAnswer. More.')
  })
  it('does not repeat persisted commentary-only text as a synthesized answer', () => {
    const segments: ChatMessageSegment[] = [
      { id: 'first', kind: 'text', phase: 'tool_loop', order: 1, text: 'Checking.\n' },
      { id: 'second', kind: 'text', phase: 'tool_loop', order: 2, text: 'Still working.' },
      { id: 'seg_3_synthesis_text', kind: 'text', phase: 'synthesis', order: 3, text: 'Checking.\nStill working.' },
    ]
    const message = { role: 'assistant' as const, content: 'Checking.\nStill working.', segments }
    expect(messageBodyText(message)).toBe('Checking.\n\nStill working.')
    expect(messageBodySegments(message).map(s => s.id)).toEqual(['first', 'second'])
  })
  for (const fixture of cases) {
    it(fixture.name, () => {
      const message = { role: 'assistant' as const, content: fixture.content, segments: fixture.segments as ChatMessageSegment[] }
      const before = JSON.stringify(message)
      expect(messageBodyText(message)).toBe(fixture.expected)
      const visible = messageBodySegments(message).filter(s => s.kind === 'text').map(s => s.text?.trim()).filter(Boolean).join('\n\n')
      expect(visible || message.content).toBe(fixture.expected)
      expect(JSON.stringify(message)).toBe(before)
    })
  }

  it('distinguishes brief handoffs and tool commentary from substantive answers', () => {
    expect(isSubstantiveAnswerText('Audit handed off.')).toBe(false)
    expect(isSubstantiveAnswerText('我已派出子代理检查相关代码，完成后统一汇总。')).toBe(false)
    expect(isSubstantiveAnswerText('### 会唤醒 Bot 的方式\n\n| 唤醒方式 | 说明 |\n| --- | --- |\n| 发消息 | 直接唤醒 |')).toBe(true)
    expect(hasExplicitOrSubstantiveAnswer({
      content: 'Checking:\n- one\n- two',
      segments: [
        { id: 'loop', kind: 'text', phase: 'tool_loop', order: 1, text: 'Checking:\n- one\n- two' },
        { id: 'handoff', kind: 'text', phase: 'plain', order: 2, text: 'Audit handed off.' },
      ],
    })).toBe(false)
    expect(hasExplicitOrSubstantiveAnswer({
      content: '枳萌，共有 5 类：\n\n| 唤醒方式 | 入口 |\n| --- | --- |\n| 手动 | 输入框 |',
      segments: [
        { id: 'loop', kind: 'text', phase: 'tool_loop', order: 1, text: 'Let me wait for the scout.' },
        { id: 'body', kind: 'text', phase: 'plain', order: 2, text: '枳萌，共有 5 类：\n\n| 唤醒方式 | 入口 |\n| --- | --- |\n| 手动 | 输入框 |' },
      ],
    })).toBe(true)
  })
})
