/* global process */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import {
  LEGACY_SHADCN_RAW_COLOR_FILES,
  LEGACY_SHADCN_RESTYLE_FILES,
} from '../eslint.config.mjs'

const CANONICAL_CONTROL_STYLE_OWNERS = new Set([
  'src/index.css',
  'src/styles/settings-02-pages.css',
  'src/styles/settings-controls.css',
  'src/styles/shared-surfaces.css',
  'src/styles/chat-01-main.css',
])

const LEGACY_KEYRING_MIGRATION_ALLOWLIST = new Set([
  'src-tauri/src/provider_oauth.rs',
])

const PROGRESS_RING_DURATION_ALLOWLIST = new Set([
  'src/chat/ContextIndicator.tsx',
  'src/chat/ExternalCliAccount.tsx',
  'src/chat/dock/WorkspaceUsageSection.tsx',
])

const SHARED_CONTROL_CLASS_RE = /\.(kv-(?:btn|icon-btn|input|textarea|select|toggle|checkbox))(?![A-Za-z0-9_-])/
const SKIN_PROPERTY_RE = /^\s*(height|min-height|max-height|padding(?:-(?:top|right|bottom|left|inline|block))?|background(?:-color)?|color|border(?:-(?:color|width|radius|top|right|bottom|left))?|font-size|box-shadow|outline)\s*:/m

const COMMIT_HEADER_RE = /^(?:Merge |Revert "|(?:feat|fix|refactor|perf|test|docs|build|ci|chore|style|revert)(?:\([a-z0-9_./-]+\))?!?: .+)/
const BANNED_COMMIT_MIMICRY_RE = /\b(?:modeled on|modelled on|align(?:ed)? with|like t3|port(?:ed)? from|copied from)\b|(?:参考|对齐|模仿|移植)\s*(?:了\s*)?(?:T3|OMP|oh-my-pi|ZCode|OpenCode|Claude Desktop|Cursor)/i

function walkFiles(dir, predicate) {
  if (!fs.existsSync(dir)) return []
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) return walkFiles(full, predicate)
    return predicate(entry.name, full) ? [full] : []
  })
}

function relPath(root, file) {
  return path.relative(root, file).replaceAll('\\', '/')
}

function stripBlockComments(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, ' '))
}

function stripJsComments(text) {
  return stripBlockComments(text).replace(/(^|[^:\\])\/\/.*$/gm, '$1')
}

export function checkCssInvariants(root) {
  const violations = []
  const cssFiles = ['src', 'extensions']
    .flatMap((dir) => walkFiles(path.join(root, dir), (name) => name.endsWith('.css')))

  for (const file of cssFiles) {
    const rel = relPath(root, file)
    const stripped = stripBlockComments(fs.readFileSync(file, 'utf8'))

    // 1. Standard scrollbar-width / scrollbar-color disables ::-webkit-scrollbar capsule styling.
    for (const match of stripped.matchAll(/\bscrollbar-(?:width|color)\s*:/g)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'css_scrollbar_override',
        file: rel,
        line,
        detail: 'Do not declare scrollbar-width or scrollbar-color; use .custom-scrollbar instead.',
      })
    }

    // 2. Shared controls own height, padding, colors, borders, radius, focus, and typography.
    if (!CANONICAL_CONTROL_STYLE_OWNERS.has(rel)) {
      const ruleRe = /([^{}]+)\{([^{}]*)\}/g
      for (const match of stripped.matchAll(ruleRe)) {
        const selectorGroup = match[1].trim()
        const body = match[2]
        const selectors = selectorGroup.split(',').map((s) => s.trim())
        const targetsControl = selectors.some((sel) => {
          if (!SHARED_CONTROL_CLASS_RE.test(sel)) return false
          // Child element selectors like `.kv-icon-btn > svg` are descendant selectors, not control skin.
          const after = sel.split(SHARED_CONTROL_CLASS_RE).pop() ?? ''
          return !/^\s*[>+~\s]\s*[a-zA-Z]/.test(after)
        })
        if (targetsControl && SKIN_PROPERTY_RE.test(body)) {
          const line = stripped.slice(0, match.index).split('\n').length
          violations.push({
            kind: 'css_shared_control_restyle',
            file: rel,
            line,
            detail: `Page CSS must not override shared control visual skin (${selectorGroup.replace(/\s+/g, ' ')}).`,
          })
        }
      }
    }
  }
  return violations
}

export function checkTsMotionAndScrollbarInvariants(root) {
  const violations = []
  const tsFiles = ['src', 'extensions'].flatMap((dir) =>
    walkFiles(
      path.join(root, dir),
      (name) => /\.[cm]?tsx?$/.test(name) && !/\.(?:test|spec)\.[cm]?tsx?$/.test(name),
    ),
  )

  for (const file of tsFiles) {
    const rel = relPath(root, file)
    const stripped = stripJsComments(fs.readFileSync(file, 'utf8'))

    for (const match of stripped.matchAll(/\bscrollbar(?:Width|Color)\s*:/g)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'inline_scrollbar_override',
        file: rel,
        line,
        detail: 'Do not set inline scrollbarWidth/scrollbarColor; use .custom-scrollbar.',
      })
    }

    for (const match of stripped.matchAll(/(?:^|[\s"'`])transition-all(?=[\s"'`]|$)/gm)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'motion_transition_all',
        file: rel,
        line,
        detail: 'Avoid transition-all; specify transitioned properties and use --kv-dur-* / --kv-ease-* tokens.',
      })
    }

    if (!PROGRESS_RING_DURATION_ALLOWLIST.has(rel)) {
      for (const match of stripped.matchAll(/(?:^|[\s"'`])duration-\d+(?=[\s"'`]|$)/gm)) {
        const line = stripped.slice(0, match.index).split('\n').length
        violations.push({
          kind: 'motion_hardcoded_duration',
          file: rel,
          line,
          detail: 'Avoid hardcoded Tailwind duration-<N>; use duration-[var(--kv-dur-fast|normal|slow)].',
        })
      }
    }
  }
  return violations
}

const MANAGED_STATE_STRUCTS = [
  { file: 'src-tauri/src/state.rs', structName: 'AppState' },
  { file: 'src-tauri/src/bots/mod.rs', structName: 'Bots' },
  { file: 'src-tauri/src/im/mod.rs', structName: 'ImGateway' },
  { file: 'src-tauri/src/remote_web/mod.rs', structName: 'RemoteWebGateway' },
  { file: 'src-tauri/src/scheduled_tasks/mod.rs', structName: 'ScheduledTasks' },
]

export function checkAppStateEncapsulation(root) {
  const violations = []
  for (const { file, structName } of MANAGED_STATE_STRUCTS) {
    const statePath = path.join(root, file)
    if (!fs.existsSync(statePath)) continue
    const source = fs.readFileSync(statePath, 'utf8')
    const marker = `pub struct ${structName} {`
    const structBody = source.split(marker)[1]?.split('\n}')[0] ?? ''
    for (const rawLine of structBody.split('\n')) {
      const line = rawLine.trim()
      if (!line || line.startsWith('//') || line.startsWith('#')) continue
      if (line.startsWith('pub ') || line.startsWith('pub(')) {
        for (const forbidden of ['Mutex<', 'RwLock<', 'Atomic', 'HashMap<', 'BTreeMap<', 'HashSet<', 'BTreeSet<']) {
          if (line.includes(forbidden)) {
            violations.push({
              kind: 'app_state_public_primitive',
              file,
              line: 1,
              detail: `${structName} must encapsulate domain locks and maps behind owner handles: ${line}`,
            })
          }
        }
      }
    }
  }
  return violations
}

export function checkLegacyLintCeilings(root) {
  const violations = []
  if (LEGACY_SHADCN_RESTYLE_FILES.length > 55) {
    violations.push({
      kind: 'legacy_restyle_ceiling_exceeded',
      file: 'eslint.config.mjs',
      line: 1,
      detail: `LEGACY_SHADCN_RESTYLE_FILES grew to ${LEGACY_SHADCN_RESTYLE_FILES.length} (max 55). Fix new files instead of allowlisting.`,
    })
  }
  if (LEGACY_SHADCN_RAW_COLOR_FILES.length > 46) {
    violations.push({
      kind: 'legacy_raw_color_ceiling_exceeded',
      file: 'eslint.config.mjs',
      line: 1,
      detail: `LEGACY_SHADCN_RAW_COLOR_FILES grew to ${LEGACY_SHADCN_RAW_COLOR_FILES.length} (max 46). Use semantic theme tokens instead of allowlisting.`,
    })
  }
  for (const rel of [...new Set([...LEGACY_SHADCN_RESTYLE_FILES, ...LEGACY_SHADCN_RAW_COLOR_FILES])]) {
    if (!fs.existsSync(path.join(root, rel))) {
      violations.push({
        kind: 'stale_legacy_lint_entry',
        file: 'eslint.config.mjs',
        line: 1,
        detail: `Remove deleted file from ESLint legacy list: ${rel}`,
      })
    }
  }
  return violations
}

const DEFAULT_MARKDOWN_LINK_DOCS = [
  'AGENTS.md',
  'README.md',
  'README.en.md',
  'CONTEXT.md',
  'PRODUCT.md',
  'docs/ARCHITECTURE.md',
  'docs/architecture-state-ownership.md',
  'docs/backup.md',
  'docs/engineering-standards.md',
  'docs/im-channels.md',
  'docs/RELEASE_PACKAGING.md',
]

export function checkMarkdownLinks(root, docRelPaths = DEFAULT_MARKDOWN_LINK_DOCS) {
  const violations = []
  const linkRe = /\[[^\]]*\]\(([^)#\s]+)(?:#[^)]*)?\)/g
  for (const rel of docRelPaths) {
    const full = path.join(root, rel)
    if (!fs.existsSync(full)) continue
    const raw = fs.readFileSync(full, 'utf8').replace(/```[\s\S]*?```/g, '')
    for (const match of raw.matchAll(linkRe)) {
      const target = match[1]
      if (/^(?:https?:|mailto:|file:|conversation:)/i.test(target)) continue
      const resolved = path.resolve(path.dirname(full), target)
      if (!fs.existsSync(resolved)) {
        const line = raw.slice(0, match.index).split('\n').length
        violations.push({
          kind: 'broken_markdown_link',
          file: rel,
          line,
          detail: `Broken relative link target: ${target}`,
        })
      }
    }
  }
  return violations
}

export function validateCommitMessage(message) {
  const trimmed = message.trim()
  const [header = ''] = trimmed.split(/\r?\n/, 1)
  const violations = []
  if (!COMMIT_HEADER_RE.test(header)) {
    violations.push('Commit subject must follow `type(scope): summary` (e.g. `feat(chat): ...` or `fix(agent): ...`).')
  }
  if (BANNED_COMMIT_MIMICRY_RE.test(trimmed)) {
    violations.push('Commit message must describe Kivio behavior directly without external-project mimicry phrases (e.g. "modeled on T3", "align with OMP", "参考/对齐/模仿 ...").')
  }
  return violations
}

export function checkNoNewKeyringUsage(root) {
  const violations = []
  const rsFiles = [
    ...walkFiles(path.join(root, 'src-tauri/src'), (name) => name.endsWith('.rs')),
    ...walkFiles(path.join(root, 'crates'), (name) => name.endsWith('.rs')),
  ]
  for (const file of rsFiles) {
    const rel = relPath(root, file)
    if (LEGACY_KEYRING_MIGRATION_ALLOWLIST.has(rel)) continue
    const stripped = stripJsComments(fs.readFileSync(file, 'utf8'))
    for (const match of stripped.matchAll(/\b(?:use\s+keyring\b|keyring::)/g)) {
      const line = stripped.slice(0, match.index).split('\n').length
      violations.push({
        kind: 'os_keyring_forbidden',
        file: rel,
        line,
        detail: 'OS Keychain / `keyring` crate is strictly forbidden; store credentials in app_data_dir() private JSON files (0700 dir / 0600 file).',
      })
    }
  }
  return violations
}

export function collectEngineeringViolations(root) {
  return [
    ...checkCssInvariants(root),
    ...checkTsMotionAndScrollbarInvariants(root),
    ...checkAppStateEncapsulation(root),
    ...checkNoNewKeyringUsage(root),
    ...checkLegacyLintCeilings(root),
    ...checkMarkdownLinks(root),
  ]
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
  const commitMsgFlag = process.argv.indexOf('--commit-msg')
  if (commitMsgFlag !== -1) {
    const msgArg = process.argv[commitMsgFlag + 1] ?? ''
    const msg = fs.existsSync(msgArg) ? fs.readFileSync(msgArg, 'utf8') : msgArg
    const issues = validateCommitMessage(msg)
    if (issues.length > 0) {
      for (const issue of issues) console.error(`Commit message violation: ${issue}`)
      process.exit(1)
    }
    console.log('Commit message check passed.')
    process.exit(0)
  }

  const violations = collectEngineeringViolations(root)
  if (violations.length > 0) {
    console.error('Engineering invariant violations:')
    for (const v of violations) {
      console.error(`  [${v.kind}] ${v.file}:${v.line} — ${v.detail}`)
    }
    process.exit(1)
  }
  console.log('Engineering invariants passed (CSS controls, scrollbars, motion tokens, AppState encapsulation, no OS keyring, doc links).')
}
