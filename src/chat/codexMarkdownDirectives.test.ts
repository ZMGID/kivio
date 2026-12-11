import { describe, expect, it } from 'vitest'
import {
  decodeCodexFollowupPrompt,
  normalizeCodexDirectivesForMarkdown,
  normalizeCodexFilePath,
} from './codexMarkdownDirectives'

describe('codexMarkdownDirectives', () => {
  it('normalizes sandbox:/ and file:// paths', () => {
    expect(normalizeCodexFilePath('sandbox:/Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
    expect(normalizeCodexFilePath('file:///Users/me/project/src/app.ts')).toBe('/Users/me/project/src/app.ts')
  })

  it('rewrites file citations, follow-up chips, and artifact-template directives outside code', () => {
    const input = [
      'Check :codex-file-citation{path="sandbox:/repo/src/main.ts" line_range_start=12 line_range_end=18} for details.',
      ':codex-followup[Run unit tests]{prompt="Run vitest now"}',
      '::artifact-template{title="Release Summary"}',
      'Inline `:codex-file-citation{path="/ignored.ts"}` stays literal.',
      '```md',
      ':codex-followup[Inside fence]{prompt="stay"}',
      '```',
    ].join('\n')

    const output = normalizeCodexDirectivesForMarkdown(input)
    expect(output).toContain('[main.ts:12-18](https://kivio.local/__kivio-file?target=%2Frepo%2Fsrc%2Fmain.ts%23L12)')
    expect(output).toContain('[Run unit tests](kivio-followup:?prompt=Run%20vitest%20now)')
    expect(output).toContain('**Release Summary**')
    expect(output).toContain('Inline `:codex-file-citation{path="/ignored.ts"}` stays literal.')
    expect(output).toContain(':codex-followup[Inside fence]{prompt="stay"}')
    expect(decodeCodexFollowupPrompt('kivio-followup:?prompt=Run%20vitest%20now')).toBe('Run vitest now')
  })
})
