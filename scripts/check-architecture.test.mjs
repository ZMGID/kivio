import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { afterEach, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import {
  formatViolation,
  newViolations,
} from './check-architecture.mjs'

const fixtures = []
afterEach(() => {
  for (const fixture of fixtures.splice(0)) fs.rmSync(fixture, { recursive: true, force: true })
})

function fixture(files) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kivio-architecture-'))
  fixtures.push(root)
  fs.writeFileSync(path.join(root, 'tsconfig.json'), JSON.stringify({
    compilerOptions: { moduleResolution: 'bundler', resolveJsonModule: true, baseUrl: '.', paths: { '@/*': ['src/*'] } },
    include: ['src'],
  }))
  for (const [name, contents] of Object.entries(files)) {
    const target = path.join(root, name)
    fs.mkdirSync(path.dirname(target), { recursive: true })
    fs.writeFileSync(target, contents)
  }
  return root
}

test('piped CLI reports are complete and the normal gate exits nonzero for violations', () => {
  const count = 4096
  const root = fs.realpathSync(fixture({
    'src/chat/a.ts': "import './b'\n".repeat(count),
    'src/chat/b.ts': 'export {}',
    'src/chat/invalid.css': '.pane { scrollbar-width: thin; }\n'.repeat(count),
  }))
  const script = path.join(root, 'scripts', 'check-architecture.mjs')
  fs.mkdirSync(path.dirname(script))
  fs.copyFileSync(new URL('./check-architecture.mjs', import.meta.url), script)
  fs.copyFileSync(new URL('../architecture-boundaries.json', import.meta.url), path.join(root, 'architecture-boundaries.json'))
  fs.symlinkSync(fileURLToPath(new URL('../node_modules', import.meta.url)), path.join(root, 'node_modules'), 'junction')
  const run = (...args) => {
    const result = spawnSync(process.execPath, [script, ...args], {
      encoding: 'utf8', timeout: 15_000, maxBuffer: 4 * 1024 * 1024,
    })
    assert.ifError(result.error)
    return result
  }

  const graph = run('--graph')
  assert.equal(graph.status, 0, graph.stderr)
  assert.ok(graph.stdout, 'the CLI wrote a graph')
  const { edges } = JSON.parse(graph.stdout)
  assert.equal(edges.length, count)
  assert.equal(edges.at(-1).line, count)

  const list = run('--list')
  assert.equal(list.status, 0, list.stderr)
  const violations = JSON.parse(list.stdout)
  assert.equal(violations.length, count)
  assert(violations.some((violation) => violation.line === count))

  const check = run()
  assert.equal(check.status, 1)
  assert.equal(check.stdout, '')
  assert.equal(check.stderr.match(/\[scrollbar_property\]/g)?.length, count)
})

test('resolves relative, aliased, re-exported and dynamic literal imports', () => {
  const root = fixture({
    'src/chat/relative.ts': "import '../settings/a'",
    'src/chat/alias.ts': "export { a } from '@/settings/a'",
    'src/chat/dynamic.ts': "void import('../settings/a')",
    'src/settings/a.ts': 'export const a = 1',
  })
  assert.deepEqual(newViolations(root), [
    { kind: 'deep_feature_import', source: 'src/chat/alias.ts', target: 'src/settings/a.ts' },
    { kind: 'deep_feature_import', source: 'src/chat/dynamic.ts', target: 'src/settings/a.ts' },
    { kind: 'deep_feature_import', source: 'src/chat/relative.ts', target: 'src/settings/a.ts' },
  ])
})

test('allows a feature to depend only on another feature public interface', () => {
  const root = fixture({
    'src/chat/allowed.ts': "import '../settings/public/i18n'",
    'src/chat/blocked.ts': "import '../settings/internal'",
    'src/settings/public/i18n.ts': "export { value } from '../internal'",
    'src/settings/internal.ts': 'export const value = 1',
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [{
    kind: 'deep_feature_import',
    source: 'src/chat/blocked.ts',
    target: 'src/settings/internal.ts',
  }])
})

test('detects a cross-feature cycle even when both imports use public interfaces', () => {
  const root = fixture({
    'src/chat/public/a.ts': "export { b } from '../../settings/public/b'",
    'src/settings/public/b.ts': "export { a } from '../../chat/public/a'",
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [
    {
      kind: 'cross_feature_cycle',
      source: 'src/chat/public/a.ts',
      target: 'src/chat/public/a.ts',
      cycle: ['src/chat/public/a.ts', 'src/settings/public/b.ts'],
    },
    {
      kind: 'module_cycle',
      modules: ['chat', 'settings'],
      cycle: ['chat', 'settings', 'chat'],
      witness: [
        { source: 'src/chat/public/a.ts', line: 1, specifier: '../../settings/public/b', target: 'src/settings/public/b.ts', type: 're-export' },
        { source: 'src/settings/public/b.ts', line: 1, specifier: '../../chat/public/a', target: 'src/chat/public/a.ts', type: 're-export' },
      ],
    },
    {
      kind: 'public_reverse_dependency',
      source: 'src/chat/public/a.ts',
      target: 'src/settings/public/b.ts',
    },
    {
      kind: 'public_reverse_dependency',
      source: 'src/settings/public/b.ts',
      target: 'src/chat/public/a.ts',
    },
  ])
})

test('does not let a non-public barrel hide a deep feature import', () => {
  const root = fixture({
    'src/chat/consumer.ts': "import '../settings/index'",
    'src/settings/index.ts': "export { value } from './internal'",
    'src/settings/internal.ts': 'export const value = 1',
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [{
    kind: 'deep_feature_import',
    source: 'src/chat/consumer.ts',
    target: 'src/settings/index.ts',
  }])
})

test('forbids foundation modules and feature public interfaces from depending on a feature', () => {
  const root = fixture({
    'src/utils/shared.ts': "import '../chat/public/model'",
    'src/chat/public/model.ts': "export { settings } from '../../settings/public/settings'",
    'src/settings/public/settings.ts': 'export const settings = 1',
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [
    {
      kind: 'public_reverse_dependency',
      source: 'src/chat/public/model.ts',
      target: 'src/settings/public/settings.ts',
    },
    {
      kind: 'shared_to_feature',
      source: 'src/utils/shared.ts',
      target: 'src/chat/public/model.ts',
    },
  ])
})

test('forbids shared UI components from depending on a feature', () => {
  const root = fixture({
    'src/components/shared.tsx': "import '../chat/public/model'",
    'src/chat/public/model.ts': 'export const model = 1',
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [{
    kind: 'shared_to_feature',
    source: 'src/components/shared.tsx',
    target: 'src/chat/public/model.ts',
  }])
})

test('detects cross-feature cycles that pass through an adapter', () => {
  const root = fixture({
    'src/chat/public/a.ts': "export { bridge } from '../../api/bridge'",
    'src/api/bridge.ts': "export { b as bridge } from '../settings/public/b'",
    'src/settings/public/b.ts': "export { a as b } from '../../chat/public/a'",
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [
    {
      kind: 'adapter_to_feature',
      source: 'src/api/bridge.ts',
      target: 'src/settings/public/b.ts',
    },
    {
      kind: 'cross_feature_cycle',
      source: 'src/api/bridge.ts',
      target: 'src/api/bridge.ts',
      cycle: ['src/api/bridge.ts', 'src/chat/public/a.ts', 'src/settings/public/b.ts'],
    },
    {
      kind: 'module_cycle',
      modules: ['api', 'chat', 'settings'],
      cycle: ['api', 'settings', 'chat', 'api'],
      witness: [
        { source: 'src/api/bridge.ts', line: 1, specifier: '../settings/public/b', target: 'src/settings/public/b.ts', type: 're-export' },
        { source: 'src/settings/public/b.ts', line: 1, specifier: '../../chat/public/a', target: 'src/chat/public/a.ts', type: 're-export' },
        { source: 'src/chat/public/a.ts', line: 1, specifier: '../../api/bridge', target: 'src/api/bridge.ts', type: 're-export' },
      ],
    },
    {
      kind: 'public_reverse_dependency',
      source: 'src/settings/public/b.ts',
      target: 'src/chat/public/a.ts',
    },
  ])
})

test('finds a dispersed Module cycle with a precise type-only, dynamic and re-export witness', () => {
  const root = fixture({
    'src/chat/consumer.ts': "import type { Setting } from '@/settings/public/types'\nexport type ChatSetting = Setting",
    'src/chat/other.ts': 'export const chat = 1',
    'src/settings/public/types.ts': 'export type Setting = string',
    'src/settings/loader.ts': "void import('@/api/gateway')",
    'src/api/gateway.ts': "export { chat } from '../chat/other'",
  })

  const cycles = newViolations(root, { existingViolations: [] })
    .filter((violation) => violation.kind === 'module_cycle')
  assert.deepEqual(cycles, [{
    kind: 'module_cycle',
    modules: ['api', 'chat', 'settings'],
    cycle: ['api', 'chat', 'settings', 'api'],
    witness: [
      { source: 'src/api/gateway.ts', line: 1, specifier: '../chat/other', target: 'src/chat/other.ts', type: 're-export' },
      { source: 'src/chat/consumer.ts', line: 1, specifier: '@/settings/public/types', target: 'src/settings/public/types.ts', type: 'type-only' },
      { source: 'src/settings/loader.ts', line: 1, specifier: '@/api/gateway', target: 'src/api/gateway.ts', type: 'dynamic' },
    ],
  }])
})

test('fails closed when a new src path has no declared Module', () => {
  const root = fixture({ 'src/unclaimed/entry.ts': 'export const entry = 1' })
  assert.deepEqual(newViolations(root, {
    modules: [{ name: 'chat', role: 'feature', paths: ['src/chat/**'] }],
    existingViolations: [],
  }), [{ kind: 'unknown_module_path', source: 'src/unclaimed/entry.ts', target: 'src/unclaimed/entry.ts' }])
})

test('CLI diagnostic prints every exact witness edge instead of undefined endpoints', async () => {
  const { formatViolation } = await import('./check-architecture.mjs')
  const formatted = formatViolation({
    kind: 'module_cycle', modules: ['api', 'chat'], cycle: ['api', 'chat', 'api'], witness: [
      { source: 'src/api/bridge.ts', line: 4, specifier: '../chat/public/x', target: 'src/chat/public/x.ts', type: 're-export' },
      { source: 'src/chat/a.ts', line: 9, specifier: '../api/bridge', target: 'src/api/bridge.ts', type: 'type-only' },
    ],
  })
  assert.equal(formatted, [
    '[module_cycle] api -> chat -> api (SCC: api, chat)',
    '    [re-export] src/api/bridge.ts:4 -> src/chat/public/x.ts (../chat/public/x)',
    '    [type-only] src/chat/a.ts:9 -> src/api/bridge.ts (../api/bridge)',
  ].join('\n'))
})

test('allows only an explicitly registered composition root to mount feature implementations', () => {
  const root = fixture({
    'src/App.tsx': "import './chat/Chat'",
    'src/theme/theme.ts': "import '../settings/internal'",
    'src/chat/Chat.tsx': 'export const Chat = 1',
    'src/settings/internal.ts': 'export const settings = 1',
  })

  assert.deepEqual(newViolations(root, { existingViolations: [] }), [{
    kind: 'shared_to_feature',
    source: 'src/theme/theme.ts',
    target: 'src/settings/internal.ts',
  }])
})

test('an exact baseline permits only the recorded violation kind and edge', () => {
  const root = fixture({
    'src/chat/a.ts': "import '../settings/b'",
    'src/onboarding/a.ts': "import '../settings/b'",
    'src/settings/b.ts': 'export const b = 1',
  })

  assert.deepEqual(newViolations(root, {
    existingViolations: [{
      kind: 'deep_feature_import',
      source: 'src/chat/a.ts',
      target: 'src/settings/b.ts',
    }],
  }), [{
    kind: 'deep_feature_import',
    source: 'src/onboarding/a.ts',
    target: 'src/settings/b.ts',
  }])
})

test('detects no-substitution template literal dynamic imports with Vite query suffixes and import attributes', () => {
  const root = fixture({
    'src/onboarding/a.ts': 'export const x = () => import(`../settings/private`); export const y = () => import("../settings/other?raw"); void import("../settings/prefs.json", { with: { type: "json" } })',
    'src/settings/private.ts': 'export const p = 1',
    'src/settings/other.ts': 'export const o = 2',
    'src/settings/prefs.json': '{}',
  })
  assert.deepEqual(newViolations(root, { existingViolations: [] }), [
    { kind: 'deep_feature_import', source: 'src/onboarding/a.ts', target: 'src/settings/other.ts' },
    { kind: 'deep_feature_import', source: 'src/onboarding/a.ts', target: 'src/settings/prefs.json' },
    { kind: 'deep_feature_import', source: 'src/onboarding/a.ts', target: 'src/settings/private.ts' },
  ])
})

test('detects eager cycles inside one owner while preserving the default type and lazy import policy', () => {
  const root = fixture({
    'src/chat/a.ts': "import b, { type Shape } from './b'; export default b",
    'src/chat/b.ts': "export { default } from './a'; export type Shape = string",
    'src/chat/loader.ts': "export const load = () => import('./page')",
    'src/chat/page.ts': "import './loader'",
    'src/settings/view.ts': "import { type Props } from './controller'",
    'src/settings/controller.ts': "import './view'; export type Props = string",
  })
  assert.deepEqual(newViolations(root), [{
    kind: 'eager_import_cycle',
    files: ['src/chat/a.ts', 'src/chat/b.ts'],
  }])
})

test('detects the Chat ownership cycle through its type-only return edge', () => {
  const root = fixture({
    'src/chat/AgentHub.tsx': "import './delegation'",
    'src/chat/SharedSubagentGroup.tsx': "import './AgentHub'; export type SharedSubagentMember = string",
    'src/chat/delegation.ts': "import type { SharedSubagentMember } from './SharedSubagentGroup'; export type Member = SharedSubagentMember",
    'src/chat/loader.ts': "export const load = () => import('./page')",
    'src/chat/page.ts': "import './loader'",
  })
  const violations = newViolations(root)
  assert.equal(violations.length, 1)
  assert.deepEqual(violations[0], {
    kind: 'static_type_import_cycle',
    files: ['src/chat/AgentHub.tsx', 'src/chat/SharedSubagentGroup.tsx', 'src/chat/delegation.ts'],
    witness: [{
      source: 'src/chat/delegation.ts', target: 'src/chat/SharedSubagentGroup.tsx',
      type: 'type-only', line: 1, specifier: './SharedSubagentGroup',
    }],
  })
  assert.equal(formatViolation(violations[0]), [
    '[static_type_import_cycle] cycle includes type-only dependencies: src/chat/AgentHub.tsx, src/chat/SharedSubagentGroup.tsx, src/chat/delegation.ts',
    '    [type-only] src/chat/delegation.ts:1 -> src/chat/SharedSubagentGroup.tsx (./SharedSubagentGroup)',
  ].join('\n'))
})

test('keeps API transport contracts independent of the runtime detector', () => {
  const root = fixture({
    'src/api/tauri.ts': "import type { Bot } from './botContracts'; export const isTauri = true; export type Payload = Bot",
    'src/api/botContracts.ts': "import type { AgentRuntimeConfig } from './externalCliSettings'; export type Bot = AgentRuntimeConfig",
    'src/api/externalCliSettings.ts': "import { isTauri } from './tauri'; export type AgentRuntimeConfig = { kind: string }; export const active = isTauri",
  })
  const violations = newViolations(root)
  assert.deepEqual(violations.map(({ kind, files }) => ({ kind, files })), [{
    kind: 'static_type_import_cycle',
    files: ['src/api/botContracts.ts', 'src/api/externalCliSettings.ts', 'src/api/tauri.ts'],
  }])
})


test('reports native scrollbar declarations in production stylesheets only', () => {
  const root = fixture({
    'src/chat/panel.css': [
      '/* Example: .panel { scrollbar-width: none; } */',
      '.panel {',
      '  --scrollbar-width: none;',
      '  content: "scrollbar-color: red blue";',
      '  scrollbar-width: thin;',
      '}',
      '@supports (scrollbar-width: thin) { .panel { overflow: auto; } }',
    ].join('\n'),
    'extensions/study/word/pane.css': [
      '@media (prefers-color-scheme: dark) {',
      '  .pane { SCROLLBAR-COLOR: red blue; }',
      '}',
    ].join('\n'),
    'docs/examples/scrollbar.css': '.example { scrollbar-width: none; }',
    'scripts/fixtures/scrollbar.css': '.fixture { scrollbar-color: red blue; }',
    'src/chat/panel.test.css': '.test { scrollbar-width: none; }',
  })

  assert.deepEqual(newViolations(root).map(formatViolation), [
    '[scrollbar_property] extensions/study/word/pane.css:2:11 declares scrollbar-color. Use the shared custom-scrollbar styles.',
    '[scrollbar_property] src/chat/panel.css:5:3 declares scrollbar-width. Use the shared custom-scrollbar styles.',
  ])
})
