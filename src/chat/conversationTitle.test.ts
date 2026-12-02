import { describe, expect, it } from 'vitest'
import type { Conversation } from './types'
import {
  displayConversationTitle,
  isPlaceholderTitle,
  isProvisionalTitle,
  keepNewerConversationTitle,
  optimisticConversationTitle,
  patchConversationTitle,
} from './conversationTitle'

describe('optimisticConversationTitle', () => {

  it('does not fall back to 新对话 when the first message is empty', () => {
    expect(optimisticConversationTitle('')).toBe('')
    expect(optimisticConversationTitle('   \n  ')).toBe('')
  })

  it('keeps internal newlines like Rust generate_title', () => {
    expect(optimisticConversationTitle('你好\n世界')).toBe('你好\n世界')
  })

  it('does not split emoji code points', () => {
    const emoji = '😀'.repeat(40)
    expect(optimisticConversationTitle(emoji)).toBe(`${'😀'.repeat(30)}...`)
  })

  it('uses attachment names when content is empty', () => {
    expect(optimisticConversationTitle('', ['notes.pdf'])).toBe('附件: notes.pdf')
    expect(optimisticConversationTitle('hello', ['notes.pdf'])).toBe('hello')
  })

  it('strips inline image reference placeholders before truncating', () => {
    expect(optimisticConversationTitle('[图片 #1]我想就是调用mcp', ['paste.png'])).toBe('我想就是调用mcp')
    expect(optimisticConversationTitle('对比 [Image #1] 和 [Image #2] 样式', ['a.png', 'b.png'])).toBe('对比 和 样式')
    expect(optimisticConversationTitle('[图片 #1]', ['paste.png'])).toBe('附件: paste.png')
  })
})



describe('isPlaceholderTitle', () => {
  it('matches the create-time sentinel only', () => {
    expect(isPlaceholderTitle('新对话')).toBe(true)
    expect(isPlaceholderTitle(' 新对话 ')).toBe(true)
    expect(isPlaceholderTitle('新对话（分支）')).toBe(true)
    expect(isPlaceholderTitle('我这几天玩apex')).toBe(false)
    expect(isPlaceholderTitle('')).toBe(false)
  })
})

describe('isProvisionalTitle', () => {
  it('matches the optimistic truncation of a long first message', () => {
    const long = '这是一条非常非常非常非常非常非常非常非常非常非常非常长的第一句话'
    expect(Array.from(long).length).toBeGreaterThan(30)
    expect(isProvisionalTitle(`${Array.from(long).slice(0, 30).join('')}...`, long)).toBe(true)
  })

  it('matches the full preview when shorter than 30 chars', () => {
    expect(isProvisionalTitle('吉林天气查询', '吉林天气查询')).toBe(true)
  })

  it('rejects a generated title that differs from the truncation', () => {
    expect(isProvisionalTitle('吉林天气查询', '帮我查一下吉林市今天天气怎么样')).toBe(false)
  })

  it('rejects empty preview', () => {
    expect(isProvisionalTitle('新对话', '')).toBe(false)
    expect(isProvisionalTitle('新对话', '   ')).toBe(false)
  })

  it('does not collapse internal whitespace (matches Rust generate_title)', () => {
    expect(isProvisionalTitle('你好 世界', '你好\n世界')).toBe(false)
    expect(isProvisionalTitle('你好\n世界', '你好\n世界')).toBe(true)
  })
})

describe('displayConversationTitle', () => {
  it('strips leading markdown heading and bold markers', () => {
    expect(displayConversationTitle('## 聊天渲染（Chat Rendering）')).toBe('聊天渲染（Chat Rendering）')
    expect(displayConversationTitle('**工具集成测试**')).toBe('工具集成测试')
    expect(displayConversationTitle('新对话', '# 第一句')).toBe('第一句')
    expect(displayConversationTitle('C# 入门')).toBe('C# 入门')
  })
})

describe('displayConversationTitle first line', () => {
  it('keeps only the first non-empty line', () => {
    expect(displayConversationTitle('\n## 概览\n第二行')).toBe('概览')
  })
})

describe('patchConversationTitle & keepNewerConversationTitle', () => {
  const makeConversation = (revision: number, title: string): Conversation => ({
    id: 'c1',
    revision,
    title,
    provider_id: 'p',
    model: 'm',
    messages: [{ id: 'm1', role: 'user', content: 'hi', timestamp: 1 }],
    created_at: 1,
    updated_at: 1,
  })

  it('patches title in place without changing messages reference or conversation.revision', () => {
    const base = makeConversation(1, '旧标题')
    const patched = patchConversationTitle(base, 'MCP 调用排查', 3)
    expect(patched.title).toBe('MCP 调用排查')
    expect(patched.revision).toBe(1)
    expect(patched.messages).toBe(base.messages)

    // Older title event is ignored.
    expect(patchConversationTitle(patched, '过时标题', 2)).toBe(patched)

    // Stale refetch preserves the newer live title, while a newer refetch overrides it.
    const stale = makeConversation(2, '旧标题')
    expect(keepNewerConversationTitle(stale, patched).title).toBe('MCP 调用排查')
    const fresh = makeConversation(4, '手动重命名')
    expect(keepNewerConversationTitle(fresh, patched).title).toBe('手动重命名')
  })

  it('recognizes both cleaned and legacy image-prefixed provisional titles', () => {
    const preview = '[图片 #1]我想就是调用mcp工具'
    expect(isProvisionalTitle('我想就是调用mcp工具', preview)).toBe(true)
    expect(isProvisionalTitle('[图片 #1]我想就是调用mcp工具', preview)).toBe(true)
    expect(isProvisionalTitle('MCP 工具调用', preview)).toBe(false)
  })
})
