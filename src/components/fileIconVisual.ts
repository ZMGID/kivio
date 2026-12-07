import { createFileTreeIconResolver, getBuiltInSpriteSheet } from '@pierre/trees'

type FileKindVisual = {
  label: string
  iconClass: string
  wellClass: string
}

export const fileIconResolver = createFileTreeIconResolver('complete')
export const fileIconColors = new Map(Object.entries({
  'astro vite': 'text-purple-600 dark:text-purple-400',
  'babel browserslist javascript': 'text-yellow-600 dark:text-yellow-300',
  'bash markdown svgo vue': 'text-green-600 dark:text-green-400',
  'biome c cpp css docker eslint python typescript vscode webpack': 'text-blue-600 dark:text-blue-400',
  'bootstrap sass stylelint terraform wasm': 'text-violet-600 dark:text-violet-400',
  'bun': 'text-stone-600 dark:text-stone-400',
  'claude html json rust svg swift zig zip': 'text-orange-600 dark:text-orange-400',
  'database': 'text-purple-600 dark:text-purple-400',
  'git graphql image npm postcss ruby svelte yml': 'text-rose-600 dark:text-rose-400',
  'go mcp oxc prettier react table tailwind': 'text-cyan-600 dark:text-cyan-400',
}).flatMap(([tokens, color]) => tokens.split(' ').map<[string, string]>(token => [token, color])))

const CODE_EXTS = new Set([
  'ts', 'tsx', 'mts', 'cts', 'js', 'jsx', 'mjs', 'cjs',
  'py', 'rs', 'go', 'java', 'kt', 'kts', 'c', 'h', 'cc', 'cpp', 'cxx', 'hpp',
  'rb', 'php', 'swift', 'html', 'htm', 'css', 'scss', 'less', 'vue', 'svelte',
  'sh', 'bash', 'zsh', 'ps1', 'bat', 'sql',
])

function extensionOf(name: string): string {
  const slash = Math.max(name.lastIndexOf('/'), name.lastIndexOf('\\'))
  const base = slash >= 0 ? name.slice(slash + 1) : name
  const dot = base.lastIndexOf('.')
  if (dot <= 0 || dot === base.length - 1) return ''
  return base.slice(dot + 1).toLowerCase()
}

export function ensureFileIconSprite() {
  if (typeof document === 'undefined' || document.getElementById('kivio-file-icon-sprite')) return
  const sprite = document.createElement('div')
  sprite.id = 'kivio-file-icon-sprite'
  sprite.style.cssText = 'position:absolute;width:0;height:0;overflow:hidden;pointer-events:none'
  sprite.setAttribute('aria-hidden', 'true')
  // Only the pinned package's built-in SVG enters the document, never file names or content.
  sprite.innerHTML = getBuiltInSpriteSheet('complete')
  document.body.prepend(sprite)
}

export function createFileIconElement(name: string, folder = false, size = 15): SVGSVGElement {
  ensureFileIconSprite()
  const svgNs = 'http://www.w3.org/2000/svg'
  const svg = document.createElementNS(svgNs, 'svg')
  svg.setAttribute('aria-hidden', 'true')
  svg.setAttribute('focusable', 'false')
  svg.setAttribute('width', String(size))
  svg.setAttribute('height', String(size))
  svg.setAttribute('viewBox', folder ? '0 0 24 24' : '0 0 16 16')
  if (folder) {
    svg.setAttribute('fill', 'none')
    svg.setAttribute('stroke', 'currentColor')
    svg.setAttribute('stroke-width', '2')
    svg.setAttribute('stroke-linecap', 'round')
    svg.setAttribute('stroke-linejoin', 'round')
    svg.setAttribute('class', `inline-block shrink-0 ${folderKindVisual().iconClass}`)
    const path = document.createElementNS(svgNs, 'path')
    path.setAttribute('d', 'M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z')
    svg.append(path)
    return svg
  }
  const visual = fileKindVisual(name)
  const icon = fileIconResolver.resolveIcon('file-tree-icon-file', name.replace(/\\/g, '/'))
  const colorClass = fileIconColors.get(icon.token ?? '') ?? visual.iconClass
  svg.setAttribute('class', `inline-block shrink-0 ${colorClass}`)
  const useEl = document.createElementNS(svgNs, 'use')
  useEl.setAttribute('href', `#${icon.name}`)
  svg.append(useEl)
  return svg
}

export function createCommandGlyphElement(kind: 'skill' | 'command', size = 14): SVGSVGElement {
  const svgNs = 'http://www.w3.org/2000/svg'
  const svg = document.createElementNS(svgNs, 'svg')
  svg.setAttribute('aria-hidden', 'true')
  svg.setAttribute('focusable', 'false')
  svg.setAttribute('width', String(size))
  svg.setAttribute('height', String(size))
  svg.setAttribute('viewBox', '0 0 24 24')
  svg.setAttribute('fill', 'none')
  svg.setAttribute('stroke', 'currentColor')
  svg.setAttribute('stroke-width', '1.85')
  svg.setAttribute('stroke-linecap', 'round')
  svg.setAttribute('stroke-linejoin', 'round')
  svg.setAttribute('class', 'inline-block shrink-0')
  const paths = kind === 'skill'
    ? [
        'M15 8 H10',
        'M15 12 H10',
        'M19 17 V5 A2 2 0 0 0 17 3 H4',
        'M8 21 H20 A2 2 0 0 0 22 19 V18 A1 1 0 0 0 21 17 H11 A1 1 0 0 0 10 18 V19 A2 2 0 1 1 6 19 V5 A2 2 0 1 0 2 5 V7 A1 1 0 0 0 3 8 H6',
      ]
    : ['m4 17 6-6-6-6', 'M12 19h8']
  for (const d of paths) {
    const p = document.createElementNS(svgNs, 'path')
    p.setAttribute('d', d)
    svg.append(p)
  }
  return svg
}

export function isSourceCodeFile(name: string): boolean {
  return CODE_EXTS.has(extensionOf(name))
}

export function folderKindVisual(): FileKindVisual {
  return {
    label: 'FOLDER',
    iconClass: 'text-[var(--text-muted)]',
    wellClass: 'bg-neutral-500/10',
  }
}

export function fileKindVisual(name: string): FileKindVisual {
  const ext = extensionOf(name)
  const label = ext ? ext.toUpperCase() : 'FILE'
  if (ext === 'pdf') {
    return { label, iconClass: 'text-red-500 dark:text-red-400', wellClass: 'bg-red-500/10 dark:bg-red-400/15' }
  }
  if (ext === 'doc' || ext === 'docx') {
    return { label, iconClass: 'text-blue-600 dark:text-blue-400', wellClass: 'bg-blue-500/10 dark:bg-blue-400/15' }
  }
  if (ext === 'xls' || ext === 'xlsx' || ext === 'xlsm' || ext === 'csv' || ext === 'tsv') {
    return { label, iconClass: 'text-emerald-600 dark:text-emerald-400', wellClass: 'bg-emerald-500/10 dark:bg-emerald-400/15' }
  }
  if (ext === 'ppt' || ext === 'pptx') {
    return { label, iconClass: 'text-orange-500 dark:text-orange-400', wellClass: 'bg-orange-500/10 dark:bg-orange-400/15' }
  }
  if (ext === 'zip' || ext === 'tar' || ext === 'gz' || ext === '7z' || ext === 'rar') {
    return { label, iconClass: 'text-amber-600 dark:text-amber-400', wellClass: 'bg-amber-500/10 dark:bg-amber-400/15' }
  }
  if (ext === 'json' || ext === 'jsonc' || ext === 'yaml' || ext === 'yml' || ext === 'toml') {
    return { label, iconClass: 'text-amber-500 dark:text-amber-400', wellClass: 'bg-amber-500/10 dark:bg-amber-400/15' }
  }
  if (ext === 'mp3' || ext === 'wav' || ext === 'm4a' || ext === 'flac' || ext === 'ogg' || ext === 'aac') {
    return { label, iconClass: 'text-violet-500 dark:text-violet-400', wellClass: 'bg-violet-500/10 dark:bg-violet-400/15' }
  }
  if (ext === 'mp4' || ext === 'mov' || ext === 'webm' || ext === 'mkv' || ext === 'avi') {
    return { label, iconClass: 'text-fuchsia-500 dark:text-fuchsia-400', wellClass: 'bg-fuchsia-500/10 dark:bg-fuchsia-400/15' }
  }
  if (CODE_EXTS.has(ext)) {
    return { label, iconClass: 'text-sky-500 dark:text-sky-400', wellClass: 'bg-sky-500/10 dark:bg-sky-400/15' }
  }
  if (ext === 'md' || ext === 'markdown' || ext === 'txt' || ext === 'log') {
    return { label, iconClass: 'text-neutral-500', wellClass: 'bg-neutral-500/10' }
  }
  return { label, iconClass: 'text-neutral-500', wellClass: 'bg-neutral-500/10' }
}
