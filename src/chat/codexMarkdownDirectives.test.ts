import { describe, expect, it } from 'vitest'
import {
  decodeCodexFollowupPrompt,
  normalizeCodexDirectivesForMarkdown,
  normalizeCodexFilePath,
} from './codexMarkdownDirectives'

describe('codexMarkdownDirectives', () => {
  it('normalizes sandbox:/, sandbox://, and file:// paths', () => {
    expect(normalizeCodexFilePath('sandbox:/Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
    expect(normalizeCodexFilePath('sandbox://Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
    expect(normalizeCodexFilePath('file:///Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
  })

  it('rewrites file citations, follow-up chips (with braces/brackets), and artifact-template containers outside code', () => {
    const input = [
      'Check :codex-file-citation{path="sandbox:/repo/src/routes/{id}/main.ts?raw=1#top" line_range_start=12 line_range_end=18} for details.',
      ':codex-followup[Fix arr[0] handling]{prompt="Fix foo({ a: 1 })"}',
      ':::artifact-template{title="Release Summary"}',
      'Body line',
      ':::',
      'Inline `:codex-file-citation{path="/ignored.ts"}` stays literal.',
      '```md',
      ':codex-followup[Inside fence]{prompt="stay"}',
      '```',
    ].join('\n')

    const output = normalizeCodexDirectivesForMarkdown(input)
    expect(output).toContain('[main.ts:12-18](https://kivio.local/__kivio-file?target=%2Frepo%2Fsrc%2Froutes%2F%7Bid%7D%2Fmain.ts%23L12)')
    expect(output).toContain('[Fix arr\\[0\\] handling](https://kivio.local/__kivio-followup?prompt=Fix%20foo(%7B%20a%3A%201%20%7D))')
    expect(output).toContain('**Release Summary**\nBody line\n')
    expect(output).not.toContain(':::')
    expect(output).toContain('Inline `:codex-file-citation{path="/ignored.ts"}` stays literal.')
    expect(output).toContain(':codex-followup[Inside fence]{prompt="stay"}')
    expect(decodeCodexFollowupPrompt('https://kivio.local/__kivio-followup?prompt=Fix%20foo(%7B%20a%3A%201%20%7D)')).toBe('Fix foo({ a: 1 })')
  })
})
