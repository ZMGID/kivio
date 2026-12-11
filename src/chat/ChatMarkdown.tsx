import { createContext, isValidElement, memo, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ComponentPropsWithoutRef, type ReactNode } from 'react'
import { useT } from '../components/i18n'
import { createPortal } from 'react-dom'
import { Code2, ExternalLink, Eye, Loader2, Terminal } from 'lucide-react'
import { SkillIcon } from '../settings/public/icons'
import type { BlockProps, Components, UrlTransform } from 'streamdown'
import { Block, defaultRehypePlugins, defaultRemarkPlugins, normalizeHtmlIndentation, parseMarkdownIntoBlocks } from 'streamdown'
import 'streamdown/styles.css'
import remend, { type RemendOptions } from 'remend'
import type { PluggableList, Plugin } from 'unified'
import type { Root } from 'hast'
import { toString as markdownText } from 'mdast-util-to-string'
import { cjk } from '@streamdown/cjk'
import remarkCjkFriendlyGfmStrikethrough from 'remark-cjk-friendly-gfm-strikethrough'
import remarkBreaks from 'remark-breaks'
import { markdownMathPlugin, MARKDOWN_MATH_TAG, preloadMarkdownMathWhenIdle } from './markdownMathPlugin'
import { MarkdownMath } from './MarkdownMath'
import { remarkLiteralUnderscore } from './markdownUtils'
import { MarkdownErrorBoundary } from './MarkdownErrorBoundary'
import type { ChatToolArtifact } from './types'
import { artifactDataUrl, isImageArtifact } from './artifacts'
import { artifactReferenceId } from './artifactReferences'
import { artifactId } from './artifactPresentation'
import { ArtifactFileChip } from './GeneratedFileArtifacts'
import { FileKindIcon } from './fileChip'
import { useFileLocationMenu } from './useFileLocationMenu'
import { FileIcon } from '../components/FileIcon'
import { isSourceCodeFile } from '../components/fileIconVisual'
import { BotAvatar } from './bots/BotAvatar'
import { isVeryLightHex } from './bots/botAvatarUtils'
import { normalizeBotMentionsForMarkdown, resolveBotByRef, resolveBotInkColor, useBotsSnapshot } from './bots/botsStore'
import {
  normalizePluginMentionsForMarkdown,
  resolvePluginByRef,
  useComposerPlugins,
  type ComposerPluginItem,
} from './composerPluginsStore'
import { PluginEntityIcon } from './PluginEntityIcon'
import { OpenDelegatedConversation } from './delegation'
import { parseInlineCommandOrSkill, parseInlineFileReference, type ParsedInlineFileRef } from './slashCommands'
import type { BotSummary } from '../api/botContracts'
import { requestDockPreview } from './dock/dockPreview'
import { SiteIcon } from './linkSiteIcon'
import { loadArtifactDataUrl, loadAttachmentDataUrl, loadWorkspaceImagePreview } from './attachmentPreview'
import { openChatImageViewer } from './imageViewer'
import {
  decodeCodexFollowupPrompt,
  normalizeCodexDirectivesForMarkdown,
} from './codexMarkdownDirectives'
import { citationKey, citationMapsEqual, remarkCitations, type CitationKey, type CitationView } from './citations'
import { citationPopoverPosition, type CitationPopoverPosition } from './citationPopover'
import { isWebCitation } from './webSearchCitations'
import { ChatInlineImage } from './ChatInlineImage'
import { MarkdownStreamingContext } from './markdownStreaming'
import { isMessageNavigationEagerHydrate, remainingChatScrollQuietMs } from './messageNavigationStore'
import { LiveRevealContext, useRevealedText } from './streamReveal'
import { readSettledBlock, rememberSettledBlock } from './settledMarkdownBlocks'
import { buildMarkdownEntry, getSettledMarkdownCacheEntry, getSettledMarkdownOutline, type SettledMarkdownCacheEntry } from './settledMarkdownCache'
import {
  outlineItemsForSource,
  type MarkdownHeadingOutlineItem,
} from './markdownHeadingOutline'
import { ChatHeavyIsland } from './ChatHeavyIsland'
import { HtmlFrame } from './HtmlFrame'
import { readThemeKey, readThemeToken, useThemeKey } from './chatTheme'
import { getConversationTransitionSnapshot } from './conversationTransitionStore'
import { api } from '../api/tauri'
import { copyToClipboard } from '../utils/clipboard'
import { Button, IconButton } from '../components/Button'
import { kbOpenSource } from './knowledgeBase'
import { notifyError } from '../components/appNoticeStore'
import { CliCommandReport } from './CliCommandReport'
import { parseCliReport } from './cliCommandReportData'
import { isSvgSource, readSvgPreview } from './svgPreview'

interface ChatMarkdownProps {
  content: string
  artifacts?: ChatToolArtifact[]
  /** 用于把外置 artifact（path + 缩略图）还原成整图 */
  conversationId?: string | null
  onImageClick?: (src: string, alt: string, name?: string) => void
  variant?: 'default' | 'reasoning' | 'lens' | 'lens-muted'
  /** 引用：把答案里的 `[n]` 渲染成可点来源片段（n → KB 命中片段或联网来源）。 */
  citations?: Map<CitationKey, CitationView>
  /** 已完成助手回答才传入；ChatMarkdown 负责把同一份规范化 Markdown 的标题注册给消息目录。 */
  outlineSource?: ChatMarkdownOutlineSource
  /** 沙箱页面通过 window.sendPrompt(text) 回传消息时调用的会话发送入口。 */
  onSendPrompt?: (prompt: string) => void
}

const EMPTY_ARTIFACTS: ChatToolArtifact[] = []

export type MarkdownOutlineSourceUpdate = {
  ownerMessageId: string
  sourceId: string
  items: MarkdownHeadingOutlineItem[] | null
}

export type ChatMarkdownOutlineSource = {
  ownerMessageId: string
  sourceId: string
  onChange?: (update: MarkdownOutlineSourceUpdate) => void
}


// 变体只改外壳字号和颜色，聊天时间线的段落与列表排版由 chat-01-main.css 管理。
function markdownShellClass(variant: ChatMarkdownProps['variant']): string {
  switch (variant) {
    case 'reasoning':
      return 'chat-markdown chat-reasoning-markdown max-w-none break-words text-sm leading-relaxed text-neutral-400 dark:text-neutral-500'
    case 'lens':
      return 'chat-markdown max-w-none break-words text-[13px] leading-7 text-neutral-800'
    case 'lens-muted':
      return 'chat-markdown max-w-none break-words text-[12px] leading-6 text-neutral-500'
    default:
      return 'chat-markdown max-w-none break-words text-[15px] leading-[1.7] text-neutral-900'
  }
}

function codeChildrenToString(children: unknown): string {
  if (Array.isArray(children)) return children.map((child) => String(child ?? '')).join('')
  return typeof children === 'string' ? children : String(children ?? '')
}

type HighlightToken = {
  text: string
  className?: string
}

type TokenRule = {
  className: string
  pattern: RegExp
}

/** 语法高亮 token 色：浅色/暗色各一套，避免暗色主题下对比度不足。 */
const syntax = {
  comment: 'text-neutral-400 dark:text-neutral-500',
  string: 'text-success',
  keyword: 'text-blue-700 dark:text-blue-400',
  literal: 'text-warning',
  fn: 'text-cyan-700 dark:text-cyan-400',
  type: 'text-violet-700 dark:text-violet-400',
  number: 'text-orange-700 dark:text-orange-400',
  punct: 'text-neutral-500',
  tag: 'text-blue-700 dark:text-blue-400',
  attr: 'text-warning',
  selector: 'text-rose-700 dark:text-rose-400',
  atRule: 'text-cyan-700 dark:text-cyan-400',
  unit: 'text-orange-700 dark:text-orange-400',
  cssKw: 'text-violet-700 dark:text-violet-400',
}

const LANGUAGE_LABELS: Record<string, string> = {
  bash: 'Shell',
  cjs: 'JavaScript',
  css: 'CSS',
  html: 'HTML',
  js: 'JavaScript',
  javascript: 'JavaScript',
  json: 'JSON',
  jsx: 'JavaScript',
  markdown: 'Markdown',
  md: 'Markdown',
  mermaid: 'Mermaid',
  py: 'Python',
  python: 'Python',
  rs: 'Rust',
  rust: 'Rust',
  sh: 'Shell',
  shell: 'Shell',
  ts: 'TypeScript',
  tsx: 'TypeScript',
  typescript: 'TypeScript',
  xml: 'XML',
  yaml: 'YAML',
  yml: 'YAML',
}

const jsKeywords =
  'abstract|as|async|await|break|case|catch|class|const|continue|debugger|declare|default|delete|do|else|enum|export|extends|finally|for|from|function|get|if|implements|import|in|infer|instanceof|interface|keyof|let|module|namespace|new|of|private|protected|public|readonly|return|satisfies|set|static|super|switch|throw|try|type|typeof|var|void|while|with|yield'
const rustKeywords =
  'as|async|await|break|const|continue|crate|dyn|else|enum|extern|false|fn|for|if|impl|in|let|loop|match|mod|move|mut|pub|ref|return|self|Self|static|struct|super|trait|true|type|unsafe|use|where|while'
const pythonKeywords =
  'and|as|assert|async|await|break|class|continue|def|del|elif|else|except|False|finally|for|from|global|if|import|in|is|lambda|None|nonlocal|not|or|pass|raise|return|True|try|while|with|yield'

function normalizeCodeLanguage(language?: string): string {
  return (language ?? '').trim().toLowerCase().replace(/^language-/, '')
}

function codeLanguageLabel(language: string): string {
  if (!language) return 'Code'
  return LANGUAGE_LABELS[language] ?? language.toUpperCase()
}

function tokenPattern(source: string): RegExp {
  return new RegExp(source, 'y')
}

// 空白整段吞：**没有任何规则能以空白字符起头**（每条规则都以非空白字符类开头，`\b` 在空白位
// 也只会因后续字符类不匹配而失败），所以整段空白可以一次跳过，不必对每个空白字符把全部规则
// 都试一遍。缩进和换行在代码块里占比很大 —— 原来 5 万字符的代码要跑约 50 万次正则。
const WHITESPACE_RUN = /\s+/y

function scanTokens(code: string, rules: TokenRule[]): HighlightToken[] {
  const tokens: HighlightToken[] = []
  let index = 0
  // 无分类文本按「运行区间」攒着，末尾一次 slice 出来。原来是逐字符 `text +=`，
  // 长普通文本段会反复重建字符串。
  let plainStart = -1

  const flushPlain = (end: number) => {
    if (plainStart < 0) return
    tokens.push({ text: code.slice(plainStart, end) })
    plainStart = -1
  }

  while (index < code.length) {
    WHITESPACE_RUN.lastIndex = index
    const whitespace = WHITESPACE_RUN.exec(code)
    if (whitespace) {
      if (plainStart < 0) plainStart = index
      index += whitespace[0].length
      continue
    }

    let matched = false
    for (const rule of rules) {
      rule.pattern.lastIndex = index
      const match = rule.pattern.exec(code)
      if (!match?.[0]) continue
      flushPlain(index)
      tokens.push({ text: match[0], className: rule.className })
      index += match[0].length
      matched = true
      break
    }

    if (!matched) {
      if (plainStart < 0) plainStart = index
      index += 1
    }
  }

  flushPlain(code.length)
  return tokens
}

function cLikeRules(keywordSource: string): TokenRule[] {
  return [
    { className: syntax.comment, pattern: tokenPattern(String.raw`\/\/[^\n]*|\/\*[\s\S]*?\*\/`) },
    { className: syntax.string, pattern: tokenPattern(String.raw`'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
    { className: syntax.keyword, pattern: tokenPattern(String.raw`\b(?:${keywordSource})\b`) },
    { className: syntax.literal, pattern: tokenPattern(String.raw`\b(?:true|false|null|undefined|Some|None|Ok|Err)\b`) },
    { className: syntax.fn, pattern: tokenPattern(String.raw`\b[A-Za-z_$][\w$]*(?=\s*\()`) },
    { className: syntax.type, pattern: tokenPattern(String.raw`\b[A-Z][A-Za-z0-9_$]*\b`) },
    { className: syntax.number, pattern: tokenPattern(String.raw`\b(?:0x[\da-fA-F]+|\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)\b`) },
    { className: syntax.punct, pattern: tokenPattern(String.raw`=>|->|::|[{}()[\].,;:+\-*/%=&|!<>?]+`) },
  ]
}

function jsxRules(keywordSource: string): TokenRule[] {
  return [
    { className: syntax.comment, pattern: tokenPattern(String.raw`\/\/[^\n]*|\/\*[\s\S]*?\*\/`) },
    { className: syntax.string, pattern: tokenPattern(String.raw`'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
    { className: syntax.tag, pattern: tokenPattern(String.raw`<\/?[A-Za-z][\w:.-]*`) },
    { className: syntax.attr, pattern: tokenPattern(String.raw`\b[A-Za-z_:][\w:.-]*(?=\s*=)`) },
    { className: syntax.keyword, pattern: tokenPattern(String.raw`\b(?:${keywordSource})\b`) },
    { className: syntax.literal, pattern: tokenPattern(String.raw`\b(?:true|false|null|undefined)\b`) },
    { className: syntax.fn, pattern: tokenPattern(String.raw`\b[A-Za-z_$][\w$]*(?=\s*\()`) },
    { className: syntax.type, pattern: tokenPattern(String.raw`\b[A-Z][A-Za-z0-9_$]*\b`) },
    { className: syntax.number, pattern: tokenPattern(String.raw`\b(?:0x[\da-fA-F]+|\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)\b`) },
    { className: syntax.punct, pattern: tokenPattern(String.raw`\/?>|=>|[{}()[\].,;:+\-*/%=&|!<>?]+`) },
  ]
}

function looksLikeJsx(code: string): boolean {
  return /<\/?[A-Za-z][\w:.-]*(?:\s|>|\/>)/.test(code)
}

const CSS_RULES: TokenRule[] = [
  { className: syntax.comment, pattern: tokenPattern(String.raw`\/\*[\s\S]*?\*\/`) },
  { className: syntax.string, pattern: tokenPattern(String.raw`'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
  { className: syntax.selector, pattern: tokenPattern(String.raw`[#.][A-Za-z_][\w-]*`) },
  { className: syntax.atRule, pattern: tokenPattern(String.raw`@[A-Za-z-]+`) },
  { className: syntax.keyword, pattern: tokenPattern(String.raw`\b[A-Za-z-]+(?=\s*:)`) },
  { className: syntax.unit, pattern: tokenPattern(String.raw`#[\da-fA-F]{3,8}\b|\b\d+(?:\.\d+)?(?:px|rem|em|%|vh|vw|s|ms)?\b`) },
  { className: syntax.cssKw, pattern: tokenPattern(String.raw`\b(?:border-box|flex|grid|block|inline|none|relative|absolute|fixed|sticky|solid|transparent)\b`) },
  { className: syntax.punct, pattern: tokenPattern(String.raw`[{}():;,>+~*-]+`) },
]

const HTML_RULES: TokenRule[] = [
  { className: syntax.comment, pattern: tokenPattern(String.raw`<!--[\s\S]*?-->`) },
  { className: syntax.tag, pattern: tokenPattern(String.raw`<\/?[A-Za-z][\w:-]*`) },
  { className: syntax.attr, pattern: tokenPattern(String.raw`\b[A-Za-z_:][\w:.-]*(?=\=)`) },
  { className: syntax.string, pattern: tokenPattern(String.raw`'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
  { className: syntax.punct, pattern: tokenPattern(String.raw`\/?>|=`) },
]

const JSON_RULES: TokenRule[] = [
  { className: syntax.keyword, pattern: tokenPattern(String.raw`"(?:\\.|[^"\\])*"(?=\s*:)`) },
  { className: syntax.string, pattern: tokenPattern(String.raw`"(?:\\.|[^"\\])*"`) },
  { className: syntax.literal, pattern: tokenPattern(String.raw`\b(?:true|false|null)\b`) },
  { className: syntax.number, pattern: tokenPattern(String.raw`-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b`) },
  { className: syntax.punct, pattern: tokenPattern(String.raw`[{}[\]:,]+`) },
]

const PYTHON_RULES: TokenRule[] = [
  { className: syntax.comment, pattern: tokenPattern(String.raw`#[^\n]*`) },
  { className: syntax.string, pattern: tokenPattern(String.raw`'''[\s\S]*?'''|"""[\s\S]*?"""|'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
  { className: syntax.keyword, pattern: tokenPattern(String.raw`\b(?:${pythonKeywords})\b`) },
  { className: syntax.fn, pattern: tokenPattern(String.raw`\b[A-Za-z_]\w*(?=\s*\()`) },
  { className: syntax.number, pattern: tokenPattern(String.raw`\b\d+(?:\.\d+)?\b`) },
  { className: syntax.punct, pattern: tokenPattern(String.raw`[{}()[\].,;:+\-*/%=&|!<>?]+`) },
]

const SHELL_RULES: TokenRule[] = [
  { className: syntax.comment, pattern: tokenPattern(String.raw`#[^\n]*`) },
  { className: syntax.string, pattern: tokenPattern(String.raw`'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
  { className: syntax.keyword, pattern: tokenPattern(String.raw`\b(?:case|cat|cd|cp|do|done|echo|elif|else|esac|export|fi|for|function|git|grep|if|mkdir|mv|npm|rg|rm|sed|then|while)\b`) },
  { className: syntax.type, pattern: tokenPattern(String.raw`\$[A-Za-z_]\w*|\$\{[^}]+\}`) },
  { className: syntax.number, pattern: tokenPattern(String.raw`\b\d+\b`) },
  { className: syntax.punct, pattern: tokenPattern(String.raw`[|&;<>(){}[\]!*?=]+`) },
]

const RUST_RULES = cLikeRules(rustKeywords)
const JSX_RULES = jsxRules(jsKeywords)
const JS_RULES = cLikeRules(jsKeywords)

const FALLBACK_RULES: TokenRule[] = [
  { className: syntax.comment, pattern: tokenPattern(String.raw`\/\/[^\n]*|#[^\n]*|\/\*[\s\S]*?\*\/`) },
  { className: syntax.string, pattern: tokenPattern(String.raw`'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"`) },
  { className: syntax.number, pattern: tokenPattern(String.raw`\b\d+(?:\.\d+)?\b`) },
]

function rulesForLanguage(language: string, code = ''): TokenRule[] {
  if (language === 'css') return CSS_RULES
  if (language === 'html' || language === 'xml') return HTML_RULES
  if (language === 'json') return JSON_RULES
  if (language === 'py' || language === 'python') return PYTHON_RULES
  if (language === 'sh' || language === 'shell' || language === 'bash') return SHELL_RULES
  if (language === 'rust' || language === 'rs') return RUST_RULES
  if (language === 'jsx' || language === 'tsx') return JSX_RULES
  if (language === 'js' || language === 'javascript' || language === 'ts' || language === 'typescript') {
    return looksLikeJsx(code) ? JSX_RULES : JS_RULES
  }
  return FALLBACK_RULES
}

// 高亮结果缓存：键 = 语言 + 源码。虚拟列表会卸载屏外气泡，往回翻或切回同一会话时同一批
// 代码块会整批重新挂载 —— 一个大对话里有两百多个代码块，重扫 + 重建元素数组不便宜。
// 与 mermaidSvgCache / texCache 同一模式：用外部 Map 而非 useMemo（React 可能丢弃 useMemo）。
// React 元素是不可变描述符，跨挂载复用安全。
const highlightCache = new Map<string, ReactNode[]>()
const HIGHLIGHT_CACHE_MAX = 400

// 导出给 dock 文件查看器复用（逐行调用，块注释跨行会降级——查看器场景可接受）。
// 流式增长块不走这里：每个 delta 全文都变，扫描和 span 会在主线程上反复重建，
// 前缀写进 LRU 还会把已定稿条目挤掉。定稿后才扫描并按语言+源码缓存。
// eslint-disable-next-line react-refresh/only-export-components -- 纯函数 helper，热更新损失可接受
export function highlightCode(code: string, language: string) {
  const key = `${language}\n${code}`
  const cached = highlightCache.get(key)
  if (cached) {
    // LRU：命中挪到队尾。
    highlightCache.delete(key)
    highlightCache.set(key, cached)
    return cached
  }
  const rendered = scanTokens(code, rulesForLanguage(language, code)).map((token, index) => (
    token.className
      ? <span key={index} className={token.className}>{token.text}</span>
      : token.text
  ))
  highlightCache.set(key, rendered)
  if (highlightCache.size > HIGHLIGHT_CACHE_MAX) {
    const oldest = highlightCache.keys().next().value
    if (oldest !== undefined) highlightCache.delete(oldest)
  }
  return rendered
}

function normalizeCodeBlockText(code: string): string {
  return code.replace(/\n$/, '')
}

function ErrorDetails({ detail }: { detail: string }) {
  const t = useT()
  return (
    <details className="not-prose my-3 overflow-hidden rounded-md border border-red-200/80 bg-red-50/60 dark:border-red-900/70 dark:bg-red-950/20">
      <summary className="cursor-pointer select-none px-3 py-2 text-xs font-medium text-red-700 marker:text-red-400 dark:text-red-300 dark:marker:text-red-600">
        {t.chatMdErrorDetails}
      </summary>
      <pre className="custom-scrollbar m-0 max-h-64 overflow-auto border-t border-red-200/70 bg-transparent px-3 py-2 text-xs leading-5 text-red-800 dark:border-red-900/60 dark:text-red-200">
        <code className="whitespace-pre-wrap break-words font-mono">{normalizeCodeBlockText(detail)}</code>
      </pre>
    </details>
  )
}


function mermaidThemeVariables() {
  const surface = readThemeToken('--theme-surface', '#fdfcfa')
  const surfaceSoft = readThemeToken('--theme-surface-soft', '#f9f8f6')
  const surfaceMuted = readThemeToken('--theme-surface-muted', '#f4f3f1')
  const border = readThemeToken('--theme-surface-border', '#e2e1df')
  const borderStrong = readThemeToken('--theme-surface-border-strong', '#d2d1cf')
  const text = readThemeToken('--text', '#1d1d1f')
  const muted = readThemeToken('--text-muted', '#6b6b73')
  const accent = readThemeToken('--accent', '#2f6ff0')
  const accentSoft = readThemeToken('--accent-soft', '#e6efff')
  return {
    // 画布透明，卡片底色由外层 bg-[var(--bg-input)] 提供，不另铺一层白底。
    background: 'transparent',
    primaryColor: surfaceMuted,
    primaryBorderColor: borderStrong,
    primaryTextColor: text,
    secondaryColor: surfaceSoft,
    secondaryBorderColor: border,
    secondaryTextColor: text,
    tertiaryColor: surface,
    tertiaryBorderColor: border,
    tertiaryTextColor: text,
    lineColor: muted,
    textColor: text,
    mainBkg: surface,
    secondBkg: surfaceSoft,
    nodeBkg: surfaceMuted,
    nodeBorder: borderStrong,
    clusterBkg: surfaceSoft,
    clusterBorder: borderStrong,
    titleColor: text,
    edgeLabelBackground: surface,
    actorBkg: surfaceMuted,
    actorBorder: borderStrong,
    actorTextColor: text,
    actorLineColor: muted,
    signalColor: muted,
    signalTextColor: text,
    labelBoxBkgColor: surface,
    labelTextColor: text,
    noteBkgColor: accentSoft,
    noteTextColor: text,
    noteBorderColor: accent,
    fontFamily: 'ui-sans-serif, system-ui, sans-serif',
  }
}

type SharedCodeViewportObserver = {
  observer: IntersectionObserver
  callbacks: Map<Element, (entry: IntersectionObserverEntry) => void>
}
const sharedCodeViewportObservers = new WeakMap<Element, SharedCodeViewportObserver>()

function observeCodeBlockNearViewport(
  viewport: Element,
  figure: HTMLElement,
  callback: (entry: IntersectionObserverEntry) => void,
): () => void {
  let shared = sharedCodeViewportObservers.get(viewport)
  if (!shared) {
    const callbacks = new Map<Element, (entry: IntersectionObserverEntry) => void>()
    const observer = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        callbacks.get(entry.target)?.(entry)
      }
    }, { root: viewport, rootMargin: '640px 0px' })
    shared = { observer, callbacks }
    sharedCodeViewportObservers.set(viewport, shared)
  }
  shared.callbacks.set(figure, callback)
  shared.observer.observe(figure)
  return () => {
    shared.callbacks.delete(figure)
    shared.observer.unobserve(figure)
    if (shared.callbacks.size === 0) {
      shared.observer.disconnect()
      sharedCodeViewportObservers.delete(viewport)
    }
  }
}

function highlightNearViewport(code: string) {
  return code.length > 1024 && typeof IntersectionObserver !== 'undefined'
}

function CodeBlock({ code, language, actions }: { code: string; language: string; actions?: ReactNode }) {
  const t = useT()
  const normalizedCode = useMemo(() => normalizeCodeBlockText(code), [code])
  // 上下文为 true 时只放转义后的全文，不调用 highlightCode。Block memo 不订阅这个上下文，
  // 所以这里自己读：定稿变 false 后仍会重渲，再走缓存高亮。岛一旦 hydrate 不拆这块，<pre>/<code> 仍在。
  const streaming = useContext(MarkdownStreamingContext)
  const figureRef = useRef<HTMLElement>(null)
  const hasCachedTokens = highlightCache.has(`${language}\n${normalizedCode}`)
  const [approached, setApproached] = useState(hasCachedTokens)
  // A single virtual message can contain many screens of code. Keep its full
  // selectable text and toolbar in layout, and mount the expensive token spans
  // just ahead of the reader. Keep them mounted when scrolling back.
  const waitForViewport = !hasCachedTokens && highlightNearViewport(code)
  useEffect(() => {
    const figure = figureRef.current
    if (streaming || !waitForViewport || approached || !figure) return
    const viewport = figure.closest('.chat-scroll-viewport')
    if (!viewport) {
      setApproached(true)
      return
    }
    let settleTimer: number | undefined
    const clearTimer = () => {
      if (settleTimer !== undefined) {
        window.clearTimeout(settleTimer)
        settleTimer = undefined
      }
    }
    const scheduleApproach = () => {
      clearTimer()
      if (import.meta.env.MODE !== 'test' && !isMessageNavigationEagerHydrate()) {
        const waitMs = remainingChatScrollQuietMs()
        if (waitMs > 0) {
          settleTimer = window.setTimeout(scheduleApproach, waitMs)
          return
        }
      }
      setApproached(true)
    }
    const unobserve = observeCodeBlockNearViewport(viewport, figure, (entry) => {
      if (entry.isIntersecting) scheduleApproach()
      else clearTimer()
    })
    return () => {
      clearTimer()
      unobserve()
    }
  }, [approached, streaming, waitForViewport])
  const highlighted = useMemo(
    () => (streaming || (waitForViewport && !approached) ? null : highlightCode(normalizedCode, language)),
    [approached, normalizedCode, language, streaming, waitForViewport],
  )
  const [copied, setCopied] = useState(false)

  const handleCopy = async () => {
    const ok = await copyToClipboard(normalizedCode)
    if (!ok) return
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1600)
  }

  // 无独立头栏：语言 + 复制浮在右上。长行横向滚动时会从按钮下穿过，
  // 所以控件要有不透明底；首行用 pt 让开控件高度，避免和 "Code / 复制" 叠字。
  //
  // 语言标签和复制图标都用**伪元素**画（`.kv-code-toolbar::before` 取 data-code-lang，
  // `.kv-copy-glyph` 的 ::before/::after 画两个方块或一个勾）。伪元素不进 DOM 树，
  // 而一个大对话里有两百多个代码块：原来每块是 figure + 工具条 div + 语言 span + button
  // + lucide svg + svg 内的 rect/path + pre + code = 9 个节点，现在 6 个。
  // 每块省 3 个节点，231 块省约 700 个。
  return (
    <figure ref={figureRef} className="not-prose relative my-3 overflow-hidden rounded-lg border border-[var(--border-input)] bg-[var(--bg-input)] text-neutral-950 shadow-sm">
      <div
        className="kv-code-toolbar absolute right-1.5 top-1.5 z-10 flex items-center gap-1 rounded-md bg-[var(--bg-input)] pl-2"
        data-code-lang={codeLanguageLabel(language)}
      >
        {actions}
        <IconButton
          size="sm"
          onClick={() => void handleCopy()}
          label={copied ? t.chatMessageCopied : t.chatMdCopyCode}
        >
          <span className={copied ? 'kv-copy-glyph is-copied' : 'kv-copy-glyph'} aria-hidden="true" />
        </IconButton>
      </div>
      <pre className="custom-scrollbar m-0 max-w-full overflow-x-auto bg-transparent px-4 pb-4 pt-10 text-[13px] leading-6 text-neutral-900">
        <code className="font-mono">{highlighted ?? normalizedCode}</code>
      </pre>
    </figure>
  )
}

function DeferredCodeBlock({ code, language }: { code: string; language: string }) {
  // 会话切换 / 导航·回底 settle / 流式中 / 流式结束短窗 / 已命中高亮缓存：同步 hydrate。
  // 挂载时读一次切换快照即可，避免订阅外部 store 让每次切换开关都重渲全屏所有代码块。
  const [conversationOpening] = useState(() => getConversationTransitionSnapshot().loading)
  const streaming = useContext(MarkdownStreamingContext)
  const normalizedCode = useMemo(() => normalizeCodeBlockText(code), [code])
  const hasCachedTokens = highlightCache.has(`${language}\n${normalizedCode}`)
  // ⚠️ fallback 必须与 CodeBlock 逐像素同几何：同 figure（my-3 + border）、同 pre
  // padding（pt-10 pb-4 px-4）、同 nowrap 横向滚动、渲染**全文**（不截断）。
  return (
    <ChatHeavyIsland
      minHeight={0}
      delayMs={180}
      eager={conversationOpening || streaming || hasCachedTokens || highlightNearViewport(code)}
      fallback={(
        <figure className="not-prose relative my-3 overflow-hidden rounded-lg border border-[var(--border-input)] bg-[var(--bg-input)] text-neutral-950 shadow-sm">
          <pre className="custom-scrollbar m-0 max-w-full overflow-x-auto bg-transparent px-4 pb-4 pt-10 text-[13px] leading-6 text-neutral-900">
            <code className="font-mono">{normalizedCode}</code>
          </pre>
        </figure>
      )}
    >
      <CodeBlock code={code} language={language} />
    </ChatHeavyIsland>
  )
}


let mermaidRenderCounter = 0

// 已渲染 mermaid SVG 的缓存：键 = 语义色板 + 源码。虚拟列表会卸载屏外的消息气泡，
// 往回翻时图会重新挂载；若每次都重新 import+parse+render，会出现 spinner(小)→大SVG 的高度
// 突变，导致 virtualizer 纠正滚动 → 抽搐/闪烁。缓存后命中即同步拿到完整 SVG，挂载时高度即确定，
// 消除回滚 jank。用外部 Map 而非 useMemo（React 可能在内存压力下丢弃 useMemo 缓存）。
const mermaidSvgCache = new Map<string, string>()
const MERMAID_SVG_CACHE_MAX = 80
function cacheMermaidSvg(key: string, svg: string) {
  if (mermaidSvgCache.has(key)) mermaidSvgCache.delete(key)
  mermaidSvgCache.set(key, svg)
  if (mermaidSvgCache.size > MERMAID_SVG_CACHE_MAX) {
    const oldest = mermaidSvgCache.keys().next().value
    if (oldest !== undefined) mermaidSvgCache.delete(oldest)
  }
}

function MermaidDiagramInner({
  normalizedCode,
  themeKey,
  cacheKey,
}: {
  normalizedCode: string
  themeKey: string
  cacheKey: string
}) {
  const t = useT()
  const renderBaseId = useRef('')
  const renderSeq = useRef(0)
  const themeKeyRef = useRef(themeKey)
  const [view, setView] = useState<'diagram' | 'source'>('diagram')
  // 初始即读缓存：命中则首帧就有完整 SVG（高度确定、无 spinner、无闪烁）。
  const [svg, setSvg] = useState(() => mermaidSvgCache.get(cacheKey) ?? '')
  const [paintedKey, setPaintedKey] = useState(() => (mermaidSvgCache.has(cacheKey) ? themeKey : ''))
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(() => !mermaidSvgCache.has(cacheKey))

  if (!renderBaseId.current) {
    mermaidRenderCounter += 1
    renderBaseId.current = `chat-mermaid-${mermaidRenderCounter}`
  }

  useEffect(() => {
    const themeChanged = themeKeyRef.current !== themeKey
    themeKeyRef.current = themeKey
    // 命中缓存：同步设回（处理主题/源码切换时的更新；首帧已由 useState 初始值覆盖）。无异步、无闪烁。
    const cached = mermaidSvgCache.get(cacheKey)
    if (cached) {
      setSvg(cached)
      setPaintedKey(themeKey)
      setError('')
      setLoading(false)
      return
    }
    // 色板变了先撤掉上一张 SVG。渲染期也会用 paintedKey 挡住旧图，避免提交前仍画出浅色图框。
    if (themeChanged) {
      setSvg('')
      setPaintedKey('')
      setLoading(true)
    }
    let cancelled = false
    let errorTimer: ReturnType<typeof setTimeout> | undefined
    renderSeq.current += 1
    const renderId = `${renderBaseId.current}-${renderSeq.current}`

    // 业界标准做法（Vercel AI 实践 / Open WebUI）：渲染前先用 mermaid.parse 校验。
    // suppressErrors=true 时非法/半截代码返回 false 而非抛错——流式中的不完整代码直接跳过
    // 渲染、不报错，语法完整时立刻 render。错误只在“代码已稳定仍解析失败”后才显示，
    // 不在流式途中报红。
    void (async () => {
      try {
        const { default: mermaid } = await import('mermaid')
        mermaid.initialize({
          startOnLoad: false,
          securityLevel: 'strict',
          theme: 'base',
          themeVariables: mermaidThemeVariables(),
        })
        const valid = await mermaid.parse(normalizedCode, { suppressErrors: true })
        if (cancelled) return
        if (valid) {
          const { svg: rendered } = await mermaid.render(renderId, normalizedCode)
          if (cancelled || readThemeKey() !== themeKey) return
          cacheMermaidSvg(cacheKey, rendered)
          setSvg(rendered)
          setPaintedKey(themeKey)
          setError('')
          setLoading(false)
        } else {
          // 尚不合法：可能流式未写完，也可能最终就是错的。先保持上一次结果/加载态、不报错；
          // 若 ~600ms 内代码不再变化仍不合法，视为“写完且确实有语法错”，取真实报错信息再显示。
          errorTimer = setTimeout(() => {
            void mermaid
              .parse(normalizedCode)
              .then(() => {
                if (!cancelled) setLoading(false)
              })
              .catch((err) => {
                if (cancelled) return
                setError(err instanceof Error ? err.message : String(err))
                setLoading(false)
              })
          }, 600)
        }
      } catch (err) {
        if (cancelled) return
        setError(err instanceof Error ? err.message : String(err))
        setLoading(false)
      }
    })()

    return () => {
      cancelled = true
      if (errorTimer) clearTimeout(errorTimer)
    }
  }, [cacheKey, themeKey, normalizedCode])

  // 与 CodeBlock 同风格：无独立头栏，"Mermaid" 标签 + 切换按钮悬浮在右上角。
  const toggle = (
    <IconButton
      size="sm"
      onClick={() => setView((current) => (current === 'diagram' ? 'source' : 'diagram'))}
      label={view === 'diagram' ? t.chatMsgViewSource : t.chatMdViewDiagram}
    >
      {view === 'diagram' ? <Code2 size={15} strokeWidth={2} /> : <Eye size={15} strokeWidth={2} />}
    </IconButton>
  )

  // 源码视图直接复用 CodeBlock（自带卡片 + Mermaid 标签 + 复制），切换按钮塞进它的角标行，
  // 不再套外层卡片（套了会读成「卡片里还有个卡片」）。
  if (view === 'source') {
    return <CodeBlock code={normalizedCode} language="mermaid" actions={toggle} />
  }

  if (error) {
    return (
      <>
        <div className="my-3 -mb-1 rounded-lg border border-red-100 bg-red-50 px-4 py-2 text-[12px] leading-5 text-red-600 dark:border-red-900/50 dark:bg-red-950/30 dark:text-red-300">
          {t.chatMdMermaidFailed}{error}
        </div>
        <CodeBlock code={normalizedCode} language="mermaid" />
      </>
    )
  }

  const diagramReady = !loading && paintedKey === themeKey && svg !== ''

  return (
    <figure
      data-chat-async-pending={diagramReady ? undefined : 'true'}
      className="not-prose relative my-3 overflow-hidden rounded-lg border border-[var(--border-input)] bg-[var(--bg-input)] text-neutral-950 shadow-sm"
    >
      <div className="absolute right-1.5 top-1.5 z-10 flex items-center gap-1 rounded-md bg-[var(--bg-input)] pl-2">
        <span className="text-[12px] leading-none text-neutral-400 dark:text-neutral-500">Mermaid</span>
        {toggle}
      </div>
      {diagramReady ? (
        <div
          className="custom-scrollbar max-w-full overflow-x-auto overflow-y-hidden [contain:content] bg-[var(--theme-surface)] px-4 pb-4 pt-10 [&>svg]:mx-auto [&>svg]:max-w-none"
          dangerouslySetInnerHTML={{ __html: svg }}
        />
      ) : (
        <div className="flex min-h-28 items-center justify-center gap-2 px-4 py-8 text-[13px] text-neutral-400 dark:text-neutral-500">
          <Loader2 size={15} className="animate-spin" />
          {t.chatMdRenderingDiagram}
        </div>
      )}
    </figure>
  )
}

function MermaidBlock({ code }: { code: string }) {
  const normalizedCode = useMemo(() => normalizeCodeBlockText(code), [code])
  const themeKey = useThemeKey()
  const cacheKey = `${themeKey}\n${normalizedCode}`
  const hasCached = mermaidSvgCache.has(cacheKey)
  const [conversationOpening] = useState(() => getConversationTransitionSnapshot().loading)

  // 将 import('mermaid') 与 mermaid.render() 放在 ChatHeavyIsland 内部，
  // 真正把非命中缓存的图表推迟到空闲帧；已缓存图和切会话首屏保持 eager 同步挂载。
  return (
    <ChatHeavyIsland
      minHeight={112}
      eager={conversationOpening || hasCached}
      fallback={
        <pre className="not-prose my-3 overflow-x-auto rounded-lg border border-[var(--border-input)] bg-[var(--bg-input)] px-4 py-3 font-mono text-[12px] leading-relaxed text-[var(--text-muted)]">
          {normalizedCode}
        </pre>
      }
    >
      <MermaidDiagramInner
        normalizedCode={normalizedCode}
        themeKey={themeKey}
        cacheKey={cacheKey}
      />
    </ChatHeavyIsland>
  )
}

function htmlPreviewSrcDoc(html: string): string {
  const trimmed = html.trim()
  if (!trimmed) return html

  if (/^(?:<!doctype\s+html[^>]*>\s*)?<html[\s>]/i.test(trimmed)) {
    let repaired = trimmed
    if (/<style[\s>]/i.test(repaired) && !/<\/style>/i.test(repaired)) {
      repaired += '\n</style>'
    }
    if (/<head[\s>]/i.test(repaired) && !/<\/head>/i.test(repaired)) {
      repaired += '\n</head>'
    }
    if (!/<body[\s>]/i.test(repaired)) {
      repaired += '\n<body></body>'
    }
    if (!/<\/body>/i.test(repaired)) {
      repaired += '\n</body>'
    }
    if (!/<\/html>/i.test(repaired)) {
      repaired += '\n</html>'
    }
    return repaired
  }

  return html
}

function HtmlCodePreview({ html }: { html: string }) {
  const t = useT()
  const { onSendPrompt } = useContext(MarkdownReferencesContext)
  const [view, setView] = useState<'preview' | 'source'>('preview')
  const [livePreview, setLivePreview] = useState(false)
  const [previewUrl, setPreviewUrl] = useState<string | null>(null)
  const [livePreviewUrl, setLivePreviewUrl] = useState<string | null>(null)
  const [failed, setFailed] = useState(false)
  // Avoid reloading the frame on every streaming delta; opt-in live preview streams DOM patches into one frame.
  const streaming = useContext(MarkdownStreamingContext)
  const showPreview = view === 'preview' && !streaming
  const showLiveStream = view === 'preview' && streaming && livePreview

  useEffect(() => {
    if (!showLiveStream) {
      setLivePreviewUrl(null)
      return
    }
    let active = true
    let id: string | null = null
    void api.createHtmlPreview('<!doctype html><html><head></head><body></body></html>').then((preview) => {
      id = preview.id
      if (active) setLivePreviewUrl(preview.url)
      else void api.releaseHtmlPreview(preview.id).catch(() => {})
    }).catch(() => {
      if (active) setLivePreview(false)
    })
    return () => {
      active = false
      if (id) void api.releaseHtmlPreview(id).catch(() => {})
    }
  }, [showLiveStream])

  useEffect(() => {
    if (!showPreview || !html) return
    let active = true
    let id: string | null = null
    setPreviewUrl(null)
    setFailed(false)
    void api.createHtmlPreview(html).then((preview) => {
      id = preview.id
      if (active) setPreviewUrl(preview.url)
      else void api.releaseHtmlPreview(preview.id).catch(() => {})
    }).catch(() => {
      if (active) setFailed(true)
    })
    return () => {
      active = false
      if (id) void api.releaseHtmlPreview(id).catch(() => {})
    }
  }, [html, showPreview])

  const openInBrowser = () => {
    void api.openHtmlPreview(htmlPreviewSrcDoc(html)).catch((error) => notifyError(`${t.chatMsgOpenPageFailed}${String(error)}`))
  }
  const source = (canReturn: boolean) => (
    <CodeBlock code={html} language="html" actions={<>
      {canReturn && <IconButton size="sm" onClick={() => setView('preview')} label={t.chatMdViewPreview}>
        <Eye size={14} strokeWidth={2} />
      </IconButton>}
      <IconButton size="sm" onClick={openInBrowser} label={t.chatMsgOpenInBrowser}>
        <ExternalLink size={14} strokeWidth={2} />
      </IconButton>
    </>} />
  )

  if (streaming) {
    return (
      <div className="not-prose my-3">
        <div className="flex items-center gap-2 text-[13px] text-[var(--text-muted)]" role="status">
          <Loader2 size={14} className="animate-spin" />
          <span>{t.chatMdGeneratingPage.replace('{n}', String(html.split('\n').length))}</span>
          {!livePreview && (
            <Button size="sm" variant="ghost" onClick={() => setLivePreview(true)}>
              {t.chatMdViewPreview}
            </Button>
          )}
        </div>
        {showLiveStream && (
          <HtmlFrame
            src={livePreviewUrl}
            liveHtml={htmlPreviewSrcDoc(html)}
            onOpenInBrowser={openInBrowser}
            onSendPrompt={onSendPrompt}
          />
        )}
      </div>
    )
  }
  if (view === 'source') return source(true)
  return <HtmlFrame src={previewUrl} fullscreenHtml={html} onSource={() => setView('source')} onOpenInBrowser={openInBrowser}
    onSendPrompt={onSendPrompt} failed={failed} fallback={source(false)} />
}

/** Decode complete SVG snapshots offscreen; an unfinished delta never clears the last picture. */
function SvgCodePreview({ source, language }: { source: string; language: string }) {
  const t = useT()
  const streaming = useContext(MarkdownStreamingContext)
  const [view, setView] = useState<'preview' | 'source'>('preview')
  const [analysis, setAnalysis] = useState(() => ({ source, result: readSvgPreview(source) }))
  const [frame, setFrame] = useState<{ url: string; svg: string } | null>(null)
  const [failed, setFailed] = useState(false)
  const latest = useRef({ source, streaming })
  const work = useRef({
    active: false,
    running: false,
    timer: undefined as number | undefined,
    runId: 0,
    epoch: 0,
    frame: null as { url: string; svg: string } | null,
    ratio: analysis.result.snapshot?.aspectRatio ?? null,
    urls: new Set<string>(),
  })

  const refresh = useCallback(async function refresh() {
    const state = work.current
    state.timer = undefined
    if (!state.active || state.running) return
    state.running = true
    const runId = ++state.runId
    const epoch = state.epoch
    const request = latest.current
    const result = readSvgPreview(request.source)
    setAnalysis({ source: request.source, result })
    const snapshot = result.snapshot
    if (snapshot && state.ratio === null) state.ratio = snapshot.aspectRatio
    try {
      if (!snapshot) return
      if (snapshot.svg === state.frame?.svg) {
        setFailed(false)
        return
      }
      const url = URL.createObjectURL(new Blob([snapshot.svg], { type: 'image/svg+xml' }))
      state.urls.add(url)
      const image = new Image()
      image.src = url
      try {
        await image.decode()
        if (!state.active || state.runId !== runId || state.epoch !== epoch) {
          URL.revokeObjectURL(url)
          state.urls.delete(url)
          return
        }
        state.frame = { url, svg: snapshot.svg }
        setFrame(state.frame)
        setFailed(false)
      } catch {
        URL.revokeObjectURL(url)
        state.urls.delete(url)
        if (state.active && state.runId === runId && state.epoch === epoch) setFailed(true)
      }
    } finally {
      if (state.runId === runId) {
        state.running = false
        if (state.active && (latest.current.source !== request.source || latest.current.streaming !== request.streaming)) {
          // Throttle, not debounce: continuous tokens must still produce pictures.
          state.timer = window.setTimeout(() => void refresh(), latest.current.streaming ? 120 : 0)
        }
      }
    }
  }, [])

  useEffect(() => {
    const state = work.current
    state.active = true
    return () => {
      state.active = false
      state.runId++
      state.running = false
      clearTimeout(state.timer)
      state.timer = undefined
      for (const url of state.urls) URL.revokeObjectURL(url)
      state.urls.clear()
      state.frame = null
    }
  }, [])
  useEffect(() => {
    if (!frame) return
    const state = work.current
    // Revoke the old URL only after React has committed its replacement.
    return () => {
      URL.revokeObjectURL(frame.url)
      state.urls.delete(frame.url)
    }
  }, [frame])
  useEffect(() => {
    const state = work.current
    if (!source.trimEnd().startsWith(latest.current.source.trimEnd())) {
      state.epoch++
      state.frame = null
      state.ratio = null
      setFrame(null)
      setFailed(false)
    }
    latest.current = { source, streaming }
    if (!streaming) {
      clearTimeout(state.timer)
      state.timer = undefined
    }
    if (!state.running && state.timer === undefined) {
      if (streaming) state.timer = window.setTimeout(() => void refresh(), 120)
      else void refresh()
    }
  }, [source, streaming, refresh])

  if (language === 'html' && analysis.source === source && analysis.result.kind === 'html') {
    return <HtmlCodePreview html={source} />
  }
  const snapshot = analysis.source === source ? analysis.result.snapshot : null
  const status = streaming ? t.chatMdSvgDrawing
    : snapshot?.complete && !failed ? frame?.svg === snapshot.svg ? 'SVG' : t.chatMdSvgLoading
      : t.chatMdSvgUnavailable
  return <>
    {view === 'source' ? <CodeBlock code={source} language={language} /> : (
      <div className="relative my-3 w-full overflow-hidden rounded-lg border border-[var(--border-input)] bg-neutral-50"
        style={{ aspectRatio: String(work.current.ratio ?? 16 / 9), maxHeight: 520 }}>
        {frame ? <img src={frame.url} alt={t.chatMdSvgPreview} className="absolute inset-0 h-full w-full object-contain" />
          : <div className="absolute inset-0 flex items-center justify-center text-[var(--color-muted-foreground)]"><Loader2 className={streaming ? 'animate-spin' : ''} size={20} aria-hidden="true" /></div>}
      </div>
    )}
    <div className="-mt-1 mb-2 flex items-center justify-between gap-2">
      <span role="status" className="text-xs text-[var(--color-muted-foreground)]">{status}</span>
      <div className="flex gap-0.5">
        <IconButton size="sm" onClick={() => setView((current) => current === 'preview' ? 'source' : 'preview')}
          label={view === 'preview' ? t.chatMsgViewSource : t.chatMdViewPreview}>
          {view === 'preview' ? <Code2 size={14} strokeWidth={2} /> : <Eye size={14} strokeWidth={2} />}
        </IconButton>
        <IconButton size="sm" onClick={() => void api.openHtmlPreview(source).catch((error) => console.error('Failed to open SVG preview:', error))}
          label={t.chatMsgOpenInBrowser}><ExternalLink size={14} strokeWidth={2} /></IconButton>
      </div>
    </div>
  </>
}

function MarkdownPre({ children }: { children?: ReactNode }) {
  // 流式与落库走**同一个** DeferredCodeBlock 外壳：流式下它 eager（`eager={streaming}`，
  // useState 初始化就 hydrated，没有 fallback 112px → 真身的高度跳变），但 island 的
  // 包装 div 与历史气泡一致。之前流式直接渲染裸 <figure>，settle 后 twin 多一层 div，
  // figure 的外边距与 Markdown 块间距折叠后会改变代码块高度，长回答结束时会整篇往下挪。
  const streaming = useContext(MarkdownStreamingContext)
  const child = Array.isArray(children) ? children[0] : children
  if (isValidElement<{ className?: string; children?: unknown }>(child)) {
    const languageMatch = /language-([\w-]+)/.exec(child.props.className ?? '')
    const language = normalizeCodeLanguage(languageMatch?.[1])
    const code = codeChildrenToString(child.props.children)
    if (language === 'kivio-cli-report') {
      const report = parseCliReport(code)
      if (report) return <CliCommandReport report={report} />
    }
    if (language === 'svg' || (language === 'html' && isSvgSource(code))) {
      return <SvgCodePreview source={code} language={language} />
    }
    if (language === 'html') {
      return <HtmlCodePreview html={code} />
    }
    if (language === 'mermaid') {
      // 流式中只显示源码：异步 mermaid.render 完成后的高度突变同样会触发底部闪动。
      if (streaming) return <CodeBlock code={code} language="mermaid" />
      return <MermaidBlock code={code} />
    }
    if (language === 'kivio-error-details') {
      return <ErrorDetails detail={code} />
    }
    return <DeferredCodeBlock code={code} language={language} />
  }
  return <DeferredCodeBlock code={codeChildrenToString(children)} language="" />
}

// Streamdown owns parsing, sanitization and URL transforms. This final component
// receives its actual rendered children and adds no DOM around the block.
function RenderedMarkdownBlock({ source, children }: { source?: string; children?: ReactNode }) {
  const streaming = useContext(MarkdownStreamingContext)
  useEffect(() => {
    if (!streaming && source) rememberSettledBlock(source, children)
  }, [children, source, streaming])
  return <>{children}</>
}

const renderedBlockTag = 'kivio-rendered-markdown'
// A paragraph of image links reads as a gallery. Keep links embedded in prose intact.
const markLocalImageLinks: Plugin<[], Root> = () => (tree) => {
  for (const paragraph of tree.children) {
    if (paragraph.type !== 'element' || paragraph.tagName !== 'p') continue
    const content = paragraph.children.filter(node => node.type !== 'text' || !/^[\s·•、,，|]*$/u.test(node.value))
    const links = content.filter(node => node.type === 'element' && node.tagName === 'a')
    if (!links.length || !content.every(node => node.type === 'element' && (
      node.tagName === 'br' || (node.tagName === 'a' && typeof node.properties.href === 'string'
        && localMarkdownImageTarget(decodeKivioInternalUrl(node.properties.href)))
    ))) continue
    for (const link of links) link.data = { ...link.data, previewAsImage: true }
    paragraph.children = content
  }
}

const captureMarkdownBlock: Plugin<[], Root> = () => (tree, file) => {
  tree.children = [{
    type: 'element', tagName: renderedBlockTag,
    properties: { source: String(file.value) },
    children: tree.children.filter(node => node.type !== 'doctype'),
  }]
}
const streamdownRehypePlugins: PluggableList = [
  ...Object.values(defaultRehypePlugins),
  markLocalImageLinks,
  captureMarkdownBlock,
  markdownMathPlugin.rehypePlugin,
]

function joinMarkdownClass(base: string, className?: string): string {
  return className ? `${base} ${className}` : base
}

type AstElementProps<T extends keyof React.JSX.IntrinsicElements> = ComponentPropsWithoutRef<T> & {
  node?: unknown
}

function stripAstNode<T extends { node?: unknown }>(props: T): Omit<T, 'node'> {
  const next = { ...props }
  delete next.node
  return next
}

// Streamdown 2.5 的内置标签包装器只比较 AST 起止行列（不含文本/children），非前缀修补或等长改写会卡在旧内容；
// 这里直接用普通无状态标签组件替代，让已挂载块原地更新文本，无需再通过换 key 卸载整块。
function markdownTag<T extends keyof React.JSX.IntrinsicElements>(
  Tag: T,
  baseClass: string,
  streamdownName: string,
) {
  const Element = Tag as React.ElementType
  return function MarkdownElement(props: AstElementProps<T>) {
    const { className, ...rest } = stripAstNode(props)
    return <Element className={joinMarkdownClass(baseClass, className)} data-streamdown={streamdownName} {...rest} />
  }
}

const MarkdownOrderedList = markdownTag('ol', 'list-inside list-decimal whitespace-normal [li_&]:pl-6', 'ordered-list')

function isEmptyFootnoteItem(item: ReactNode): boolean {
  if (!isValidElement<{ children?: ReactNode; 'data-footnote-backref'?: unknown }>(item)) return false
  const list = Array.isArray(item.props.children) ? item.props.children : [item.props.children]
  let hasContent = false
  let hasBackref = false
  for (const child of list) {
    if (!child) continue
    if (typeof child === 'string') {
      if (child.trim() !== '') hasContent = true
    } else if (isValidElement<{ children?: ReactNode; 'data-footnote-backref'?: unknown }>(child)) {
      if (child.props?.['data-footnote-backref'] !== undefined) {
        hasBackref = true
      } else {
        const nested = Array.isArray(child.props.children) ? child.props.children : [child.props.children]
        for (const grand of nested) {
          if (typeof grand === 'string' && grand.trim() !== '') { hasContent = true; break }
          if (isValidElement<{ 'data-footnote-backref'?: unknown }>(grand) && grand.props?.['data-footnote-backref'] === undefined) {
            hasContent = true
            break
          }
        }
      }
    }
  }
  return hasBackref && !hasContent
}

// streamdown Components 的 pre 签名在版本间不完全一致；功能组件只消费 children。
const markdownComponents = {
  [renderedBlockTag]: RenderedMarkdownBlock,
  pre: MarkdownPre,
  code: markdownTag('code', 'rounded bg-muted px-1.5 py-0.5 font-mono text-sm', 'inline-code'),
  p: (props: AstElementProps<'p'>) => {
    const { children, ...rest } = stripAstNode(props)
    const items = (Array.isArray(children) ? children : [children]).filter(item => item != null && item !== '')
    if (items.length === 1 && isValidElement<{ node?: { tagName?: string } }>(items[0]) && items[0].props.node?.tagName === 'img') {
      return <>{children}</>
    }
    return <p {...rest}>{children}</p>
  },
  strong: markdownTag('span', 'font-semibold', 'strong'),
  ol: MarkdownOrderedList,
  ul: markdownTag('ul', 'list-inside list-disc whitespace-normal [li_&]:pl-6', 'unordered-list'),
  li: markdownTag('li', 'py-1 [&>p]:inline', 'list-item'),
  hr: markdownTag('hr', 'my-6 border-border', 'horizontal-rule'),
  h1: markdownTag('h1', 'mt-6 mb-2 font-semibold text-3xl', 'heading-1'),
  h2: markdownTag('h2', 'mt-6 mb-2 font-semibold text-2xl', 'heading-2'),
  h3: markdownTag('h3', 'mt-6 mb-2 font-semibold text-xl', 'heading-3'),
  h4: markdownTag('h4', 'mt-6 mb-2 font-semibold text-lg', 'heading-4'),
  h5: markdownTag('h5', 'mt-6 mb-2 font-semibold text-base', 'heading-5'),
  h6: markdownTag('h6', 'mt-6 mb-2 font-semibold text-sm', 'heading-6'),
  blockquote: markdownTag('blockquote', 'my-4 border-muted-foreground/30 border-l-4 pl-4 text-muted-foreground italic', 'blockquote'),
  sup: markdownTag('sup', 'text-sm', 'superscript'),
  sub: markdownTag('sub', 'text-sm', 'subscript'),
  section: (props: AstElementProps<'section'> & { 'data-footnotes'?: unknown }) => {
    const { children, className, ...rest } = stripAstNode(props)
    if ('data-footnotes' in rest) {
      const filtered = Array.isArray(children)
        ? children.map((child) => {
            if (!isValidElement<{ children?: ReactNode }>(child) || child.type !== MarkdownOrderedList) return child
            const kept = (Array.isArray(child.props.children) ? child.props.children : [child.props.children])
              .filter(item => !isEmptyFootnoteItem(item))
            return kept.length === 0 ? null : { ...child, props: { ...child.props, children: kept } }
          })
        : children
      const hasAny = Array.isArray(filtered) ? filtered.some(item => item !== null) : filtered !== null
      return hasAny ? <section className={className} {...rest}>{filtered}</section> : null
    }
    return <section className={className} {...rest}>{children}</section>
  },
  [MARKDOWN_MATH_TAG]: ({ children, 'data-math': kind }: { children?: ReactNode; 'data-math'?: string }) => (
    <MarkdownMath tex={codeChildrenToString(children)} display={kind === 'display'} />
  ),

  // 表格：**每个单元格一个独立圆角块**，横竖都靠 border-spacing 的空隙分隔。
  // **没有任何边框线**，别加 border，也别给容器加外框。
  table: ({ children }) => (
    <div className="custom-scrollbar my-3 max-w-full overflow-x-auto">
      <table className="w-full min-w-[240px] border-separate [border-spacing:3px] text-[13px] leading-snug">
        {children}
      </table>
    </div>
  ),
  thead: markdownTag('thead', 'bg-muted/80', 'table-header'),
  tbody: markdownTag('tbody', 'divide-y divide-border', 'table-body'),
  tr: markdownTag('tr', 'border-border', 'table-row'),
  // `style` **必须透传**：markdown 的列对齐（`:---:` / `---:`）由 remark-gfm 转成单元格上的
  // `text-align` 内联样式。原来只接 `children`，对齐被整个丢掉 —— 声明了居中/右对齐的表格
  // 全部渲染成左对齐。内联样式优先级高于下面的 `text-left`，两者不冲突。
  th: ({ children, style }) => (
    <th
      style={style}
      className="rounded-md bg-[var(--bg-hover)] px-3 py-2 text-left font-semibold text-neutral-800"
    >
      {children}
    </th>
  ),
  td: ({ children, style }) => (
    <td
      style={style}
      className="rounded-md bg-neutral-500/[0.09] px-3 py-2 align-top text-neutral-700 dark:bg-neutral-400/[0.1]"
    >
      {children}
    </td>
  ),
  a: ({ href, children }) => <LinkAnchor href={typeof href === 'string' ? href : ''}>{children}</LinkAnchor>,
} as Components

function LinkAnchor({
  href,
  children,
  conversationId,
}: {
  href: string
  children?: ReactNode
  /** 相对路径链接要靠它在后端解析会话工作目录；没有就只能放弃打开（但仍不导航）。 */
  conversationId?: string | null
}) {
  const decodedHref = decodeKivioInternalUrl(href)
  const t = useT()
  const isWeb = /^https?:\/\//i.test(decodedHref)
  // 这些 scheme 保留 <a> 默认行为，由系统协议处理器接走（不会导航 webview 自身）。
  const isSystemScheme = /^(mailto|tel|sms):/i.test(decodedHref)
  // 页内锚点（目录跳转）保留默认行为：它不会导航走，只是滚动。
  const isHashOnly = decodedHref.startsWith('#')
  const localTarget = !isWeb && !isSystemScheme && !isHashOnly && decodedHref ? localLinkTarget(decodedHref) : null
  const safeHref = isWeb || isSystemScheme || isHashOnly || localTarget ? decodedHref : undefined
  const { onContextMenu, menu } = useFileLocationMenu(
    localTarget && !localTarget.folder && (conversationId || /^(?:[a-z]:[\\/]|\/)/i.test(localTarget.path))
      ? () => api.revealLocalFile(localTarget.path, conversationId)
      : undefined,
  )
  return (
    <>
    <a
      // 不能加 target="_blank"：WRY 的 new-window 处理在 WKWebView 委托层，
      // JS preventDefault 拦不住，会和下面的 openExternal 各开一个网页（双开）。
      href={safeHref || undefined}
      rel="noopener noreferrer"
      onContextMenu={onContextMenu}
      // Tailwind preflight 会抹掉 <a> 的颜色和下划线，不加样式链接与正文无法区分。
      className={localTarget
        ? 'cursor-pointer font-medium text-[var(--accent)] no-underline hover:underline hover:decoration-1 hover:underline-offset-[3px]'
        : 'cursor-pointer text-[var(--accent)] underline decoration-[color-mix(in_srgb,var(--accent)_35%,transparent)] decoration-1 underline-offset-[3px] transition-colors hover:decoration-[var(--accent)]'}
      onClick={(event) => {
        // 除了系统 scheme 和页内锚点，**一律**掐掉默认导航。<a> 的默认行为会把 Tauri
        // webview 自己导航走，整个聊天 UI（含未落盘的会话状态）随之消失——实测点一条 CLI
        // 生成的本地文件链接，窗口直接白掉。此前这里只挡 http(s)，本地文件链接（绝对路径 /
        // 相对路径）走的正是「放行默认导航」那条路。
        if (isSystemScheme || isHashOnly) return
        event.preventDefault()
        if (isWeb) {
          void api.openExternal(decodedHref).catch((err) => notifyError(t.chatMsgOpenLinkFailed + String(err)))
          return
        }
        if (!localTarget) return
        if (localTarget.preview && requestDockPreview(localTarget.path, { line: localTarget.line, conversationId })) return
        const path = localTarget.line !== undefined || !/^file:\/\//i.test(decodedHref)
          ? localTarget.path : decodedHref
        void api
          .openLocalFile(path, conversationId)
          .catch((err) => notifyError(t.chatMsgOpenLinkFailed + String(err)))
      }}
    >
      {isWeb && <SiteIcon url={decodedHref} />}
      {localTarget && <FileKindIcon name={localTarget.name} folder={localTarget.folder} />}
      {children}
    </a>
    {menu}
    </>
  )
}

function localLinkTarget(href: string) {
  const position = /(?:#L(\d+)(?:C\d+)?(?:-L?\d+(?:C\d+)?)?|:(\d+)(?:[:-]\d+)?)$/i.exec(href)
  let path = position ? href.slice(0, position.index) : href.replace(/(\.(?:md|markdown))#[^/\\]*$/i, '$1')
  if (/^sandbox:\/\//i.test(path)) {
    path = `/${path.slice('sandbox://'.length).replace(/^\/+/, '')}`
  } else if (/^sandbox:\//i.test(path)) {
    path = path.slice('sandbox:'.length)
  } else if (/^file:\/\//i.test(path)) {
    try {
      const url = new URL(path)
      if (url.hostname && url.hostname !== 'localhost') return null
      path = url.pathname
    } catch {
      return null
    }
  } else if (/^[a-z][\w+.-]*:/i.test(path) && !/^[a-z]:[\\/]/i.test(path)) {
    return null
  }
  path = safeDecodeURIComponent(path).replace(/^\/(?=[a-z]:[\\/])/i, '')
  if (/^[\\/]{2}/.test(path)) return null
  const folder = /[\\/]$/.test(path)
  const trimmed = path.replace(/[\\/]+$/, '')
  const name = trimmed.slice(Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\')) + 1)
  const extensionless = EXTENSIONLESS_FILES.has(name.toLowerCase())
  const looksLikeFile = /\.[^.]+$/.test(name) || extensionless
  const line = position ? Number(position[1] ?? position[2]) : undefined
  // HTML 页面默认交给系统浏览器打开；只有显式带行号（如 index.html:42 / #L42）时才在右侧栏查看源码。
  const preview = !folder
    && (line !== undefined || !BROWSER_DOCUMENT_SUFFIX.test(name))
    && (extensionless || isSourceCodeFile(name) || TEXT_FILE_SUFFIX.test(name))
  return { path, name, folder: folder || !looksLikeFile, preview, line }
}

const BROWSER_DOCUMENT_SUFFIX = /\.(?:html?|xhtml)$/i
const TEXT_FILE_SUFFIX = /\.(?:md|markdown|mdx|rst|txt|log|tex|bib|jsonc?|jsonl|ya?ml|toml|ini|cfg|conf|env|properties|xml|csv|tsv|lock|diff|patch|gitignore|gitattributes|editorconfig|cs|fs|dart|lua|pl|r|scala|gradle|clj|exs?|erl|hs|ml|mm?|s|asm|zig|proto|graphql|sass|styl|sol|tf|cmake|ipynb|fish|psm1|cmd|astro)$/i
const EXTENSIONLESS_FILES = new Set(['makefile', 'dockerfile', 'license', 'readme', 'changelog', 'procfile', 'gemfile', 'rakefile', 'justfile'])

/** 引用角标 `[n]`：点击弹出对应来源片段。KB 命中显示「文档 · 标题 · 正文」；
 *  联网来源显示「标题 · 域名 · 日期 · 摘要」，标题可点直接在浏览器打开。 */
function CitationChip({ n, hit }: { n: number; hit?: CitationView }) {
  const t = useT()
  const [open, setOpen] = useState(false)
  const [popoverPosition, setPopoverPosition] = useState<CitationPopoverPosition | null>(null)
  const triggerRef = useRef<HTMLSpanElement>(null)
  const popoverRef = useRef<HTMLSpanElement>(null)
  const web = isWebCitation(hit) ? hit : null
  const { kbId, docId } = hit && !isWebCitation(hit) ? hit : {}
  const openSource = kbId && docId
    ? () => void kbOpenSource(kbId, docId).catch((error) => notifyError(String(error)))
    : undefined

  useLayoutEffect(() => {
    if (!open) {
      setPopoverPosition(null)
      return
    }

    const place = () => {
      const trigger = triggerRef.current
      const popover = popoverRef.current
      if (!trigger || !popover) return
      setPopoverPosition(citationPopoverPosition(
        trigger.getBoundingClientRect(),
        popover.getBoundingClientRect(),
        { width: window.innerWidth, height: window.innerHeight },
      ))
    }

    place()
    window.addEventListener('resize', place)
    window.addEventListener('scroll', place, true)
    return () => {
      window.removeEventListener('resize', place)
      window.removeEventListener('scroll', place, true)
    }
  }, [open, hit])

  useEffect(() => {
    if (!open) return
    const onDown = (event: MouseEvent) => {
      const target = event.target as Node
      if (triggerRef.current?.contains(target) || popoverRef.current?.contains(target)) return
      setOpen(false)
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    document.addEventListener('keydown', onKeyDown)
    return () => {
      document.removeEventListener('mousedown', onDown)
      document.removeEventListener('keydown', onKeyDown)
    }
  }, [open])

  return (
    <>
      <span ref={triggerRef} className="inline-block align-baseline">
        <button
          type="button"
          onClick={() => setOpen((value) => !value)}
          className="mx-0.5 rounded bg-[var(--accent)]/15 px-1 align-baseline text-[0.82em] font-medium text-accent transition hover:bg-[var(--accent)]/25"
          aria-label={t.chatMdSource.replace('{n}', String(n))}
          aria-expanded={open}
        >
          [{n}]
        </button>
      </span>
      {open && createPortal(
        <span
          ref={popoverRef}
          role="dialog"
          aria-label={t.chatMdSource.replace('{n}', String(n))}
          className="custom-scrollbar fixed z-[200] block max-h-[calc(100vh-1rem)] w-80 max-w-[calc(100vw-1rem)] overflow-auto rounded-lg border border-[var(--border-input)] bg-[var(--bg-input)] p-2.5 text-left text-xs shadow-lg"
          style={{
            left: popoverPosition?.left ?? 0,
            top: popoverPosition?.top ?? 0,
            visibility: popoverPosition ? 'visible' : 'hidden',
          }}
          data-tauri-drag-region="false"
        >
          {web ? (
            <>
              <button
                type="button"
                onClick={() => {
                  void api.openExternal(web.url).catch((err) => console.error('openExternal failed', err))
                }}
                className="mb-1 flex w-full items-center gap-1 font-medium text-neutral-700 hover:underline"
                title={web.url}
              >
                <span className="shrink-0 rounded bg-[var(--accent)]/15 px-1 text-accent">[{n}]</span>
                <span className="min-w-0 flex-1 truncate text-left">{web.title}</span>
                <ExternalLink size={10.5} className="shrink-0 text-neutral-400 dark:text-neutral-500" />
              </button>
              <span className="mb-1 block truncate text-[11px] text-neutral-400 dark:text-neutral-500">
                {web.host}
                {web.publishedDate ? ` · ${web.publishedDate}` : ''}
              </span>
              {web.snippet && (
                <span className="custom-scrollbar block max-h-48 overflow-auto whitespace-pre-wrap break-words leading-relaxed text-neutral-600">
                  {web.snippet}
                </span>
              )}
            </>
          ) : hit && !isWebCitation(hit) ? (
            <>
              <span className="mb-1 flex items-center gap-1 font-medium text-neutral-700">
                <span className="shrink-0 rounded bg-[var(--accent)]/15 px-1 text-accent">[{n}]</span>
                <span className="truncate">
                  {openSource ? (
                    <button type="button" onClick={openSource} className="hover:underline" title={hit.docName}>
                      {hit.docName}
                    </button>
                  ) : hit.docName}
                  {hit.page ? ` · p. ${hit.page}` : ''}
                  {hit.headingPath ? ` · ${hit.headingPath}` : ''}
                </span>
              </span>
              <span className="custom-scrollbar block max-h-48 overflow-auto whitespace-pre-wrap break-words leading-relaxed text-neutral-600">
                {hit.text}
              </span>
            </>
          ) : (
            <span className="text-neutral-400">{t.chatMdSourceNotFound}</span>
          )}
        </span>,
        document.body,
      )}
    </>
  )
}

function safeDecodeURIComponent(value: string): string {
  try {
    return decodeURIComponent(value)
  } catch {
    return value
  }
}

function decodeKivioInternalUrl(value: string): string {
  const internalLink = /^https:\/\/kivio\.local\/__kivio-(file|local)\?target=(.*)$/i.exec(value)
  return internalLink ? safeDecodeURIComponent(internalLink[2]) : value
}

function artifactPathKey(name: string): string {
  return safeDecodeURIComponent(name).trim().replace(/\\/g, '/').replace(/^(?:\.\/)+/, '')
}

function isBrowserImageSrc(src: string): boolean {
  return /^(?:https?:|data:|blob:|tauri:|asset:|\/\/)/i.test(src)
}

function isLocalImageReference(src: string): boolean {
  return /^(?:file:|[a-z]:[\\/]|\/(?!\/)|\\\\)/i.test(src)
}

function localMarkdownImageTarget(src: string) {
  if (!src || src.startsWith('#') || isBrowserImageSrc(src)) return null
  const target = localLinkTarget(src)
  return target && isImageArtifact({ name: target.name, path: target.path }) ? target : null
}

const chatMarkdownUrlTransform: UrlTransform = (url) => {
  // LinkAnchor/MarkdownArtifactImage perform the app-level routing and artifact
  // lookup. Streamdown's default transform intentionally rejects file:/relative
  // URLs, which would turn those links into its "Blocked URL" placeholder before
  // our components get a chance to handle them.
  return url
}

function buildArtifactLookup(artifacts: ChatToolArtifact[]) {
  const byPath = new Map<string, ChatToolArtifact>()
  const byBasename = new Map<string, ChatToolArtifact>()
  for (const artifact of artifacts) {
    if (!artifact.name) continue
    const dataUrl = artifactDataUrl(artifact)
    const hasImage =
      dataUrl.startsWith('data:image/') ||
      Boolean((artifact.path ?? '').trim()) ||
      (artifact.mimeType ?? artifact.mime_type ?? '').toLowerCase().startsWith('image/')
    if (!hasImage) continue
    const path = artifactPathKey(artifact.name)
    const basename = path.split('/').filter(Boolean).pop()?.toLowerCase()
    if (!byPath.has(path)) byPath.set(path, artifact)
    if (basename && !byBasename.has(basename)) byBasename.set(basename, artifact)
  }
  return { byPath, byBasename }
}

type MarkdownImagePreview = { src: string; name: string; path?: string | null }

/** Markdown 内图片优先显示已有缩略图；查看器按需读取原图。 */
function MarkdownArtifactImage({
  rawSrc,
  alt,
  artifact,
  workspaceFirst = false,
  conversationId,
  onImageClick,
  linkFallback,
}: {
  rawSrc: string
  alt: string
  artifact?: ChatToolArtifact
  workspaceFirst?: boolean
  conversationId?: string | null
  onImageClick?: (src: string, alt: string, name?: string) => void
  linkFallback?: ReactNode
}) {
  const t = useT()
  const source = useMemo(() => {
    const absolute = isLocalImageReference(rawSrc)
    const local = (!artifact || workspaceFirst) && (absolute || conversationId) ? localMarkdownImageTarget(rawSrc) : null
    const saved = artifact && {
      name: artifact.name, path: artifact.path ?? artifact.filePath ?? artifact.localPath, src: artifactDataUrl(artifact),
    }
    return { absolute, local, saved, artifact, conversationId }
  }, [artifact, conversationId, rawSrc, workspaceFirst])
  const [retry, setRetry] = useState(0)
  const [loadedImage, setLoadedImage] = useState<{ source: typeof source; image: MarkdownImagePreview | null } | null>(null)
  const loaded = loadedImage?.source === source ? loadedImage : null
  const image = !source.local && source.saved?.src ? source.saved : loaded?.image
  const src = image?.src || (isBrowserImageSrc(rawSrc) ? rawSrc : '')
  const name = image?.name ?? rawSrc
  const resolvedPath = image?.path

  useEffect(() => {
    const { absolute, local, saved, artifact, conversationId } = source
    if (!local && (saved?.src || !artifact?.path)) return
    let cancelled = false
    async function read(): Promise<MarkdownImagePreview | null> {
      if (local) {
        if (!absolute && conversationId) {
          const preview = await loadWorkspaceImagePreview(local.path, conversationId)
          if (preview) return { ...preview, name: local.name }
        } else {
          const src = await loadAttachmentDataUrl({ path: local.path, name: local.name, type: 'image' }, null, true)
          if (src) return { path: local.path, name: local.name, src }
        }
      }
      if (cancelled || !saved || !artifact) return null
      if (saved.src) return saved
      const src = await loadArtifactDataUrl(artifact, conversationId)
      return src ? { ...saved, src } : null
    }
    void read().then(image => {
      if (!cancelled) setLoadedImage({ source, image })
    })
    return () => {
      cancelled = true
    }
  }, [source, retry])

  if (!src && linkFallback) return <span className="mr-2 inline-block">{linkFallback}</span>
  if (!src) return source.local && loaded ? (
    <span className="inline-flex items-center gap-1 text-sm text-muted-foreground">
      <span role="status">{t.chatImagePreviewFailed}</span>
      <Button variant="ghost" size="sm" onClick={() => {
        setLoadedImage(null)
        setRetry((value) => value + 1)
      }}>{t.chatImageRetryOriginal}</Button>
    </span>
  ) : null
  const openViewer = () => {
    if (resolvedPath) {
      openChatImageViewer({ src, alt, name, path: resolvedPath, conversationId })
    } else {
      onImageClick?.(src, alt, rawSrc)
    }
  }
  return (
    <span data-chat-md-image="" className={linkFallback
      ? 'mb-2 mr-2 inline-flex max-w-full flex-col items-start gap-1 align-top'
      : 'inline-block max-w-full align-top'}>
      <ChatInlineImage
        src={src}
        alt={alt}
        name={name}
        path={resolvedPath}
        conversationId={conversationId}
        onOpenViewer={openViewer}
        className={linkFallback ? undefined : 'mb-2 mr-2'}
      />
      {linkFallback && <span className="text-xs text-muted-foreground">{alt}</span>}
    </span>
  )
}

// Streamdown may memoize a settled Markdown block even when components change.
// Resolve IDs through context so late artifact events update only these nodes.
const MarkdownReferencesContext = createContext<{
  artifacts: ReadonlyMap<string, ChatToolArtifact>
  artifactLookup: ReturnType<typeof buildArtifactLookup>
  citations?: ReadonlyMap<CitationKey, CitationView>
  conversationId?: string | null
  onImageClick?: ChatMarkdownProps['onImageClick']
  onSendPrompt?: ChatMarkdownProps['onSendPrompt']
}>({ artifacts: new Map(), artifactLookup: buildArtifactLookup([]) })

function MarkdownArtifactReference({ url, label, image }: { url: string; label: string; image: boolean }) {
  const t = useT()
  const context = useContext(MarkdownReferencesContext)
  const id = artifactReferenceId(url)
  const artifact = id ? context.artifacts.get(id) : undefined
  if (!artifact) return <span role="status" className="text-sm text-neutral-500">{label || t.chatMdFile}{t.chatMdFileUnavailable}</span>
  if (image && isImageArtifact(artifact)) {
    return <MarkdownArtifactImage rawSrc={artifact.name} alt={label || artifact.name}
      artifact={artifact} conversationId={context.conversationId} onImageClick={context.onImageClick} />
  }
  return <ArtifactFileChip artifact={artifact} conversationId={context.conversationId} variant="inline" />
}

const PlainInlineCode = markdownComponents.code as React.ComponentType<AstElementProps<'code'>>

function openMarkdownInlineFile(
  file: ParsedInlineFileRef,
  conversationId: string | null | undefined,
  openLinkFailedPrefix: string,
) {
  const lower = file.name.toLowerCase()
  const preview = !file.folder
    && (file.line !== undefined || !BROWSER_DOCUMENT_SUFFIX.test(file.name))
    && (EXTENSIONLESS_FILES.has(lower) || isSourceCodeFile(file.name) || TEXT_FILE_SUFFIX.test(file.name))
  if (preview && requestDockPreview(file.path, { line: file.line, conversationId })) return
  void api.openLocalFile(file.path, conversationId).catch((err) => notifyError(openLinkFailedPrefix + String(err)))
}

function InlineBotEntity({ bot }: { bot: BotSummary }) {
  const openConversation = useContext(OpenDelegatedConversation)
  const ink = resolveBotInkColor(bot.color, bot.avatar.kind === 'mascot' ? bot.avatar.id : null)
  const style = { ['--bot-mention-color' as string]: isVeryLightHex(ink) ? 'var(--text)' : ink }
  const title = bot.soulSummary ? `${bot.name} — ${bot.soulSummary}` : bot.name
  const inner = (
    <>
      <BotAvatar avatar={bot.avatar} color={bot.color} paused={bot.paused} size={17} roundedFull />
      {'\u2060'}
      <span>{bot.name}</span>
    </>
  )
  const targetConvId = bot.homeConversationId
  if (targetConvId && openConversation) {
    return (
      <button
        type="button"
        className="chat-inline-entity"
        data-entity-kind="bot"
        data-bot-mention={bot.id}
        style={style}
        title={title}
        onClick={() => openConversation(targetConvId)}
      >
        {inner}
      </button>
    )
  }
  return (
    <span className="chat-inline-entity" data-entity-kind="bot" data-bot-mention={bot.id} style={style} title={title}>
      {inner}
    </span>
  )
}

function InlineFileEntity({ file, conversationId }: { file: ParsedInlineFileRef; conversationId?: string | null }) {
  const t = useT()
  const { onContextMenu, menu } = useFileLocationMenu(
    !file.folder && (conversationId || /^(?:[a-z]:[\\/]|\/)/i.test(file.path))
      ? () => api.revealLocalFile(file.path, conversationId)
      : undefined,
  )
  return (
    <>
      <button
        type="button"
        className="chat-inline-entity"
        data-entity-kind="file"
        data-file-mention={file.path}
        title={file.path}
        onContextMenu={onContextMenu}
        onClick={() => openMarkdownInlineFile(file, conversationId, t.chatMsgOpenLinkFailed)}
      >
        <FileIcon name={file.name} folder={file.folder} size="1em" className="inline-block" />
        {'\u2060'}
        <span>{file.displayName}</span>
      </button>
      {menu}
    </>
  )
}

function InlinePluginEntity({ plugin }: { plugin: ComposerPluginItem }) {
  const title = plugin.description ? `${plugin.name} — ${plugin.description}` : plugin.name
  return (
    <span className="chat-inline-entity" data-entity-kind="plugin" data-plugin-mention={plugin.id} title={title}>
      <PluginEntityIcon plugin={plugin} size={15} />
      {'\u2060'}
      <span>{plugin.name}</span>
    </span>
  )
}

function MarkdownAtInlineCode({
  trimmed,
  conversationId,
  fallbackProps,
}: {
  trimmed: string
  conversationId?: string | null
  fallbackProps: AstElementProps<'code'>
}) {
  const { bots } = useBotsSnapshot()
  const plugins = useComposerPlugins()
  const bot = resolveBotByRef(bots, { name: trimmed })
  if (bot) return <InlineBotEntity bot={bot} />
  const plugin = resolvePluginByRef(plugins, trimmed)
  if (plugin) return <InlinePluginEntity plugin={plugin} />
  const fileFromAt = parseInlineFileReference(trimmed.slice(1), true)
  if (fileFromAt) return <InlineFileEntity file={fileFromAt} conversationId={conversationId} />
  return <PlainInlineCode {...fallbackProps} />
}

function MarkdownInlineCode(props: AstElementProps<'code'>) {
  const context = useContext(MarkdownReferencesContext)
  const raw = codeChildrenToString(props.children)
  if (props.className?.includes('language-') || raw.includes('\n')) {
    return <PlainInlineCode {...props} />
  }
  const trimmed = raw.trim()
  if (!trimmed) return <PlainInlineCode {...props} />
  if (trimmed.startsWith('@')) {
    return (
      <MarkdownAtInlineCode
        trimmed={trimmed}
        conversationId={context.conversationId}
        fallbackProps={props}
      />
    )
  }
  const cmdOrSkill = parseInlineCommandOrSkill(trimmed)
  if (cmdOrSkill) {
    return (
      <span className="chat-inline-entity" data-entity-kind={cmdOrSkill.kind} title={trimmed}>
        {cmdOrSkill.kind === 'skill'
          ? <SkillIcon size={14} strokeWidth={1.85} className="inline-block h-[0.95em] w-[0.95em]" />
          : <Terminal size="0.95em" strokeWidth={1.85} className="inline-block" aria-hidden="true" />}
        {'\u2060'}
        <span>{cmdOrSkill.name}</span>
      </span>
    )
  }
  const file = parseInlineFileReference(trimmed, false)
  if (file) return <InlineFileEntity file={file} conversationId={context.conversationId} />
  return <PlainInlineCode {...props} />
}

// Stable component types let cached blocks receive late sources/images through
// context without reparsing text or remounting their loaded DOM.
const referencedMarkdownComponents: Components = {
  ...markdownComponents,
  code: MarkdownInlineCode,
  a: function MarkdownLink({ href, children, node }) {
    const context = useContext(MarkdownReferencesContext)
    const url = decodeKivioInternalUrl(typeof href === 'string' ? href : '')
    if (url.startsWith('artifact:')) return <MarkdownArtifactReference url={url} label={codeChildrenToString(children)} image={false} />
    const followupPrompt = decodeCodexFollowupPrompt(url)
    if (followupPrompt) {
      return (
        <button
          type="button"
          onClick={() => context.onSendPrompt?.(followupPrompt)}
          disabled={!context.onSendPrompt}
          title={followupPrompt}
          className="inline-flex items-center gap-1 rounded-full border border-neutral-200 bg-neutral-50 px-2.5 py-0.5 text-[12px] font-medium text-neutral-700 transition-colors hover:border-[var(--accent)]/40 hover:bg-[var(--accent)]/10 hover:text-accent disabled:cursor-default disabled:opacity-70"
        >
          {children}
        </button>
      )
    }
    const cite = /^#kb-cite-(\d{1,3}|kb:[a-f0-9]{32}-[1-9]\d?)$/.exec(url)
    if (cite) {
      const hit = context.citations?.get(citationKey(cite[1]))
      return hit ? <CitationChip n={hit.n} hit={hit} /> : <>{children}</>
    }
    const link = <LinkAnchor href={url} conversationId={context.conversationId}>{children}</LinkAnchor>
    if (node?.data && 'previewAsImage' in node.data && node.data.previewAsImage === true) {
      return <MarkdownArtifactImage rawSrc={url} alt={markdownText(node)} conversationId={context.conversationId}
        onImageClick={context.onImageClick} linkFallback={link} />
    }
    return link
  },
  img: function MarkdownImage({ src, alt }) {
    const context = useContext(MarkdownReferencesContext)
    const rawSrc = decodeKivioInternalUrl(typeof src === 'string' ? src : '')
    const altText = alt ?? ''
    if (rawSrc.startsWith('artifact:')) return <MarkdownArtifactReference url={rawSrc} label={altText} image />
    const reference = !isBrowserImageSrc(rawSrc) && !isLocalImageReference(rawSrc) ? safeDecodeURIComponent(rawSrc) : ''
    const workspaceFirst = /[\\/]/.test(reference)
    let artifact: ChatToolArtifact | undefined
    if (reference && !isLocalImageReference(reference) && !isBrowserImageSrc(reference)) {
      const key = artifactPathKey(rawSrc)
      artifact = workspaceFirst ? context.artifactLookup.byPath.get(key) : context.artifactLookup.byBasename.get(key.toLowerCase())
    }
    return <MarkdownArtifactImage rawSrc={rawSrc} alt={altText} artifact={artifact} workspaceFirst={workspaceFirst}
      conversationId={context.conversationId} onImageClick={context.onImageClick} />
  },
}

const cjkRemarkPluginsAfter: PluggableList = cjk.remarkPluginsAfter.map<PluggableList[number]>((plugin) => (
  plugin === remarkCjkFriendlyGfmStrikethrough
    ? [remarkCjkFriendlyGfmStrikethrough, { singleTilde: false }]
    : plugin
))

const streamdownRemarkPlugins: PluggableList = [
  ...cjk.remarkPluginsBefore,
  // GFM 和 CJK 都注册删除线解析；两处都只允许 ~~，避免数值范围被划掉。
  ...Object.entries(defaultRemarkPlugins).map<PluggableList[number]>(([name, plugin]) => (
    name === 'gfm' && Array.isArray(plugin)
      ? [plugin[0], { ...plugin[1], singleTilde: false }]
      : plugin
  )),
  remarkBreaks,
  // Parse citation candidates once. Missing sources remain literal text in the
  // context consumer; a late source can become a chip inside a cached block.
  remarkCitations(new Set(Array.from({ length: 1000 }, (_, n) => n))),
  // After GFM, so underscore emphasis/rules are restored from the parsed source.
  remarkLiteralUnderscore,
  ...cjkRemarkPluginsAfter,
  // 公式按需排版：解析仍由 remark-math 完成，KaTeX 由 MarkdownMath 首次遇到公式或空闲时加载。
  markdownMathPlugin.remarkPlugin,
]

// remend 的 italic 会给未闭合的 `_` 补一个结尾下划线。下划线不再表示强调，
// 补出来的字符会直接显示；星号加粗仍由 bold 补全。
// 单 ~ 已由解析器保留；remend 的转义还会改坏 URL、公式和 ~~~ 代码围栏。
const STREAMING_REMEND_OPTIONS: RemendOptions = { italic: false, singleTilde: false }

/**
 * 出字中的分块：先按顶层块切分，再只修补最后一块的未闭合语法。
 *
 * Streamdown 自带的 parseIncompleteMarkdown 每次都对**全文**跑 remend，成本随长度超线性
 * 增长（实测 12k 字约 9ms、80k 字约 260ms），长回答越写越卡。未闭合的语法只会出现在
 * 最后一个顶层块里（未闭合的代码围栏 / $$ 公式会被切块器并成到结尾的同一块），
 * 只修尾块结果相同；也避免前面已完成段落里落单的 `**` 让结尾凭空多出补全符。
 */
function parseStreamingBlocks(markdown: string): string[] {
  const blocks = parseMarkdownIntoBlocks(markdown)
  const last = blocks.length - 1
  if (last < 0) return blocks
  const repaired = remend(blocks[last], STREAMING_REMEND_OPTIONS)
  if (repaired === blocks[last]) return blocks
  const next = blocks.slice()
  next[last] = repaired
  return next
}

// A CSV-style result may contain thousands of cells. Streamdown already split
// this block from the surrounding Markdown. Only bypass inline parsing when
// every cell is plain text and every row has exactly the declared columns.
function renderPlainDataTable({ content, components }: BlockProps) {
  if (!content.startsWith('|') || !components) return null
  const lines = content.trimEnd().split('\n')
  if (lines.length < 3 || !lines.every(line => line.startsWith('|') && line.endsWith('|'))) return null
  const cells = (line: string) => line.slice(1, -1).split('|').map(cell => cell.replace(/^[ \t]+|[ \t]+$/g, ''))
  const delimiters = cells(lines[1])
  if (!delimiters.every(cell => /^:?-+:?$/.test(cell))) return null
  const rows = [lines[0], ...lines.slice(2)].map(cells)
  if (!rows.every(row => row.length === delimiters.length
    && row.every(cell => /^[\p{L}\p{N} .,:%+;/()（）#—–'"、，。：；-]*$/u.test(cell) && !/https?:\/\/|www\.|mailto:/i.test(cell)))) return null
  const styles = delimiters.map(cell => {
    const left = cell.startsWith(':')
    if (cell.endsWith(':')) return { textAlign: left ? 'center' as const : 'right' as const }
    return left ? { textAlign: 'left' as const } : undefined
  })
  const { table: Table = 'table', thead: Head = 'thead', tbody: Body = 'tbody',
    tr: Row = 'tr', th: Header = 'th', td: Cell = 'td' } = components
  return <Table key={content}>
    <Head><Row>{rows[0].map((value, i) => <Header key={i} style={styles[i]}>{value}</Header>)}</Row></Head>
    <Body>{rows.slice(1).map((row, i) => <Row key={i}>
      {row.map((value, col) => <Cell key={col} style={styles[col]}>{value}</Cell>)}
    </Row>)}</Body>
  </Table>
}

const SIMPLE_PLAIN_SEGMENT_RE = /^[^*`\n\r_~[\]<>$@\\!&]+$/
const SIMPLE_URL_RE = /https?:\/\/|www\.|mailto:/i
const SIMPLE_BLOCK_START_RE = /^(?:[\p{L}“”‘’「」（(]|\*\*[\p{L}\p{N}]|`[^`\s])/u
const SIMPLE_INLINE_TOKEN_RE = /`([^`\n\r]+)`|\*\*([\p{L}\p{N}](?:[^*`\n\r_~[\]<>$@\\!&]*[\p{L}\p{N}])?)\*\*/gu

function tokenizeSimpleInlineLine(line: string, components: Components | undefined): ReactNode[] | null {
  if (!line || line.includes('\n') || line.includes('\r')) return null
  if (!line.includes('*') && !line.includes('`')) {
    return SIMPLE_PLAIN_SEGMENT_RE.test(line) && !SIMPLE_URL_RE.test(line) ? [line] : null
  }
  const CodeTag = components?.code ?? 'code'
  const StrongTag = components?.strong ?? 'strong'
  const nodes: ReactNode[] = []
  let cursor = 0
  let tokenKey = 0
  SIMPLE_INLINE_TOKEN_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = SIMPLE_INLINE_TOKEN_RE.exec(line)) !== null) {
    const start = match.index
    const rawToken = match[0]
    const end = start + rawToken.length
    if (start > cursor) {
      const plain = line.slice(cursor, start)
      if (!SIMPLE_PLAIN_SEGMENT_RE.test(plain) || SIMPLE_URL_RE.test(plain)) return null
      nodes.push(plain)
    }
    if (match[1] !== undefined) {
      const codeText = match[1]
      // Reject adjacent backticks (``code``) or leading/trailing space stripping edge cases
      if (
        (start > 0 && line[start - 1] === '`')
        || (end < line.length && line[end] === '`')
        || codeText.startsWith(' ')
        || codeText.endsWith(' ')
      ) {
        return null
      }
      nodes.push(<CodeTag key={`c-${tokenKey++}`}>{codeText}</CodeTag>)
    } else if (match[2] !== undefined) {
      const boldText = match[2]
      if (
        (start > 0 && line[start - 1] === '*')
        || (end < line.length && line[end] === '*')
        || SIMPLE_URL_RE.test(boldText)
      ) {
        return null
      }
      nodes.push(<StrongTag key={`b-${tokenKey++}`}>{boldText}</StrongTag>)
    }
    cursor = end
  }
  if (cursor < line.length) {
    const tail = line.slice(cursor)
    if (!SIMPLE_PLAIN_SEGMENT_RE.test(tail) || SIMPLE_URL_RE.test(tail)) return null
    nodes.push(tail)
  }
  return nodes.length > 0 ? nodes : null
}

function renderSimpleInlineBlock(source: string, components: Components | undefined): ReactNode | null {
  // 1. Single-line paragraph with plain text, **bold**, and/or `inline code`
  if (!source.includes('\n') && !source.includes('\r')) {
    if (!SIMPLE_BLOCK_START_RE.test(source)) return null
    if (!source.includes('*') && !source.includes('`')) {
      return SIMPLE_PLAIN_SEGMENT_RE.test(source) && !SIMPLE_URL_RE.test(source) ? <p>{source}</p> : null
    }
    const tokens = tokenizeSimpleInlineLine(source, components)
    if (!tokens) return null
    const PTag = components?.p ?? 'p'
    return <PTag>{tokens}</PTag>
  }
  // 2. Flat unordered list (`- item`) with plain text, **bold**, and/or `inline code`
  if (source.startsWith('- ')) {
    const lines = source.split('\n')
    const UlTag = components?.ul ?? 'ul'
    const LiTag = components?.li ?? 'li'
    const items: ReactNode[] = []
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i]
      if (!line.startsWith('- ')) return null
      const body = line.slice(2)
      // Reject nested block constructs (`- ## Heading`, `- > Quote`, `- 1. Ordered`, `- - Sublist`, `- [x] Task`)
      if (!SIMPLE_BLOCK_START_RE.test(body)) return null
      const tokens = tokenizeSimpleInlineLine(body, components)
      if (!tokens) return null
      items.push(<LiTag key={i}>{tokens}</LiTag>)
    }
    return <UlTag>{items}</UlTag>
  }
  return null
}

const ChatMarkdownBlock = memo(function ChatMarkdownBlock(props: BlockProps) {
  const streaming = useContext(MarkdownStreamingContext)
  // Only reuse a cached element at mount. A live reply keeps its mounted
  // images, previews and selection when its final text is committed.
  const [warm] = useState(() => {
    if (streaming || props.isIncomplete) return null
    const source = props.shouldNormalizeHtmlIndentation ? normalizeHtmlIndentation(props.content) : props.content
    let children = readSettledBlock(source)
    if (!children && source.startsWith('#')) {
      const heading = /^(#{1,6}) ([^\n\r`*_~[\]<>$@\\!&]+)$/.exec(source)
      if (heading && !SIMPLE_URL_RE.test(heading[2])) {
        const tag = `h${heading[1].length}` as 'h1' | 'h2' | 'h3' | 'h4' | 'h5' | 'h6'
        const HeadingTag = props.components?.[tag] ?? tag
        children = <HeadingTag>{heading[2].replace(/ #+$/, '')}</HeadingTag>
        rememberSettledBlock(source, children)
      }
    }
    // Streamdown has already split this top-level block. A plain closed fence
    // contains literal text. Leave nested fences, info strings and custom
    // language plugins to the full Markdown pipeline.
    if (!children && source.startsWith('```')) {
      const fence = /^`{3}([a-z0-9]+)\n([^`\r\0]*\n)`{3}$/.exec(source)
      if (fence && Object.hasOwn(LANGUAGE_LABELS, fence[1]) && fence[1] !== 'html' && fence[1] !== 'mermaid') {
        children = <MarkdownPre><code className={`language-${fence[1]}`}>{fence[2]}</code></MarkdownPre>
        rememberSettledBlock(source, children)
      }
    }
    if (!children) {
      const inlineBlock = renderSimpleInlineBlock(source, props.components)
      if (inlineBlock) {
        children = inlineBlock
        rememberSettledBlock(source, children)
      }
    }
    return { content: props.content, children }
  })
  if (!props.content.trim()) return null
  if (warm?.children != null && warm.content === props.content && !streaming && !props.isIncomplete) return <>{warm.children}</>
  const table = !streaming && !props.isIncomplete && renderPlainDataTable(props)
  if (table) return <RenderedMarkdownBlock source={props.content}>{table}</RenderedMarkdownBlock>
  return <Block {...props} />
})

const MarkdownDocument = memo(function MarkdownDocument({
  content,
  components,
  remarkPlugins,
  streaming,
  outlineSource,
  documentRoot,
}: {
  content: string
  components: Components
  remarkPlugins: PluggableList
  streaming: boolean
  outlineSource?: ChatMarkdownOutlineSource
  documentRoot: HTMLDivElement | null
}) {
  const blockScopeId = useId()
  const outlineSourceId = outlineSource?.sourceId
  const outlineOwnerMessageId = outlineSource?.ownerMessageId
  const onOutlineSourceChange = outlineSource?.onChange
  const entry = useMemo<SettledMarkdownCacheEntry>(() => {
    const build = () => buildMarkdownEntry(content)
    if (streaming) return build()
    if (outlineSourceId) {
      return getSettledMarkdownOutline(content)
    }
    return getSettledMarkdownCacheEntry(content, build)
  }, [content, outlineSourceId, streaming])
  // 同步切块并直接渲染 Block：Streamdown 外壳的 streaming 模式会把块数组延迟到
  // useEffect + startTransition 提交，导致流式每帧渲染两遍、settle 那一帧测量到旧高度。
  const blocks = useMemo(
    () => (streaming
      ? parseStreamingBlocks(entry.normalized)
      : (entry.blocks ??= parseMarkdownIntoBlocks(entry.normalized))),
    [entry, streaming],
  )
  const outlineItems = useMemo<MarkdownHeadingOutlineItem[]>(() => {
    if (!outlineSourceId || streaming || !entry.outline) return []
    return outlineItemsForSource(outlineSourceId, entry.outline)
  }, [entry.outline, outlineSourceId, streaming])
  useLayoutEffect(() => {
    if (!outlineSourceId || !outlineOwnerMessageId || !outlineItems.length || streaming) return
    const root = documentRoot
    if (!root) return
    let published = false
    const apply = (): boolean => {
      // Match the outline parser's root-only heading policy. Nested headings
      // and empty headings must not shift every subsequent anchor by one.
      const headings = [...root.querySelectorAll<HTMLElement>('h1, h2, h3')].filter((heading) => (
        !heading.closest('blockquote, li, details')
        && (heading.textContent?.trim() || [...heading.querySelectorAll('img')].some((image) => image.alt.trim()))
      ))
      if (headings.length < outlineItems.length) return false
      outlineItems.forEach((item, index) => {
        const heading = headings[index]
        if (heading) heading.id = item.anchorId
      })
      if (!published) {
        published = true
        onOutlineSourceChange?.({ ownerMessageId: outlineOwnerMessageId, sourceId: outlineSourceId, items: outlineItems })
      }
      return true
    }
    if (apply()) {
      return () => {
        onOutlineSourceChange?.({ ownerMessageId: outlineOwnerMessageId, sourceId: outlineSourceId, items: null })
      }
    }
    const observer = typeof MutationObserver === 'undefined'
      ? null
      : new MutationObserver(() => {
          if (apply()) observer?.disconnect()
        })
    observer?.observe(root, { childList: true, subtree: true })
    return () => {
      observer?.disconnect()
      onOutlineSourceChange?.({ ownerMessageId: outlineOwnerMessageId, sourceId: outlineSourceId, items: null })
    }
  }, [
    documentRoot,
    outlineItems,
    onOutlineSourceChange,
    outlineOwnerMessageId,
    outlineSourceId,
    streaming,
  ])

  // Keep one keyed block tree across streaming and completion so code, math,
  // images and previews stay mounted; repair incomplete syntax only while generating.
  return (
    <div className="space-y-4 whitespace-normal [&>*:first-child]:mt-0 [&>*:last-child]:mb-0 chat-markdown-flow">
      {blocks.map((block, index) => (
        <ChatMarkdownBlock
          key={`${blockScopeId}-${index}`}
          content={block}
          index={index}
          isIncomplete={streaming && index === blocks.length - 1}
          components={components}
          remarkPlugins={remarkPlugins}
          rehypePlugins={streamdownRehypePlugins}
          shouldNormalizeHtmlIndentation
          shouldParseIncompleteMarkdown={false}
          urlTransform={chatMarkdownUrlTransform}
        />
      ))}
    </div>
  )
})


const EMPTY_ARTIFACT_MAP: ReadonlyMap<string, ChatToolArtifact> = new Map()
const EMPTY_ARTIFACT_LOOKUP = buildArtifactLookup(EMPTY_ARTIFACTS)

function ChatMarkdownComponent({
  content,
  artifacts = EMPTY_ARTIFACTS,
  conversationId = null,
  onImageClick,
  variant = 'default',
  citations,
  outlineSource,
  onSendPrompt,
}: ChatMarkdownProps) {
  const streaming = useContext(MarkdownStreamingContext)
  // 出字中按节奏显示新增文字；完成或停止时立即显示全文。
  const visibleContent = useRevealedText(content, useContext(LiveRevealContext))
  const { bots } = useBotsSnapshot()
  const plugins = useComposerPlugins()
  const effectiveContent = useMemo(
    () => (variant === 'reasoning'
      ? visibleContent
      : normalizePluginMentionsForMarkdown(
          normalizeBotMentionsForMarkdown(normalizeCodexDirectivesForMarkdown(visibleContent), bots),
          plugins,
        )),
    [bots, plugins, variant, visibleContent],
  )
  const [documentRoot, setDocumentRoot] = useState<HTMLDivElement | null>(null)
  useEffect(preloadMarkdownMathWhenIdle, [])
  const artifactContext = useMemo(() => ({
    artifacts: artifacts.length === 0
      ? EMPTY_ARTIFACT_MAP
      : new Map(artifacts.filter(a => artifactId(a)).map(a => [artifactId(a), a])),
    artifactLookup: artifacts.length === 0 ? EMPTY_ARTIFACT_LOOKUP : buildArtifactLookup(artifacts),
    citations,
    conversationId,
    onImageClick,
    onSendPrompt,
  }), [artifacts, citations, conversationId, onImageClick, onSendPrompt])

  return (
    <div
      className={markdownShellClass(variant)}
      dir="auto"
      ref={setDocumentRoot}
      data-chat-outline-source-id={outlineSource && !streaming ? outlineSource.sourceId : undefined}
    >
      <MarkdownErrorBoundary fallbackText={content}>
        <MarkdownReferencesContext.Provider value={artifactContext}>
          <MarkdownDocument
            content={effectiveContent}
            components={referencedMarkdownComponents}
            remarkPlugins={streamdownRemarkPlugins}
            streaming={streaming}
            outlineSource={outlineSource}
            documentRoot={documentRoot}
          />
        </MarkdownReferencesContext.Provider>
      </MarkdownErrorBoundary>
    </div>
  )
}

// A live message derives new arrays/maps as its tools advance. Compare their
// actual inputs before entering Markdown; unchanged paragraphs keep their
// parser, components and loaded images. Artifact objects remain immutable, so
// replacing an artifact (even with the same ID) must invalidate this boundary.
export const ChatMarkdown = memo(ChatMarkdownComponent, (previous, next) => {
  if (previous.content !== next.content || previous.conversationId !== next.conversationId
    || previous.onImageClick !== next.onImageClick || previous.onSendPrompt !== next.onSendPrompt
    || previous.variant !== next.variant) return false
  const previousArtifacts = previous.artifacts ?? EMPTY_ARTIFACTS
  const nextArtifacts = next.artifacts ?? EMPTY_ARTIFACTS
  if (previousArtifacts !== nextArtifacts && (previousArtifacts.length !== nextArtifacts.length
    || previousArtifacts.some((artifact, index) => artifact !== nextArtifacts[index]))) return false
  const a = previous.outlineSource
  const b = next.outlineSource
  if (a !== b && (!a || !b || a.ownerMessageId !== b.ownerMessageId
    || a.sourceId !== b.sourceId || a.onChange !== b.onChange)) return false
  return citationMapsEqual(previous.citations, next.citations)
})
