import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import {
  checkAppStateEncapsulation,
  checkCssInvariants,
  checkMarkdownLinks,
  checkNoNewKeyringUsage,
  checkTsMotionAndScrollbarInvariants,
  validateCommitMessage,
} from './check-engineering-invariants.mjs'

function makeTempWorkspace(files) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'kivio-invariants-'))
  for (const [rel, content] of Object.entries(files)) {
    const full = path.join(root, rel)
    fs.mkdirSync(path.dirname(full), { recursive: true })
    fs.writeFileSync(full, content, 'utf8')
  }
  return root
}

test('rejects scrollbar-width/scrollbar-color declarations but allows comments', () => {
  const root = makeTempWorkspace({
    'src/chat/good.css': '/* never write scrollbar-width: thin */\n.box { overflow: auto; }\n',
    'src/chat/bad.css': '.pane { scrollbar-width: thin; }\n',
  })
  const issues = checkCssInvariants(root)
  assert.equal(issues.length, 1)
  assert.equal(issues[0].kind, 'css_scrollbar_override')
  assert.equal(issues[0].file, 'src/chat/bad.css')
})

test('rejects page CSS overriding shared control skin while allowing layout width', () => {
  const root = makeTempWorkspace({
    'src/styles/settings-02-pages.css': '.kv-btn { height: 28px; border-radius: 6px; }\n',
    'src/chat/layoutOnly.css': '.toolbar > .kv-input { width: 100%; flex: 1; }\n.toolbar .kv-icon-btn > svg { width: 16px; }\n',
    'src/chat/restyle.css': '.my-page .kv-btn { background: red; height: 40px; }\n',
  })
  const issues = checkCssInvariants(root)
  assert.equal(issues.length, 1)
  assert.equal(issues[0].kind, 'css_shared_control_restyle')
  assert.equal(issues[0].file, 'src/chat/restyle.css')
})

test('rejects transition-all and hardcoded duration-N in TSX', () => {
  const root = makeTempWorkspace({
    'src/chat/Good.tsx': 'export const A = () => <div className="transition-colors duration-[var(--kv-dur-fast)] ease-kv-out" />\n',
    'src/chat/Bad.tsx': 'export const B = () => <div className="transition-all duration-150" />\n',
  })
  const issues = checkTsMotionAndScrollbarInvariants(root)
  assert.deepEqual(issues.map((i) => i.kind).sort(), ['motion_hardcoded_duration', 'motion_transition_all'])
})

test('rejects public Mutex/RwLock/Atomic/Map fields on AppState and sibling managed states', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/state.rs': [
      'pub struct AppState {',
      '    settings: RwLock<Settings>,',
      '    pub leaked_lock: std::sync::Mutex<Vec<String>>,',
      '}',
    ].join('\n'),
    'src-tauri/src/im/mod.rs': [
      'pub struct ImGateway {',
      '    pub leaked_map: std::collections::HashMap<String, String>,',
      '}',
    ].join('\n'),
  })
  const issues = checkAppStateEncapsulation(root)
  assert.equal(issues.length, 2)
  assert.deepEqual(
    issues.map((i) => i.file).sort(),
    ['src-tauri/src/im/mod.rs', 'src-tauri/src/state.rs'],
  )
})

test('checks relative markdown links', () => {
  const root = makeTempWorkspace({
    'AGENTS.md': 'See [missing](docs/does-not-exist.md) and [ok](CONTEXT.md#lang).\n',
    'CONTEXT.md': '# Kivio\n',
  })
  const issues = checkMarkdownLinks(root, ['AGENTS.md'])
  assert.equal(issues.length, 1)
  assert.equal(issues[0].kind, 'broken_markdown_link')
})

test('rejects new OS keyring usage outside legacy provider_oauth migration', () => {
  const root = makeTempWorkspace({
    'src-tauri/src/provider_oauth.rs': 'fn legacy() { let _ = keyring::Entry::new("svc", "id"); }\n',
    'src-tauri/src/im/good.rs': '// never use keyring::Entry here\npub fn ok() {}\n',
    'src-tauri/src/im/bad.rs': 'pub fn save() { let _ = keyring::Entry::new("svc", "id"); }\n',
    'crates/kivio-agent-sdk/src/bad.rs': 'use keyring::Entry;\n',
  })
  const issues = checkNoNewKeyringUsage(root)
  assert.equal(issues.length, 2)
  assert.deepEqual(
    issues.map((i) => i.file).sort(),
    ['crates/kivio-agent-sdk/src/bad.rs', 'src-tauri/src/im/bad.rs'],
  )
})

test('validates commit subject format and external-project mimicry ban', () => {
  assert.deepEqual(validateCommitMessage('feat(chat): preserve scroll anchor when collapsing tool cluster'), [])
  assert.deepEqual(validateCommitMessage('fix(agent): retry Pi CLI reconnect on broken pipe'), [])
  assert.equal(validateCommitMessage('updated chat stuff').length, 1)
  assert.equal(validateCommitMessage('feat(chat): modeled on T3 Code sidebar layout').length, 1)
  assert.equal(validateCommitMessage('refactor(agent): 对齐 OMP 的子代理生命周期').length, 1)
})
