import { describe, expect, it } from 'vitest'
import { splitHighlightParts } from './searchHighlight'

describe('splitHighlightParts', () => {
  it('returns whole text when query empty', () => {
    expect(splitHighlightParts('hello', '')).toEqual([{ text: 'hello', match: false }])
  })

  it('highlights case-insensitive matches and keeps original casing', () => {
    expect(splitHighlightParts('Foo CDN77 bar cdn77', 'cdn77')).toEqual([
      { text: 'Foo ', match: false },
      { text: 'CDN77', match: true },
      { text: ' bar ', match: false },
      { text: 'cdn77', match: true },
    ])
  })

  it('handles no match', () => {
    expect(splitHighlightParts('hello', 'xyz')).toEqual([{ text: 'hello', match: false }])
  })

  it('highlights CJK needles without splitting surrounding characters', () => {
    expect(splitHighlightParts('请检查知识库配置', '知识库')).toEqual([
      { text: '请检查', match: false },
      { text: '知识库', match: true },
      { text: '配置', match: false },
    ])
  })

  it('trims the query before matching', () => {
    expect(splitHighlightParts('alpha beta', '  beta  ')).toEqual([
      { text: 'alpha ', match: false },
      { text: 'beta', match: true },
    ])
  })

  it('highlights multiple space-separated tokens across non-adjacent positions', () => {
    expect(splitHighlightParts('Kivio子代理与Bot头像差异', 'kivio 头像')).toEqual([
      { text: 'Kivio', match: true },
      { text: '子代理与Bot', match: false },
      { text: '头像', match: true },
      { text: '差异', match: false },
    ])
  })

  it('keeps contiguous multi-word phrases merged as one highlight segment', () => {
    expect(splitHighlightParts('需要检查 WASM 加载流程', 'wasm 加载')).toEqual([
      { text: '需要检查 ', match: false },
      { text: 'WASM 加载', match: true },
      { text: '流程', match: false },
    ])
  })
})
