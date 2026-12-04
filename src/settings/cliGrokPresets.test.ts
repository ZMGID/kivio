import { describe, expect, it } from 'vitest'
import {
  DEFAULT_GROK_FIELDS,
  buildGrokConfigToml,
  initialGrokToml,
  parseGrokConfigToml,
  setGrokStructuredFields,
  validateGrokConfigToml,
} from './cliGrokPresets'

describe('cliGrokPresets', () => {
  it('defaults new Grok configs to grok-4.7', () => {
    expect(DEFAULT_GROK_FIELDS.model).toBe('grok-4.7')
    const toml = initialGrokToml()
    expect(toml).toContain('default = "grok-4.7"')
    expect(toml).toContain('[model."grok-4.7"]')
  })

  it('builds a minimal config.toml with model routing', () => {
    const toml = buildGrokConfigToml({
      baseUrl: 'https://relay.example/v1',
      apiKey: 'sk-test',
      model: 'grok-4.5',
      displayName: '小白',
      apiBackend: 'responses',
      contextWindow: '500000',
    })
    expect(toml).toContain('[models]')
    expect(toml).toContain('default = "grok-4.5"')
    expect(toml).toContain('[model."grok-4.5"]')
    expect(toml).toContain('base_url = "https://relay.example/v1"')
    expect(toml).toContain('api_key = "sk-test"')
    expect(toml).toContain('name = "小白"')
    expect(toml).toContain('context_window = 500000')
  })

  it('round-trips parse ↔ build for cc-switch style snippets', () => {
    const source = `[models] # selection
default = "grok-4.5" # picked

[model."grok-4.5"] # settings
model = "grok-4.5"
base_url = "https://xb1520.com/v1#chat" # endpoint
name = '小白 #1' # title
api_backend = "responses"
context_window = 500_000 # tokens
api_key = "sk-756a"
`
    const fields = parseGrokConfigToml(source)
    expect(fields).toMatchObject({
      model: 'grok-4.5',
      baseUrl: 'https://xb1520.com/v1#chat',
      displayName: '小白 #1',
      apiBackend: 'responses',
      contextWindow: '500000',
      apiKey: 'sk-756a',
    })
    const rebuilt = buildGrokConfigToml(fields)
    const again = parseGrokConfigToml(rebuilt)
    expect(again.baseUrl).toBe(fields.baseUrl)
    expect(again.model).toBe(fields.model)
    expect(again.apiKey).toBe(fields.apiKey)
  })

  it('setGrokStructuredFields preserves non-model sections', () => {
    const source = `[models] # removed with its model
default = "old"

[marketplace] # user settings
official_marketplace_auto_installed = true

[model."old"]
model = "old"
base_url = "https://old.example/v1"
api_key = "old-key"
`
    const next = setGrokStructuredFields(source, {
      baseUrl: 'https://new.example/v1',
      apiKey: 'new-key',
      model: 'grok-4.5',
    })
    expect(next).toContain('[marketplace] # user settings')
    expect(next).not.toContain('default = "old"')
    expect(next).toContain('official_marketplace_auto_installed = true')
    expect(next).toContain('default = "grok-4.5"')
    expect(next).toContain('https://new.example/v1')
    expect(next).not.toContain('old-key')
  })

  it('preserves non-model multiline values containing model examples when updating a provider', () => {
    const marketplace = String.raw`[marketplace] # user preferences
notes = """
[models] # example routing
default = "sample"
[model."sample"]
A quoted example: \""" and a # hash
"""
template = '''
[model."literal-example"]
api_key = 'illustration'
'''
groups = [
  ["# embedded hash", '[models]'],
]
`.replace(/\n/g, '\r\n')
    const source = `${marketplace}
[ 'models' ]
default = "real"

[ "model" . real ]
base_url = "https://real.example/v1"
api_key = "real-key"
name = """
Release
Preview"""
`
    expect(parseGrokConfigToml(source)).toMatchObject({
      model: 'real',
      baseUrl: 'https://real.example/v1',
      apiKey: 'real-key',
      displayName: 'Release\nPreview',
    })
    const next = setGrokStructuredFields(source, { apiKey: 'updated-key' })
    expect(next).toContain(marketplace)
    expect(parseGrokConfigToml(next)).toMatchObject({
      model: 'real',
      apiKey: 'updated-key',
      displayName: 'Release\nPreview',
    })
    expect(setGrokStructuredFields(next, { apiKey: 'updated-key' })).toBe(next)
    expect(next).not.toContain('[ "model" . real ]')
  })

  it('keeps an unfinished advanced configuration intact', () => {
    const source = `${initialGrokToml()}\n[ui]\nmessage = """\n[model.example]`
    expect(setGrokStructuredFields(source, { apiKey: 'updated-key' })).toBe(source)
    expect(validateGrokConfigToml(source)).toBe('incomplete')
  })

  it('validateGrokConfigToml rejects empty / incomplete snippets', () => {
    expect(validateGrokConfigToml('')).toBe('empty')
    expect(validateGrokConfigToml('[models]\ndefault = "x"\n')).toBe('missing-base-url')
    expect(
      validateGrokConfigToml(buildGrokConfigToml({
        baseUrl: 'https://x.com/v1',
        apiKey: 'k',
        model: 'm',
        displayName: '',
        apiBackend: 'responses',
        contextWindow: '',
      })),
    ).toBeNull()
  })
})
