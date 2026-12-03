import { describe, expect, it } from 'vitest'
import { i18n } from './i18n'

function placeholders(text: string): string[] {
  return Array.from(new Set(text.match(/\{[a-zA-Z0-9_]+\}/g) ?? [])).sort()
}

describe('i18n integrity', () => {
  it('keeps zh and en keys symmetric with matching placeholders and no broken trailing escapes', () => {
    const zhKeys = Object.keys(i18n.zh).sort()
    const enKeys = Object.keys(i18n.en).sort()
    expect(enKeys).toEqual(zhKeys)

    const broken: string[] = []
    for (const key of zhKeys as Array<keyof typeof i18n.zh>) {
      const zh = i18n.zh[key]
      const en = i18n.en[key]
      if (typeof zh !== 'string' || typeof en !== 'string') continue
      if (zh.endsWith('\\') || en.endsWith('\\')) broken.push(`${key}: trailing backslash`)
      const zhVars = placeholders(zh)
      const enVars = placeholders(en)
      if (zhVars.join(',') !== enVars.join(',')) {
        broken.push(`${key}: zh=[${zhVars.join(',')}] vs en=[${enVars.join(',')}]`)
      }
    }
    expect(broken).toEqual([])
  })
})
