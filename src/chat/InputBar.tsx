import { ErrorNotice } from '../components/AppNotice'
import { cloneElement, isValidElement, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { ArrowUp, Check, ChevronDown, Layers, Square, Terminal, TextQuote, WandSparkles, X } from 'lucide-react'
import { FileIcon } from '../components/FileIcon'
import { SkillIcon } from '../settings/public/icons'
import { ChatAttachments } from './ChatAttachments'
import { textWithImageReferences } from './attachmentPresentation'
import { PastedTextEditorModal } from './PastedTextEditorModal'
import { ComposerWorkspacePicker, type ComposerWorkspaceSelection } from './ComposerWorkspacePicker'
import { ComposerAddMenu } from './ComposerAddMenu'
import { useComposerContextMenu, type ComposerPasteTarget } from './useComposerContextMenu'
import { SourcesButton } from './SourcesButton'
import { onComposerInsert, onComposerTextInsert } from './composerInsert'
import { beginComposerAttachmentOperation, beginComposerDraftOperation, invalidateComposerAttachmentPath, draftKey, getComposerDraft, registerComposerDraftScope, setComposerDraft, subscribeComposerDraft, updateComposerDraft, type BotDirectReplyQuote, type ComposerAttachment } from './composerDraft'
import { ComposerEditor, type AttachmentInsertion, type ComposerEditorHandle } from './ComposerEditor'
import { canOptimizeComposerText } from './promptOptimize'
import { AssistantPicker } from './AssistantPicker'
import { MultiModelSelector } from './MultiModelSelector'
import { AgentTodoIndicator } from './AgentTodoIndicator'
import { Button, IconButton } from '../components/Button'
import { useLang, useT } from '../components/i18n'
import { api, type ChatToolDefinition, type ChatMcpServer } from '../api/tauri'
import { chatApi } from './api'
import type { AdditionalDirectory, AgentPlanMode, AgentPlanState, AgentTodoState, ChatAssistant, ChatSet, ModelRef, PendingAttachment, WebSearchMode } from './types'
import {
  buildSlashCommands,
  commandMatches,
  findActiveComposerToken,
  formatComposerFileMention,
  findComposerCommands,
  type ComposerToken,
  type SlashCommandDefinition,
  type SlashSkill,
} from './slashCommands'
import { useComposerFiles } from './useComposerFiles'
import { isCodexGoalDraft, mapExternalCliSlashCommands } from './externalCliSlashCommands'
import type { ModeOption, ModeTone } from './permissionModes'
import { isTauriRuntime } from './utils'
import { isVideoFile } from './attachmentType'
import { usePopoverMenu } from './usePopoverMenu'
import { BotAvatar } from './bots/BotAvatar'
import { findBotById, useBotsSnapshot } from './bots/botsStore'
import { chatSettingsHash } from './chatSettingsRoute'
import {
  formatComposerPluginMention,
  useComposerPlugins,
  type ComposerPluginItem,
} from './composerPluginsStore'
import { PluginEntityIcon } from './PluginEntityIcon'

const IMAGE_EXTENSIONS = ['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'tiff', 'tif', 'heic', 'heif']
type AttachmentOperationScope = ReturnType<typeof beginComposerAttachmentOperation>
const SPREADSHEET_HTML = /<table\b|office:excel|Excel\.Sheet|Microsoft\s+Excel|mso-(?:number-format|displayed-decimal-separator)/iu
function preferSpreadsheetText(text: string, html: string): boolean {
  return text.length > 0 && (text.includes('\t') || SPREADSHEET_HTML.test(html))
}
/** 与 `index.css` 问题优化出场 / 入场时长对齐：`--kv-dur-slow`、`slow + fast`。 */
const OPTIMIZE_OUT_MS = 320
const OPTIMIZE_IN_MS = 470
// 粘贴文本超过该字符数时不再写入输入框，转为内存虚拟 txt 附件（默认 3000，可配置阈值）。
const PASTE_TEXT_ATTACHMENT_THRESHOLD = 3000

function isAttachableClipboardFile(file: File): boolean {
  return Boolean(file.name?.trim()) || file.size > 0
}

function undoAccidentalFilenamePaste(
  textarea: ComposerEditorHandle,
  valueBeforePaste: string,
  clipText: string,
  selectionStart: number,
  selectionEnd: number,
) {
  if (!clipText.trim()) return

  const currentValue = textarea.value
  const expectedAfterPaste = `${valueBeforePaste.slice(0, selectionStart)}${clipText}${valueBeforePaste.slice(selectionEnd)}`
  if (currentValue !== expectedAfterPaste) return

  const replacedText = valueBeforePaste.slice(selectionStart, selectionEnd)
  if (replacedText !== clipText) textarea.replaceText(selectionStart, selectionStart + clipText.length, replacedText)
}

function shouldComposerAutoFocus(activeElement: Element | null): boolean {
  if (!activeElement || activeElement === document.body || activeElement === document.documentElement) {
    return true
  }
  // Never steal focus from a text field the user may be typing in — the composer
  // itself, the search box, a conversation-rename field, another textarea, or any
  // contenteditable.
  if (
    activeElement instanceof HTMLTextAreaElement ||
    activeElement instanceof HTMLInputElement ||
    (activeElement instanceof HTMLElement && activeElement.isContentEditable)
  ) {
    return false
  }
  // Any other focused element is non-typeable (button / link / div). On macOS the
  // webview auto-focuses the first tabbable control — the sidebar toggle — when the
  // window opens, leaving it ring-highlighted instead of the composer. Treat that
  // (and any such default focus) as safe to move to the composer.
  return true
}

function isExternalMcpTool(tool: ChatToolDefinition): boolean {
  return tool.source !== 'skill' && tool.source !== 'native'
}

type SlashCommandId =
  | 'help'
  | 'goal'
  | 'plan'
  | 'new'
  | 'reload'
  | 'compact'
  | 'clear'
  | 'settings'
  | 'tools'
  | 'attach'
type LocalSlashCommand = SlashCommandDefinition & { id: SlashCommandId; kind: 'action' }


const LOCAL_SLASH_COMMANDS: LocalSlashCommand[] = [
  {
    id: 'reload', slash: '/reload', title: '/reload',
    description: 'Reload skills for this conversation', category: 'Local', kind: 'action',
    keywords: ['reload', 'skills', '刷新', '重新加载', '技能'],
  },
  {
    id: 'help',
    slash: '/help',
    title: '/help',
    description: 'Show commands',
    category: 'Local',
    kind: 'action',
    keywords: ['help', 'commands', '帮助', '命令'],
  },
  {
    id: 'goal',
    slash: '/goal',
    title: '/goal',
    description: 'Start or manage a persistent Goal',
    category: 'Local',
    kind: 'action',
    keywords: ['goal', 'objective', '目标', '持续执行'],
  },
  {
    id: 'plan',
    slash: '/plan',
    title: '/plan',
    description: 'Toggle planning: investigate and write a plan document before executing',
    category: 'Local',
    kind: 'action',
    keywords: ['plan', '计划', '规划', '方案'],
  },
  {
    id: 'new',
    slash: '/new',
    title: '/new',
    description: 'Start a new chat',
    category: 'Local',
    kind: 'action',
    keywords: ['new', 'chat', 'conversation', '新建', '新对话'],
  },
  {
    id: 'compact',
    slash: '/compact',
    title: '/compact',
    description: 'Compress context',
    category: 'Local',
    kind: 'action',
    keywords: ['compact', 'compress', 'context', '压缩', '上下文'],
  },
  {
    id: 'clear',
    slash: '/clear',
    title: '/clear',
    description: 'Clear current chat',
    category: 'Local',
    kind: 'action',
    keywords: ['clear', 'delete', 'reset', '清空', '删除', '重置'],
  },
  {
    id: 'settings',
    slash: '/settings',
    title: '/settings',
    description: 'Open chat settings',
    category: 'Local',
    kind: 'action',
    keywords: ['settings', 'config', '设置', '配置'],
  },
  {
    id: 'tools',
    slash: '/tools',
    title: '/tools',
    description: 'Show tool status',
    category: 'Local',
    kind: 'action',
    keywords: ['tools', 'mcp', 'skill', '工具', '技能'],
  },
  {
    id: 'attach',
    slash: '/attach',
    title: '/attach',
    description: 'Add files or images',
    category: 'Local',
    kind: 'action',
    keywords: ['attach', 'file', 'image', '附件', '文件', '图片'],
  },
]


const MODE_PILL_CLASS: Record<ModeTone, { idle: string; iconColor: string }> = {
  neutral: {
    idle: 'text-neutral-600 hover:bg-neutral-200/60',
    iconColor: 'text-neutral-500',
  },
  emerald: {
    idle: 'text-emerald-600 hover:bg-emerald-500/10 dark:text-emerald-400 dark:hover:bg-emerald-400/10',
    iconColor: 'text-emerald-500 dark:text-emerald-400',
  },
  violet: {
    idle: 'text-violet-600 hover:bg-violet-500/10 dark:text-violet-400 dark:hover:bg-violet-400/10',
    iconColor: 'text-violet-500 dark:text-violet-400',
  },
}


function imageExtensionForMime(mimeType: string): string {
  switch (mimeType.toLowerCase()) {
    case 'image/jpeg':
      return 'jpg'
    case 'image/gif':
      return 'gif'
    case 'image/webp':
      return 'webp'
    case 'image/bmp':
      return 'bmp'
    case 'image/tiff':
      return 'tiff'
    case 'image/heic':
      return 'heic'
    case 'image/heif':
      return 'heif'
    case 'image/png':
    default:
      return 'png'
  }
}

function readFileAsBase64(file: File, readError: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : ''
      resolve(result.split(',')[1] ?? '')
    }
    reader.onerror = () => reject(reader.error ?? new Error(readError))
    reader.readAsDataURL(file)
  })
}

export interface InputBarProps {
  /**
   * 返回 false 表示发送未被接受；此时保留输入草稿和附件。
   * 长任务应在消息正式进入发送流程时调用 onAccepted，让输入框立即清空，无需等待整轮生成完成。
   */
  onSend: (
    content: string,
    attachments: PendingAttachment[],
    options?: { onAccepted?: () => void; botDirectReplyTo?: string },
  ) => boolean | void | Promise<boolean | void>
  disabled?: boolean
  /** Keep local drafting available while the selected conversation catches up. */
  draftOnly?: boolean
  /**
   * 生成中（`disabled`）时的发送入口。默认直接注入当前运行，
   * 不支持注入时由发送负责人保留消息并说明回退行为。
   * 传了它还会放开附件相关的门（选择 / 粘贴 / 拖入）——那些是纯本地状态，运行中做没有风险；
   * 斜杠命令 / 模式 / 知识库仍按 `disabled` 锁住（它们要打后端）。
   */
  onSendWhileRunning?: (content: string, attachments: PendingAttachment[], botDirectReply?: BotDirectReplyQuote) => void
  onCancel?: () => void
  onStopBackgroundWait?: () => void
  cancelVisible?: boolean
  cancelling?: boolean
  onOpenSettings?: () => void
  onOpenTools?: () => void
  onNewChat?: () => void | Promise<void>
  onReloadSkills?: () => void | Promise<void>
  onCompactContext?: () => void | Promise<void>
  onClearChat?: () => void | Promise<void>
  enabledTools?: ChatToolDefinition[]
  toolsDisabledReason?: string
  toolStatusHint?: string
  sendDisabledReason?: string
  agentPlanState?: AgentPlanState | null
  agentTodoState?: AgentTodoState | null
  goalSlot?: ReactNode
  onAgentPlanModeChange?: (mode: AgentPlanMode) => void | Promise<void>
  enabledSkills?: SlashSkill[]
  onOpenSkillSettings?: () => void
  projectId?: string
  workspacePicker?: ComposerWorkspaceSelection
  /** 导航态选中的集；与项目互斥。空对话时显示 Start in / 状态条。 */
  selectedSet?: ChatSet | null
  onSelectSet?: (set: ChatSet | null) => void | Promise<void>
  /** 当前生效的专家(无则为空);显示在底部栏 */
  currentAssistant?: { id: string; name: string } | null
  onOpenAssistantCenter?: () => void
  /** 从底栏弹层选择专家：应用到当前会话，或（无会话时）以该专家开新对话；null=清除 */
  onSelectAssistant?: (assistant: ChatAssistant | null) => void | Promise<void>
  autoFocus?: boolean
  /** footer：贴底（有消息时）；inline：嵌入居中区域（空对话欢迎页） */
  layout?: 'footer' | 'inline'
  /** Embedded workspaces use a quieter composer surface. */
  appearance?: 'default' | 'embedded'
  /** 外部 CLI 模式：斜杠命令直通 Agent，不展示 Kivio 弹层 */
  usesExternalRuntime?: boolean
  /** Kivio Chat 不提供 Agent 的 /plan、/goal 和技能命令。 */
  usesChatRuntime?: boolean
  externalAgentName?: string | null
  conversationId?: string | null
  botId?: string | null
  /** 当前会话的用户消息，按发送时间从旧到新排列。 */
  inputHistory?: readonly string[]
  /** Load older prompts only when the reader starts browsing input history. */
  onLoadInputHistory?: () => Promise<readonly string[] | null>
  /** 本会话挂载的知识库 id；缺省时 knowledge_search 检索全部库 */
  knowledgeBaseIds?: string[]
  onChangeKnowledgeBaseIds?: (ids: string[]) => void | Promise<void>
  /** 强制检索：开启后要求模型每次回答前必先调 knowledge_search。 */
  forceKnowledgeSearch?: boolean
  onToggleForceKnowledgeSearch?: () => void | Promise<void>
  /** 已配置的 MCP 服务器；底栏「来源」弹层切换各服务器 enabled(是否加载) */
  mcpServers?: ChatMcpServer[]
  onToggleMcpServer?: (serverId: string) => void | Promise<void>
  /** 网络搜索全局开关（nativeTools.webSearch）；在「来源」弹层内切换 */
  webSearchMode?: WebSearchMode
  onSetWebSearchMode?: (mode: WebSearchMode) => void | Promise<void>
  builtinWebSearchSupported?: boolean
  /** 多答模型集（会话级 reply_models / replyModels；0/1 个=单模型，≥2=一问多答） */
  replyModels?: ModelRef[]
  onChangeReplyModels?: (models: ModelRef[]) => void | Promise<void>
  additionalDirectories?: AdditionalDirectory[]
  onChangeAdditionalDirectories?: (directories: AdditionalDirectory[]) => void | Promise<void>
  /** 当前项目主目录；附加目录列表会排除它。 */
  additionalDirectoryPrimaryRoot?: string | null
  /** 上下文用量指示器：由 Chat 注入 <ContextIndicator>，渲染在底栏右侧 Act 右边 */
  contextSlot?: ReactNode
  /** 底栏模式胶囊的档位表，由 Chat 算好传入（内置会话 = Kivio 三档；本地 CLI 会话 =
   *  该 CLI 自己的沙盒/权限档位）。空表 = 无档位可选，胶囊整个不渲染。 */
  modeOptions?: ModeOption[]
  modeValue?: string
  onModeChange?: (value: string) => void | Promise<void>
  /** dsh Agent 模式胶囊，画在权限胶囊左边。空表 = 不渲染。 */
  presetOptions?: ModeOption[]
  presetValue?: string
  onPresetChange?: (value: string) => void | Promise<void>
  /** 已有对话内容后锁定（dsh 只允许空白 agent 换 preset）。 */
  presetLocked?: boolean
  presetLockedReason?: string
}

export const InputBar = memo(function InputBar({
  onSend,
  disabled,
  draftOnly = false,
  onSendWhileRunning,
  onCancel,
  onStopBackgroundWait,
  cancelVisible,
  cancelling,
  onOpenSettings,
  onOpenTools,
  onNewChat,
  onReloadSkills,
  onCompactContext,
  onClearChat,
  enabledTools = [],
  toolsDisabledReason,
  toolStatusHint,
  sendDisabledReason,
  agentPlanState = null,
  agentTodoState = null,
  goalSlot,
  onAgentPlanModeChange,
  enabledSkills = [],
  onOpenSkillSettings,
  projectId,
  workspacePicker,
  selectedSet = null,
  onSelectSet,
  currentAssistant = null,
  onOpenAssistantCenter,
  onSelectAssistant,
  autoFocus,
  layout = 'footer',
  appearance = 'default',
  usesExternalRuntime = false,
  usesChatRuntime = false,
  externalAgentName = null,
  conversationId = null,
  botId = null,
  inputHistory = [],
  onLoadInputHistory,
  knowledgeBaseIds = [],
  onChangeKnowledgeBaseIds,
  forceKnowledgeSearch = false,
  onToggleForceKnowledgeSearch,
  mcpServers = [],
  onToggleMcpServer,
  webSearchMode = 'off',
  onSetWebSearchMode,
  builtinWebSearchSupported = false,
  replyModels = [],
  onChangeReplyModels,
  additionalDirectories = [],
  onChangeAdditionalDirectories,
  additionalDirectoryPrimaryRoot = null,
  contextSlot,
  modeOptions = [],
  modeValue = '',
  onModeChange,
  presetOptions = [],
  presetValue = '',
  onPresetChange,
  presetLocked = false,
  presetLockedReason,
}: InputBarProps) {
  const t = useT()
  // 生成中的输入模式：Enter 直接发送补充消息，且只锁「要打后端」的入口。附件的选择 / 粘贴 / 拖入
  // 是纯本地状态，运行中做没有风险，所以走 composerLocked（比 disabled 宽）这道门。
  const runningInputMode = Boolean(disabled && onSendWhileRunning)
  const [changingBranch, setChangingBranch] = useState(false)
  const [sendPending, setSendPending] = useState(false)
  const composerLocked = (Boolean(disabled) || sendPending) && !runningInputMode && !draftOnly
  const draftKeyValue = draftKey(conversationId)
  const [input, setInput] = useState(() => getComposerDraft(draftKeyValue)?.input ?? '')
  const historyRef = useRef<{ entries: string[]; index: number; draft: string } | null>(null)
  const historyReadRef = useRef<object | null>(null)
  const historyCaretRef = useRef<number | null>(null)
  useLayoutEffect(() => {
    if (historyCaretRef.current === null) return
    editorRef.current?.setSelectionRange(historyCaretRef.current, historyCaretRef.current)
    historyCaretRef.current = null
  }, [input])
  const [quotes, setQuotes] = useState<string[]>(() => getComposerDraft(draftKeyValue)?.quotes ?? [])
  const [botDirectReply, setBotDirectReply] = useState(() => getComposerDraft(draftKeyValue)?.botDirectReply)
  const [attachments, setAttachments] = useState<ComposerAttachment[]>(() => getComposerDraft(draftKeyValue)?.attachments ?? [])
  const [imageThumbnails, setImageThumbnails] = useState<ReadonlyMap<string, string>>(() => new Map())
  const onImageThumbnail = useCallback((id: string, src: string | null) => {
    setImageThumbnails(previous => {
      if (previous.get(id) === (src ?? undefined)) return previous
      const next = new Map(previous)
      if (src) next.set(id, src)
      else next.delete(id)
      return next
    })
  }, [])
  const [attachmentError, setAttachmentError] = useState(() => getComposerDraft(draftKeyValue)?.attachmentError ?? '')
  const [editingAttachment, setEditingAttachment] = useState<PendingAttachment | null>(null)
  const [dragActive, setDragActive] = useState(false)
  const [toolPanelOpen, setToolPanelOpen] = useState(false)
  const [presetMenuOpen, setPresetMenuOpen] = useState(false)
  const toolPanelRef = useRef<HTMLDivElement>(null)
  const [suggestionsOpen, setSuggestionsOpen] = useState(false)
  const [suggestionIndex, setSuggestionIndex] = useState(0)
  const [activeToken, setActiveToken] = useState<ComposerToken | null>(null)
  const [commandError, setCommandError] = useState('')
  const [commandStatus, setCommandStatus] = useState('')
  const slashScope = usesExternalRuntime && externalAgentName
    ? JSON.stringify([externalAgentName, conversationId ?? null, projectId ?? null]) : null
  const [externalSlashCatalog, setExternalSlashCatalog] = useState<{
    scope: string; commands: SlashCommandDefinition[]; hint: string | null
  } | null>(null)
  const [suggestionPanel, setSuggestionPanel] = useState<{
    left: number; direction: 'up' | 'down'; maxHeight: number
  } | null>(null)
  const suggestionListRef = useRef<HTMLDivElement>(null)
  const keyboardSuggestionRef = useRef(false)
  const [optimizing, setOptimizing] = useState(false)
  const [optimizeMotion, setOptimizeMotion] = useState<'idle' | 'out' | 'in'>('idle')
  const [optimizeError, setOptimizeError] = useState('')
  const [optimizeSnapshot, setOptimizeSnapshot] = useState<{ original: string; result: string } | null>(null)
  const optimizeRequestRef = useRef(0)
  const pendingOptimizeTextRef = useRef<string | null>(null)
  const innerRef = useRef<HTMLDivElement>(null)
  const editorRef = useRef<ComposerEditorHandle>(null)
  // 草稿持久化：会话 key 变化（切对话且未卸载）时载入对应草稿；每次内容变化写回内存 store。
  // scope 保证写回落到当前会话，不串到刚切走的会话。
  const draftScopeRef = useRef({ key: draftKeyValue })
  useEffect(() => {
    const scope = draftScopeRef.current
    const release = registerComposerDraftScope(scope)
    const unsubscribe = subscribeComposerDraft((key, draft) => {
      if (scope.key !== key) return
      setInput(draft.input)
      setQuotes(draft.quotes)
      setBotDirectReply(prev => {
        if (draft.botDirectReply && draft.botDirectReply.messageId !== prev?.messageId && !document.querySelector('dialog[open]')) {
          requestAnimationFrame(() => editorRef.current?.focus({ preventScroll: true }))
        }
        return draft.botDirectReply
      })
      setAttachments(draft.attachments)
      setAttachmentError(draft.attachmentError ?? '')
    })
    return () => { unsubscribe(); release() }
  }, [])
  const mountedRef = useRef(true)
  useEffect(() => {
    mountedRef.current = true
    return () => { mountedRef.current = false }
  }, [])
  useEffect(() => {
    if (draftScopeRef.current.key === draftKeyValue) return
    historyRef.current = null
    historyReadRef.current = null
    historyCaretRef.current = null
    setActiveToken(null)
    setSuggestionsOpen(false)
    setCommandError('')
    setCommandStatus('')
    draftScopeRef.current.key = draftKeyValue
    // Creation commits migrate the store before this binding changes. Ordinary
    // navigation only loads the target draft; it never transfers ownership.
    const d = getComposerDraft(draftKeyValue)
    setInput(d?.input ?? '')
    setQuotes(d?.quotes ?? [])
    setBotDirectReply(d?.botDirectReply)
    setAttachments(d?.attachments ?? [])
    setAttachmentError(d?.attachmentError ?? '')
    setOptimizeSnapshot(null)
    setOptimizeError('')
    setOptimizing(false)
    setOptimizeMotion('idle')
    pendingOptimizeTextRef.current = null
    optimizeRequestRef.current += 1
  }, [draftKeyValue])
  useEffect(() => {
    setComposerDraft(draftScopeRef.current.key, { input, quotes, attachments, attachmentError, botDirectReply })
  }, [input, quotes, attachments, attachmentError, botDirectReply])
  useEffect(() => {
    if (optimizeMotion !== 'out') return
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    const id = window.setTimeout(() => {
      const next = pendingOptimizeTextRef.current
      pendingOptimizeTextRef.current = null
      if (next != null) setInput(next)
      setOptimizeMotion('in')
      requestAnimationFrame(() => {
        const el = editorRef.current
        if (!el) return
        el.focus({ preventScroll: true })
        el.selectionStart = el.selectionEnd = el.value.length
      })
    }, reduced ? 0 : OPTIMIZE_OUT_MS)
    return () => window.clearTimeout(id)
  }, [optimizeMotion])
  useEffect(() => {
    if (optimizeMotion !== 'in') return
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    const id = window.setTimeout(() => setOptimizeMotion('idle'), reduced ? 0 : OPTIMIZE_IN_MS)
    return () => window.clearTimeout(id)
  }, [optimizeMotion])
  const agentPlanMode = agentPlanState?.mode ?? 'act'
  const agentPlanActive = agentPlanMode === 'plan'
  // 集：导航态选中的集（项目优先；两者在侧栏互斥）。
  const effectiveSet: { id: string; name: string } | null =
    projectId ? null : (selectedSet ? { id: selectedSet.id, name: selectedSet.name } : null)
  // 专家入口:欢迎页与对话中都显示,未选时为「选择专家」图标,已选时高亮。
  const showAssistantEntry = Boolean(onOpenAssistantCenter)
  const modeEntryEnabled = Boolean(onModeChange) && modeOptions.length > 0
  const presetEntryEnabled = Boolean(onPresetChange) && presetOptions.length > 0
  const todoBarVisible = (agentTodoState?.items?.length ?? 0) > 0
  const statusBarVisible = Boolean(effectiveSet)
  const activePresetOption = presetOptions.find((option) => option.value === presetValue) ?? presetOptions[0]
  const activePresetPillClass = MODE_PILL_CLASS[activePresetOption?.tone ?? 'neutral']

  const closePresetMenu = useCallback(() => {
    setPresetMenuOpen(false)
  }, [])

  const attachmentsFromPaths = useCallback(
    (paths: string[]) =>
      paths.map((path) => {
        const normalized = path.replace(/\\/g, '/')
        const name = normalized.split('/').filter(Boolean).pop() || t.chatAttachmentFallbackName
        const ext = name.split('.').pop()?.toLowerCase() ?? ''
        const type: PendingAttachment['type'] = IMAGE_EXTENSIONS.includes(ext) ? 'image' : isVideoFile(name) ? 'video' : 'file'
        return {
          id: `pending-att-${crypto.randomUUID()}`,
          type,
          name,
          path,
        }
      }),
    [t],
  )

  const pendingFromPaths = useCallback(async (paths: string[]) => {
    if (paths.length === 0) return []
    try {
      const inspected = await api.chatInspectAttachmentPaths(paths)
      const next = inspected
        .filter((item): item is typeof item & { type: PendingAttachment['type'] } => (
          item.type === 'image' || item.type === 'file' || item.type === 'video' || item.type === 'folder'
        ))
        .map((item) => ({
          id: `pending-att-${crypto.randomUUID()}`,
          type: item.type,
          name: item.name || t.chatAttachmentFallbackName,
          path: item.path,
          ...(item.sizeBytes === undefined ? {} : { sizeBytes: item.sizeBytes }),
        }))
      if (next.length > 0) return next
    } catch (err) {
      console.error('Failed to classify chat attachments:', err)
    }
    return attachmentsFromPaths(paths)
  }, [attachmentsFromPaths, t])

  // 消息区「添加到聊天」：把选中文字作为引用卡片挂到输入框上方（发送时才拼进正文）。
  const insertQuoteFromSelection = useCallback((text: string) => {
    const trimmed = text.trim()
    if (!trimmed) return
    setQuotes((prev) => [...prev, trimmed])
    requestAnimationFrame(() => editorRef.current?.focus({ preventScroll: true }))
  }, [])

  useEffect(() => onComposerInsert(insertQuoteFromSelection), [insertQuoteFromSelection])

  // Right Dock「插入 @ 引用」等：文本直接追加到输入框正文（与引用卡片信道并列）。
  const insertTextAtEnd = useCallback((text: string) => {
    if (!text) return
    // The insertion owner has already appended the text to the current draft.
    const draft = getComposerDraft(draftScopeRef.current.key)
    if (draft) setInput(draft.input)
    requestAnimationFrame(() => {
      const textarea = editorRef.current
      if (textarea) {
        textarea.focus({ preventScroll: true })
        textarea.selectionStart = textarea.value.length
        textarea.selectionEnd = textarea.value.length
      }
    })
  }, [])

  useEffect(
    () => onComposerTextInsert(insertTextAtEnd, draftKeyValue),
    [draftKeyValue, insertTextAtEnd],
  )

  const syncActiveToken = useCallback((value: string, cursor: number) => {
    const token = findActiveComposerToken(value, cursor)
    setActiveToken(token)
    if (token && !(token.trigger === '$' && usesChatRuntime) && !editorRef.current?.atCommand) {
      setSuggestionsOpen(true)
      setToolPanelOpen(false)
    } else {
      setSuggestionsOpen(false)
    }
  }, [usesChatRuntime])

  const scopedCatalog = slashScope && externalSlashCatalog?.scope === slashScope ? externalSlashCatalog : null
  const externalCliSlashLoading = !!slashScope && !scopedCatalog
  const allSlashCommands = useMemo(
    () => {
      if (usesExternalRuntime) {
        const slash = '/kivio:reload' as const
        const reload = LOCAL_SLASH_COMMANDS.filter(command => command.id === 'reload')
          .map(command => ({ ...command, slash, title: slash, description: t.chatSkillReloadDescription }))
        return [...reload, ...(scopedCatalog?.commands ?? []).filter(command => command.slash.toLowerCase() !== slash)]
      }
      const local = usesChatRuntime
        ? LOCAL_SLASH_COMMANDS.filter(command => command.id !== 'plan' && command.id !== 'goal')
        : LOCAL_SLASH_COMMANDS
      return buildSlashCommands(local.map(command => command.id === 'reload'
        ? { ...command, description: t.chatSkillReloadDescription } : command), usesChatRuntime ? [] : enabledSkills)
    },
    [enabledSkills, scopedCatalog, usesChatRuntime, usesExternalRuntime, t.chatSkillReloadDescription],
  )

  const trigger = activeToken?.trigger
  const cliPickerOpen = suggestionsOpen && (trigger === '/' || trigger === '$')
  useEffect(() => {
    if (!cliPickerOpen || !slashScope || !externalAgentName) return
    let cancelled = false
    void chatApi.listExternalCliSlashCommands(externalAgentName, conversationId, projectId)
      .then((result) => {
        if (cancelled) return
        setExternalSlashCatalog({
          scope: slashScope,
          commands: mapExternalCliSlashCommands(externalAgentName, result.commands),
          hint: result.message ?? null,
        })
      })
      .catch((err) => {
        if (cancelled) return
        setExternalSlashCatalog({
          scope: slashScope, commands: [],
          hint: typeof err === 'string' ? err : err instanceof Error ? err.message : t.chatCliCommandsLoadFailed,
        })
      })
    return () => { cancelled = true }
  }, [cliPickerOpen, conversationId, externalAgentName, projectId, slashScope, t.chatCliCommandsLoadFailed])
  const { bots: allBots } = useBotsSnapshot()
  const zh = useLang() === 'zh'
  const currentBot = useMemo(() => findBotById(allBots, botId), [allBots, botId])
  const effectiveKnowledgeBaseIds = useMemo(() => {
    if (!currentBot) return knowledgeBaseIds
    const botKbIds = currentBot.knowledgeBaseIds ?? []
    if (knowledgeBaseIds.length === 0) return botKbIds
    return [...new Set([...botKbIds, ...knowledgeBaseIds])]
  }, [currentBot, knowledgeBaseIds])
  const mentionableBots = useMemo(
    () => allBots.filter((b) => b.id !== botId),
    [allBots, botId],
  )
  const composerPlugins = useComposerPlugins({
    enabled: !usesChatRuntime,
    usesExternalRuntime,
    externalAgentName,
    conversationId,
    projectId,
    mcpServers,
    eager: suggestionsOpen && trigger === '@',
  })
  const fileQuery = suggestionsOpen && activeToken?.trigger === '@' ? activeToken.query : null
  const fileResult = useComposerFiles(fileQuery, conversationId, projectId)
  const leadingSlash = trigger === '/' && !input.slice(0, activeToken?.start).trim()
  const suggestions = useMemo(() => {
    if (!suggestionsOpen) return []
    if (trigger === '@') {
      const q = (activeToken?.query ?? '').trim().toLowerCase()
      const botItems = mentionableBots
        .filter((b) => !q || b.name.toLowerCase().includes(q) || b.slug.toLowerCase().includes(q))
        .slice(0, 8)
        .map((b) => ({
          id: `bot:${b.id}`,
          label: b.name,
          insert: `@${b.name}`,
          isSkill: false,
          description: b.soulSummary ?? '',
          argumentHint: '',
          bot: b,
          plugin: undefined as ComposerPluginItem | undefined,
        }))
      const pluginItems = (usesChatRuntime ? [] : composerPlugins)
        .filter((p) => !q || p.name.toLowerCase().includes(q) || (p.slug ?? '').toLowerCase().includes(q))
        .slice(0, 80)
        .map((p) => ({
          id: `plugin:${p.id}`,
          label: p.name,
          insert: formatComposerPluginMention(p.name),
          isSkill: false,
          description: p.description ?? '',
          argumentHint: '',
          bot: undefined,
          plugin: p,
        }))
      const fileItems = (fileResult?.paths ?? []).map(path => ({
        id: path,
        label: path,
        insert: formatComposerFileMention(path),
        isSkill: false,
        description: '',
        argumentHint: '',
        bot: undefined,
        plugin: undefined as ComposerPluginItem | undefined,
      }))
      if (!q) return [...botItems, ...pluginItems, ...fileItems]
      const rankEntity = (label: string, slug?: string | null) => {
        const l = label.toLowerCase()
        const s = (slug ?? '').toLowerCase()
        if (l === q || s === q) return 0
        if (l.startsWith(q) || (s && s.startsWith(q))) return 1
        return 2
      }
      const entities = [...botItems, ...pluginItems].sort((a, b) => {
        const ra = rankEntity(a.label, a.bot?.slug ?? a.plugin?.slug)
        const rb = rankEntity(b.label, b.bot?.slug ?? b.plugin?.slug)
        return ra - rb
      })
      return [...entities, ...fileItems]
    }
    const query = activeToken?.query ?? ''
    const normalizedQuery = query.toLowerCase()
    const reservedActions = trigger === '$'
      ? new Set(allSlashCommands.filter(command => command.kind === 'action').map(command => command.slash))
      : null
    const rank = (command: SlashCommandDefinition) => {
      const name = command.slash.slice(1).toLowerCase()
      if (name === normalizedQuery) return 0
      if (!usesExternalRuntime) return 1
      if (name.startsWith(normalizedQuery)) return 1
      return name.includes(normalizedQuery) ? 2 : 3
    }
    return allSlashCommands.filter(command => {
      if (trigger === '/' && command.slash.startsWith('$')) return false
      if (command.agentId === 'codex' && command.slash === '/goal' && !leadingSlash) return false
      if (reservedActions && (command.kind !== 'skill' || reservedActions.has(command.slash))) return false
      // A fuzzy match must not turn a typed native /reload into a host action.
      if (usesExternalRuntime && command.kind === 'action') return command.slash.slice(1).startsWith(normalizedQuery)
      return commandMatches(command, query)
    }).sort((a, b) => rank(a) - rank(b))
      .map(command => ({
      id: command.id,
      label: command.slash.slice(1),
      insert: command.slash,
      isSkill: trigger === '$' || command.slash.startsWith('$') || command.kind === 'skill',
      description: command.description,
      argumentHint: command.argumentHint,
      bot: undefined,
      plugin: undefined as ComposerPluginItem | undefined,
    }))
  }, [suggestionsOpen, trigger, mentionableBots, composerPlugins, usesChatRuntime, fileResult, activeToken?.query, allSlashCommands, usesExternalRuntime, leadingSlash])
  const completeSuggestion = useCallback((insert: string) => {
    const token = activeToken
    const editor = editorRef.current
    if (!token || !editor) return
    editor.replaceText(token.start, token.end, `${insert} `)
    editor.focus({ preventScroll: true })
    setActiveToken(null)
    setSuggestionsOpen(false)
  }, [activeToken])
  const selectSuggestion = useCallback((item: (typeof suggestions)[number]) => {
    if (item.plugin && item.plugin.status !== 'connected') {
      const token = activeToken
      const editor = editorRef.current
      if (token && editor) {
        editor.replaceText(token.start, token.end, '')
      }
      setActiveToken(null)
      setSuggestionsOpen(false)
      if (window.location.hash.startsWith('#chat/popout') && onOpenSettings) {
        onOpenSettings()
        return
      }
      if (item.plugin.settingsTarget === 'plugins') {
        window.location.hash = chatSettingsHash({
          tab: 'plugins',
          pluginId: item.plugin.settingsPluginId ?? null,
        })
      } else if (item.plugin.settingsTarget === 'mcp') {
        window.location.hash = chatSettingsHash({ tab: 'plugins', section: 'mcp' })
      } else {
        window.location.hash = chatSettingsHash({ tab: 'externalAgents' })
      }
      return
    }
    completeSuggestion(item.insert)
  }, [activeToken, completeSuggestion, onOpenSettings])

  const selectedSuggestion = suggestions[suggestionIndex]
    ?? suggestions[0]

  const setScopedAttachmentError = useCallback((message: string, scope?: AttachmentOperationScope) => {
    if (!scope || (mountedRef.current && scope.key === draftScopeRef.current.key)) {
      setAttachmentError(message)
    } else {
      updateComposerDraft(scope.key, (draft) => ({ ...draft, attachmentError: message }))
    }
  }, [])

  const addAttachments = useCallback(
    (next: PendingAttachment[], scope: AttachmentOperationScope, insertion?: AttachmentInsertion) => {
      const addable = next.filter((attachment) => !scope.removedPaths.has(attachment.path))
      if (addable.length === 0 && next.length > 0) return
      const filtered = addable.filter((attachment) => attachment.name.trim() !== '')
      if (filtered.length === 0) {
        setScopedAttachmentError(t.chatNoAddableFiles, scope)
        return
      }

      const unique = (prev: readonly PendingAttachment[]) => {
        const existing = new Set(prev.map((attachment) => attachment.path))
        return filtered.filter((attachment) => {
          if (existing.has(attachment.path)) return false
          existing.add(attachment.path)
          return true
        })
      }
      const append = (prev: ComposerAttachment[]) => {
        const added = unique(prev)
        return added.length ? { attachments: [...prev, ...added], attachmentError: '' }
          : { attachments: prev, attachmentError: t.chatAttachmentAdded }
      }
      if (!mountedRef.current || scope.key !== draftScopeRef.current.key) {
        updateComposerDraft(scope.key, (draft) => {
          return { ...draft, ...append(draft.attachments) }
        })
      } else {
        const editor = editorRef.current
        const visible = editor?.attachments
        if (insertion && visible) {
          const added = unique(visible)
          if (!added.length || insertion.insert(added)) {
            setAttachmentError(added.length ? '' : t.chatAttachmentAdded)
            return
          }
        }
        setAttachments((prev) => {
          const result = append(prev)
          setAttachmentError(result.attachmentError)
          return result.attachments
        })
        editorRef.current?.focus()
      }
    },
    [setScopedAttachmentError, t],
  )

  // 编辑弹窗保存：用编辑后的内容重建内存附件数据（提交时由 api 层生成新的 File/Blob 内容）。
  const updateAttachmentContent = useCallback((id: string, content: string) => {
    setAttachments((prev) => prev.map((attachment) =>
      attachment.id === id ? { ...attachment, content } : attachment
    ))
  }, [])

  const setAgentPlanMode = useCallback(async (mode: AgentPlanMode) => {
    if (disabled || !onAgentPlanModeChange) return
    setSuggestionsOpen(false)
    setToolPanelOpen(false)
    if (agentPlanMode !== mode) {
      await onAgentPlanModeChange(mode)
    }
    requestAnimationFrame(() => {
      editorRef.current?.focus({ preventScroll: true })
    })
  }, [agentPlanMode, disabled, onAgentPlanModeChange])

  // 模式胶囊选档：档位表由 Chat 决定（内置三档 / 本地 CLI 档位），这里只回传选中的 value。
  const pickMode = useCallback(async (value: string) => {
    if (disabled || !onModeChange) return
    setSuggestionsOpen(false)
    setToolPanelOpen(false)
    closePresetMenu()
    if (value !== modeValue) {
      await onModeChange(value)
    }
    requestAnimationFrame(() => {
      editorRef.current?.focus({ preventScroll: true })
    })
  }, [closePresetMenu, disabled, modeValue, onModeChange])

  const pickPreset = useCallback(async (value: string) => {
    if (disabled || presetLocked || !onPresetChange) return
    setSuggestionsOpen(false)
    setToolPanelOpen(false)
    closePresetMenu()
    if (value !== presetValue) {
      await onPresetChange(value)
    }
    requestAnimationFrame(() => {
      editorRef.current?.focus({ preventScroll: true })
    })
  }, [closePresetMenu, disabled, onPresetChange, presetLocked, presetValue])

  const togglePresetMenu = useCallback(() => {
    if (disabled || !presetEntryEnabled) return
    setSuggestionsOpen(false)
    setToolPanelOpen(false)
    setPresetMenuOpen((open) => !open)
  }, [disabled, presetEntryEnabled])

  // Shift+Tab 在胶囊当前那套档位里循环，跟看得见的控件保持一致。
  const cycleMode = useCallback(async () => {
    if (modeOptions.length === 0) return
    const index = modeOptions.findIndex((option) => option.value === modeValue)
    const next = modeOptions[(index + 1) % modeOptions.length]
    await pickMode(next.value)
  }, [modeOptions, modeValue, pickMode])

  const openAttachmentPicker = useCallback(async () => {
    if (composerLocked) return
    const scope = beginComposerAttachmentOperation(draftScopeRef.current.key)
    const insertion = editorRef.current?.captureAttachmentInsertion()
    setToolPanelOpen(false)
    setSuggestionsOpen(false)
    setScopedAttachmentError('', scope)
    try {
      const selected = await open({
        multiple: true,
        directory: false,
      })
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : []
      if (paths.length === 0) return

      addAttachments(await pendingFromPaths(paths), scope, insertion)
      if (mountedRef.current && scope.key === draftScopeRef.current.key) editorRef.current?.focus()
    } catch (err) {
      console.error('Failed to add chat attachment:', err)
      setScopedAttachmentError(
        typeof err === 'string' ? err : err instanceof Error ? err.message : t.chatAttachmentAddFailed,
        scope,
      )
    } finally {
      insertion?.release()
      scope.release()
    }
  }, [addAttachments, composerLocked, pendingFromPaths, setScopedAttachmentError, t])

  const executeSlashAction = async (command: SlashCommandDefinition, start: number, end: number) => {
    if (disabled) return
    const editor = editorRef.current
    editor?.replaceText(start, end, '')
    // A mode action may create a conversation and migrate/remount its composer
    // before React commits. Persist the consumed command before starting it.
    updateComposerDraft(draftScopeRef.current.key, draft => ({
      ...draft,
      input: `${input.slice(0, start)}${input.slice(end)}`,
      attachments: editor?.attachments ?? draft.attachments,
    }))
    setSuggestionsOpen(false)

    switch (command.id) {
      case 'help':
        editorRef.current?.replaceText(start, start, '/')
        syncActiveToken(editorRef.current?.value ?? '/', start + 1)
        return
      case 'plan':
        await setAgentPlanMode(agentPlanActive ? 'act' : 'plan')
        setCommandStatus(agentPlanActive ? t.chatPlanOff : t.chatPlanOn)
        return
      case 'new':
        setInput('')
        setAttachments([])
        setAttachmentError('')
        await onNewChat?.()
        return
      case 'reload':
        await onReloadSkills?.()
        return
      case 'compact':
        await onCompactContext?.()
        return
      case 'clear':
        setInput('')
        setAttachments([])
        setAttachmentError('')
        await onClearChat?.()
        return
      case 'settings':
        onOpenSettings?.()
        return
      case 'tools':
        if (onOpenTools) {
          onOpenTools()
        } else {
          setToolPanelOpen(true)
        }
        return
      case 'attach':
        await openAttachmentPicker()
        return
    }
  }


  const clearSentDraft = (sentDraftKey: string) => {
    setComposerDraft(sentDraftKey, { input: '', quotes: [], attachments: [] })
    // 等待发送时用户可能已经切到另一条有自己草稿的会话。只清本次提交实际归属的输入框。
    if (draftScopeRef.current.key !== sentDraftKey) return
    historyRef.current = null
    historyReadRef.current = null
    setInput('')
    setQuotes([])
    setBotDirectReply(undefined)
    setAttachments([])
    setAttachmentError('')
    setOptimizeSnapshot(null)
    setOptimizeError('')
    setOptimizing(false)
    setOptimizeMotion('idle')
    pendingOptimizeTextRef.current = null
    setToolPanelOpen(false)
    setSuggestionsOpen(false)
  }

  const canUndoOptimize = Boolean(optimizeSnapshot && input === optimizeSnapshot.result)
  const optimizeBusy = optimizing || optimizeMotion !== 'idle'
  const applyOptimizedInput = (next: string) => {
    const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches
    if (reduced || next === input) {
      pendingOptimizeTextRef.current = null
      setOptimizeMotion('idle')
      setInput(next)
      requestAnimationFrame(() => {
        const el = editorRef.current
        if (!el) return
        el.focus({ preventScroll: true })
        el.selectionStart = el.selectionEnd = el.value.length
      })
      return
    }
    pendingOptimizeTextRef.current = next
    setOptimizeMotion('out')
  }
  const handleOptimizePrompt = async () => {
    if (composerLocked || optimizeBusy) return
    if (canUndoOptimize && optimizeSnapshot) {
      const original = optimizeSnapshot.original
      setOptimizeSnapshot(null)
      setOptimizeError('')
      applyOptimizedInput(original)
      return
    }
    if (!canOptimizeComposerText(input)) return
    const requestId = ++optimizeRequestRef.current
    const original = input
    setOptimizing(true)
    setOptimizeMotion('idle')
    pendingOptimizeTextRef.current = null
    setOptimizeError('')
    try {
      const result = await chatApi.optimizePrompt(original, conversationId ?? null)
      if (requestId !== optimizeRequestRef.current) return
      setOptimizeSnapshot({ original, result })
      setOptimizing(false)
      applyOptimizedInput(result)
    } catch (err) {
      if (requestId !== optimizeRequestRef.current) return
      setOptimizeError(err instanceof Error && err.message.trim() ? err.message : t.chatOptimizePromptFailed)
      setOptimizing(false)
      setOptimizeMotion('idle')
    }
  }

  const handleSend = async () => {
    const trimmed = input.trim()
    if (changingBranch || sendPending || (!trimmed && quotes.length === 0 && attachments.length === 0)) return
    const codexGoal = usesExternalRuntime && externalAgentName === 'codex' && isCodexGoalDraft(trimmed)
    const action = codexGoal
      ? undefined
      : findComposerCommands(input, allSlashCommands).find(item => item.command.kind === 'action' && item.command.id !== 'goal')
    if (sendDisabledReason && action?.command.id !== 'reload') return
    if (action) {
      if (disabled) return
      const scope = beginComposerDraftOperation(draftScopeRef.current.key)
      const snapshot = { input, quotes: [...quotes], attachments: [...attachments] }
      const remaining = `${input.slice(0, action.start)}${input.slice(action.end)}`
      setSendPending(true)
      setCommandError('')
      setCommandStatus('')
      try {
        await executeSlashAction(action.command, action.start, action.end)
        if (action.command.id === 'reload' && mountedRef.current && draftScopeRef.current.key === scope.key) {
          setCommandStatus(t.chatSkillReloaded)
        }
      } catch (error) {
        updateComposerDraft(scope.key, draft => (
          draft.input === remaining || !draft.input ? { ...draft, ...snapshot } : draft
        ))
        if (mountedRef.current && draftScopeRef.current.key === scope.key) {
          setCommandError(error instanceof Error ? error.message : String(error))
        }
      } finally {
        scope.release()
        if (mountedRef.current) setSendPending(false)
      }
      return
    }
    historyReadRef.current = null
    // 生成中通过同一个运行时发送入口提交补充消息。
    if (disabled && !onSendWhileRunning) return
    const quotedBlock = quotes
      .map((q) => q.split('\n').map((line) => `> ${line}`).join('\n'))
      .join('\n\n')
    // Keep native slash commands and their arguments verbatim.
    const body = !quotedBlock && trimmed.startsWith('/')
      ? trimmed
      : textWithImageReferences(input, attachments, t.chatComposerImageReference).trim()
    const content = quotedBlock
      ? (body ? `${quotedBlock}\n\n${body}` : quotedBlock)
      : body
    const files = attachments.map(attachment => {
      const file = { ...attachment }
      delete file.offset
      return file
    })
    if (disabled && onSendWhileRunning) {
      if (botDirectReply) onSendWhileRunning(content, files, botDirectReply)
      else onSendWhileRunning(content, files)
      clearSentDraft(draftScopeRef.current.key)
    } else {
      const sendingScope = beginComposerDraftOperation(draftScopeRef.current.key)
      setSendPending(true)
      const sentSnapshot = {
        input,
        quotes: [...quotes],
        attachments: [...attachments],
        botDirectReply,
      }
      let acceptedNotified = false
      let clearedDraftKey: string | null = null
      const notifyAccepted = () => {
        if (acceptedNotified) return
        acceptedNotified = true
        // Creation may migrate the scope even if the welcome composer unmounted.
        clearedDraftKey = sendingScope.key
        clearSentDraft(clearedDraftKey)
        // 后端生成仍在继续，但输入框已经可以接收下一条补充消息。
        setSendPending(false)
      }
      const restoreRejectedDraft = () => {
        if (!acceptedNotified || !clearedDraftKey) return
        const editor = editorRef.current
        const typedAfterAccept = Boolean(editor?.value.trim() || editor?.attachments?.length)
        if (draftScopeRef.current.key !== clearedDraftKey || typedAfterAccept || getComposerDraft(clearedDraftKey)?.botDirectReply) return
        setComposerDraft(clearedDraftKey, sentSnapshot)
        setInput(sentSnapshot.input)
        setQuotes(sentSnapshot.quotes)
        setBotDirectReply(sentSnapshot.botDirectReply)
        setAttachments(sentSnapshot.attachments)
      }
      try {
        const accepted = await onSend(content, files, {
          onAccepted: notifyAccepted,
          ...(botDirectReply && { botDirectReplyTo: botDirectReply.messageId }),
        })
        if (accepted === false) {
          restoreRejectedDraft()
          return
        }
        // 兼容没有“已接收”通知的普通 onSend：Promise 完成后再按旧语义清理。
        notifyAccepted()
      } catch (error) {
        console.error('Failed to submit composer message:', error)
        restoreRejectedDraft()
      } finally {
        sendingScope.release()
        setSendPending(false)
      }
    }
  }

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key !== 'ArrowUp') historyReadRef.current = null
    if (e.isComposing || e.keyCode === 229) return

    if (e.key === 'Tab' && e.shiftKey && modeEntryEnabled && !disabled) {
      e.preventDefault()
      void cycleMode()
      return
    }

    if (suggestionsOpen) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault()
        if (suggestions.length > 0) {
          const step = e.key === 'ArrowDown' ? 1 : -1
          const index = (suggestionIndex + step + suggestions.length) % suggestions.length
          keyboardSuggestionRef.current = true
          setSuggestionIndex(index)
        }
        return
      }
      if (e.key === 'Tab' && (selectedSuggestion || trigger === '/')) {
        e.preventDefault()
        if (selectedSuggestion) {
          selectSuggestion(selectedSuggestion)
        }
        return
      }
      const keepSlashMenuOpen = trigger === '/' && (!usesExternalRuntime || externalCliSlashLoading || !activeToken?.query)
      if (e.key === 'Enter' && !e.shiftKey && (selectedSuggestion || keepSlashMenuOpen || (trigger === '@' && !fileResult))) {
        e.preventDefault()
        if (selectedSuggestion) {
          selectSuggestion(selectedSuggestion)
        }
        return
      }
      if (e.key === 'Escape') {
        e.preventDefault()
        setSuggestionsOpen(false)
        return
      }
    }

    if (
      (e.key === 'ArrowUp' || e.key === 'ArrowDown') &&
      !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey &&
      !sendPending && !optimizeBusy
    ) {
      const el = editorRef.current
      if (!el) return
      const up = e.key === 'ArrowUp'
      if (el.atVerticalBoundary(up ? 'up' : 'down')) {
        if (!historyRef.current && up) {
          if (onLoadInputHistory) {
            e.preventDefault()
            if (historyReadRef.current) return
            const request = {}
            const key = draftScopeRef.current.key
            historyReadRef.current = request
            void onLoadInputHistory().catch(error => {
              console.error('Failed to load input history:', error)
              return null
            }).then(result => {
              if (!mountedRef.current || historyReadRef.current !== request
                || draftScopeRef.current.key !== key || el.value !== input) return
              const entries = (result ?? inputHistory).filter(text => text.trim())
              if (!entries.length) return
              historyRef.current = { entries, index: entries.length - 1, draft: input }
              const next = entries[entries.length - 1]
              historyCaretRef.current = next.length
              setInput(next)
              setSuggestionsOpen(false)
            }).finally(() => { if (historyReadRef.current === request) historyReadRef.current = null })
            return
          }
          const entries = inputHistory.filter((text) => text.trim())
          if (entries.length) historyRef.current = { entries, index: entries.length, draft: input }
        }
        const history = historyRef.current
        if (history) {
          e.preventDefault()
          history.index = Math.max(0, Math.min(history.entries.length, history.index + (up ? -1 : 1)))
          const next = history.entries[history.index] ?? history.draft
          const caret = next.length
          historyCaretRef.current = caret
          setInput(next)
          if (next === input) {
            el.setSelectionRange(caret, caret)
            historyCaretRef.current = null
          }
          setSuggestionsOpen(false)
          if (history.index === history.entries.length) historyRef.current = null
          return
        }
      }
    }

    // 输入栏的弹层开着时，Esc 只关弹层，不继续落到下面的「停止生成」。
    if (e.key === 'Escape' && (toolPanelOpen || presetMenuOpen)) {
      e.preventDefault()
      setToolPanelOpen(false)
      closePresetMenu()
      return
    }

    // 生成中按 Esc = 点停止。只绑在输入框上（发完焦点就在这），
    // 不接全局监听——图片查看器/右键菜单/侧边栏那一堆 Esc 关闭会跟着一块触发。
    if (e.key === 'Escape' && onCancel && cancelVisible && !cancelling) {
      e.preventDefault()
      onCancel()
      return
    }
    if (e.key === 'Escape' && onStopBackgroundWait && !e.repeat) {
      e.preventDefault()
      onStopBackgroundWait()
      return
    }

    if (e.key !== 'Enter' || e.shiftKey) return
    e.preventDefault()
    void handleSend()
  }

  const handleInput = (nextValue: string, cursor: number, nextAttachments: ComposerAttachment[]) => {
    historyRef.current = null
    historyReadRef.current = null
    setInput(nextValue)
    const retained = new Set(nextAttachments.map(attachment => attachment.id))
    for (const attachment of attachments) {
      if (!retained.has(attachment.id)) invalidateComposerAttachmentPath(draftScopeRef.current.key, attachment.path)
    }
    if (attachments.length || nextAttachments.length) setAttachments(nextAttachments)
    setCommandError('')
    setCommandStatus('')
    syncActiveToken(nextValue, cursor)
  }

  const handleSelect = () => {
    const el = editorRef.current
    if (el) syncActiveToken(el.value, el.selectionStart)
  }

  const handlePaste = async (
    e: { clipboardData: Pick<DataTransfer, 'files' | 'getData'>; preventDefault: () => void },
    menuTarget?: ComposerPasteTarget,
    knownNativePaths?: string[],
    operationScope?: AttachmentOperationScope,
    insertion = editorRef.current?.captureAttachmentInsertion({ replaceSelection: true }),
  ) => {
    if (composerLocked || optimizeBusy || (!isTauriRuntime() && !menuTarget)) {
      insertion?.release()
      return
    }

    const scope = operationScope ?? beginComposerAttachmentOperation(draftScopeRef.current.key)
    try {
      const clipText = e.clipboardData.getData('text/plain')
      const spreadsheetText = preferSpreadsheetText(clipText, e.clipboardData.getData('text/html'))
      const attachableClipboardFiles = spreadsheetText ? [] : Array.from(e.clipboardData.files).filter(isAttachableClipboardFile)
      const textarea = editorRef.current
      const selectionStart = textarea?.selectionStart ?? input.length
      const selectionEnd = textarea?.selectionEnd ?? input.length
      const valueBeforePaste = textarea?.value ?? input

      // 需同步拦截的两种情形：剪贴板有 File 对象（阻止文件名文本插入），或超长纯文本
      // （转虚拟附件，阻止正文插入）。必须在任何 await 之前调用 preventDefault——
      // 事件处理是 async 的，等读取完系统文件路径再调，浏览器默认粘贴早已把文本
      // 插入输入框（事后清空又会误删用户已写内容）。
      const preventTextPaste = attachableClipboardFiles.length > 0 || clipText.length > PASTE_TEXT_ATTACHMENT_THRESHOLD
      if (preventTextPaste) e.preventDefault()

      const nativePaths: string[] = knownNativePaths ?? []
      try {
        if (!spreadsheetText && !knownNativePaths && isTauriRuntime()) {
          const native = await api.chatReadClipboardFiles()
          if (native.success && native.files?.length) {
            nativePaths.push(...native.files.map((file) => file.path))
          }
        }
      } catch (err) {
        console.error('Failed to read clipboard files:', err)
      }

      const hasNativeFiles = !spreadsheetText && nativePaths.length > 0
      const hasClipboardFiles = attachableClipboardFiles.length > 0
      if (menuTarget && !menuTarget.isCurrent() && !hasNativeFiles && !hasClipboardFiles) return

      // 纯文字粘贴：短文本放行交给浏览器默认处理；超长文本已在上方同步阶段 preventDefault
      // （正文不会进输入框），这里只需生成内存虚拟 txt 附件（不落盘）。
      if (!hasNativeFiles && !hasClipboardFiles) {
        if (clipText.length > PASTE_TEXT_ATTACHMENT_THRESHOLD) {
          addAttachments([
            {
              id: `pending-att-${crypto.randomUUID()}`,
              type: 'file',
              name: t.chatPastedTextAttachmentName,
              path: `memory://${crypto.randomUUID()}`,
              content: clipText,
            },
          ], scope, insertion)
        } else if (clipText) menuTarget?.insertText(clipText)
        return
      }

      if (hasNativeFiles && textarea && !menuTarget && !preventTextPaste) {
        // The native clipboard result arrives after the editor handles the browser paste.
        if (draftScopeRef.current.key === scope.key) {
          undoAccidentalFilenamePaste(
            textarea,
            valueBeforePaste,
            clipText,
            selectionStart,
            selectionEnd,
          )
        }
      }

      setScopedAttachmentError('', scope)

      try {
        const pastedAttachments: PendingAttachment[] = []

        if (hasNativeFiles) {
          pastedAttachments.push(...await pendingFromPaths(nativePaths))
        } else for (const [index, file] of attachableClipboardFiles.entries()) {
          const ext = file.name.split('.').pop()?.toLowerCase() ?? ''

          if (file.type.startsWith('image/') || IMAGE_EXTENSIONS.includes(ext)) {
            const imageExt = file.type.startsWith('image/')
              ? imageExtensionForMime(file.type)
              : ext
            const name = file.name || `pasted-image-${Date.now()}-${index + 1}.${imageExt}`
            const dataBase64 = await readFileAsBase64(file, t.chatClipboardImageReadFailed)
            const result = await api.chatSavePastedImage(
              name,
              file.type || `image/${imageExt}`,
              dataBase64,
            )
            if (!result.success || !result.path || !result.name) {
              throw new Error(result.error || t.chatPasteImageFailed)
            }
            pastedAttachments.push({
              id: `pending-att-${crypto.randomUUID()}`,
              type: 'image',
              name: result.name,
              path: result.path,
              sizeBytes: file.size,
            })
            continue
          }

          if (file.size <= 0) continue

          const name = file.name || `pasted-file-${Date.now()}-${index + 1}.${ext}`
          const dataBase64 = await readFileAsBase64(file, t.chatClipboardImageReadFailed)
          const result = await api.chatSavePastedAttachment(name, dataBase64)
          if (!result.success || !result.path || !result.name) {
            throw new Error(result.error || t.chatPasteAttachmentFailed)
          }
          pastedAttachments.push({
            id: `pending-att-${crypto.randomUUID()}`,
            type: isVideoFile(result.name) ? 'video' : 'file',
            name: result.name,
            path: result.path,
          })
        }

        if (pastedAttachments.length === 0) {
          setScopedAttachmentError(t.chatNoAddableFiles, scope)
          return
        }

        addAttachments(pastedAttachments, scope, insertion)
      } catch (err) {
        console.error('Failed to paste chat attachment:', err)
        setScopedAttachmentError(
          typeof err === 'string' ? err : err instanceof Error ? err.message : t.chatPasteAttachmentFailed,
          scope,
        )
      }
    } finally {
      insertion?.release()
      scope.release()
    }
  }

  const composerContextMenu = useComposerContextMenu({
    editorRef, scopeKey: draftKeyValue, readOnly: composerLocked || optimizeBusy,
    onError: setAttachmentError,
    onPaste: async (target) => {
      const scope = beginComposerAttachmentOperation(draftScopeRef.current.key)
      const insertion = editorRef.current?.captureAttachmentInsertion({ replaceSelection: true })
      try {
        // 桌面端全部走系统剪贴板；WebView 的 read/readText 会弹出网站权限请求。
        let nativePaths: string[] = []
        const clipboard = new DataTransfer()
        if (isTauriRuntime()) {
          const content = await api.chatReadClipboard()
          if (content.kind === 'text' && !target.isCurrent()) return
          if (content.kind === 'files') nativePaths = content.paths
          if (content.kind === 'text') clipboard.setData('text/plain', content.text)
          if (content.kind === 'image') {
            if (preferSpreadsheetText(content.text ?? '', content.html ?? '')) {
              clipboard.setData('text/plain', content.text ?? '')
              clipboard.setData('text/html', content.html ?? '')
            } else {
              const bytes = Uint8Array.from(atob(content.dataBase64), char => char.charCodeAt(0))
              clipboard.items.add(new File([bytes], 'pasted-image.png', { type: 'image/png' }))
            }
          }
          await handlePaste({ clipboardData: clipboard, preventDefault: () => {} }, target, nativePaths, scope, insertion)
          return
        }
        if (!nativePaths.length) {
          if (navigator.clipboard?.read) {
            const items = await navigator.clipboard.read()
            for (const item of items) {
              const imageType = item.types.find(type => type.startsWith('image/'))
              if (imageType) {
                const blob = await item.getType(imageType)
                clipboard.items.add(new File([blob], `pasted-image.${imageExtensionForMime(imageType)}`, { type: imageType }))
              } else if (item.types.includes('text/plain')) {
                clipboard.setData('text/plain', await (await item.getType('text/plain')).text())
              }
            }
          } else if (navigator.clipboard?.readText) {
            clipboard.setData('text/plain', await navigator.clipboard.readText())
          } else {
            throw new Error('Clipboard is unavailable')
          }
        }
        await handlePaste({ clipboardData: clipboard, preventDefault: () => {} }, target, nativePaths, scope, insertion)
      } catch (err) {
        console.error('Failed to read clipboard:', err)
        setScopedAttachmentError('无法读取剪贴板，请重试或使用 Ctrl+V。', scope)
      } finally {
        insertion?.release()
        scope.release()
      }
    },
  })

  const removeAttachment = (id: string) => {
    const removed = attachments.find((attachment) => attachment.id === id)
    if (removed) {
      invalidateComposerAttachmentPath(draftScopeRef.current.key, removed.path)
    }
    setAttachments((prev) => prev.filter((attachment) => attachment.id !== id))
    setAttachmentError('')
  }

  useEffect(() => {
    if (!autoFocus || (disabled && !draftOnly)) return
    requestAnimationFrame(() => {
      if (shouldComposerAutoFocus(document.activeElement)) {
        const el = editorRef.current
        el?.focus({ preventScroll: true })
        // 恢复草稿后光标应落到末尾，而非开头，省得每次手动移到最后再输入。
        if (el) el.selectionStart = el.selectionEnd = el.value.length
      }
    })
  }, [autoFocus, disabled, draftOnly])

  useEffect(() => {
    if (!autoFocus || !isTauriRuntime()) return
    let cancelled = false
    let unlisten: (() => void) | undefined

    getCurrentWindow().onFocusChanged(({ payload: focused }) => {
      if (!focused || cancelled) return
      requestAnimationFrame(() => {
        if (!cancelled && (!disabled || draftOnly) && shouldComposerAutoFocus(document.activeElement)) {
          editorRef.current?.focus({ preventScroll: true })
        }
      })
    }).then((handler) => {
      if (cancelled) {
        handler()
      } else {
        unlisten = handler
      }
    }).catch((err) => {
      console.error('Failed to listen for chat input focus changes:', err)
    })

    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [autoFocus, disabled, draftOnly])

  usePopoverMenu(toolPanelOpen, () => setToolPanelOpen(false), toolPanelRef)
  // 预设菜单由编辑器持有焦点时打开（按钮不抢焦点），只接 Esc 关闭，不把焦点移进菜单。
  usePopoverMenu(presetMenuOpen, closePresetMenu)

  useEffect(() => {
    if (!suggestionsOpen) return
    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target
      if (!(target instanceof Element)) return
      if (target.closest('[data-chat-slash-panel="true"]')) return
      if (target.closest('[data-chat-composer="true"]')) return
      setSuggestionsOpen(false)
    }
    window.addEventListener('pointerdown', handlePointerDown)
    return () => window.removeEventListener('pointerdown', handlePointerDown)
  }, [suggestionsOpen])

  useLayoutEffect(() => {
    const inner = innerRef.current
    const editor = editorRef.current?.dom
    if (!suggestionsOpen || !inner || !editor) return

    const boundary = inner.closest('.chat-empty-hero, .chat-main-pane')
    const updateSuggestionPanel = () => {
      const anchor = inner.getBoundingClientRect()
      const bounds = boundary?.getBoundingClientRect()
      // Leave a 4px gap by the composer and an 8px inset inside the visible pane.
      const above = anchor.top - Math.max(0, bounds?.top ?? 0) - 12
      const below = Math.min(window.innerHeight, bounds?.bottom ?? window.innerHeight) - anchor.bottom - 12
      // Keep the welcome menu below the composer if there is room for a few rows.
      const direction = layout === 'inline' && (below >= 112 || below >= above) ? 'down' : 'up'
      const maxHeight = Math.max(0, Math.floor(direction === 'down' ? below : above))
      const left = Math.max(0, Math.round(editor.getBoundingClientRect().left - anchor.left))

      setSuggestionPanel(previous => previous?.left === left && previous.direction === direction
        && previous.maxHeight === maxHeight ? previous : { left, direction, maxHeight })
    }

    updateSuggestionPanel()
    window.addEventListener('resize', updateSuggestionPanel)
    boundary?.addEventListener('scroll', updateSuggestionPanel, { passive: true })

    const resizeObserver = typeof ResizeObserver === 'undefined'
      ? null
      : new ResizeObserver(updateSuggestionPanel)
    if (resizeObserver) {
      resizeObserver.observe(inner)
      resizeObserver.observe(editor)
      if (boundary) resizeObserver.observe(boundary)
      const heroStack = inner.closest('.chat-empty-hero-stack')
      if (heroStack) resizeObserver.observe(heroStack)
    }

    return () => {
      window.removeEventListener('resize', updateSuggestionPanel)
      boundary?.removeEventListener('scroll', updateSuggestionPanel)
      resizeObserver?.disconnect()
    }
  }, [layout, suggestionsOpen])

  useLayoutEffect(() => {
    if (!suggestionsOpen || !keyboardSuggestionRef.current) return
    const list = suggestionListRef.current
    const option = list?.children[suggestionIndex]
    if (!list || !option) return

    const viewport = list.getBoundingClientRect()
    const row = option.getBoundingClientRect()
    const padding = getComputedStyle(list)
    const top = viewport.top + list.clientTop + parseFloat(padding.paddingTop)
    const bottom = viewport.top + list.clientTop + list.clientHeight - parseFloat(padding.paddingBottom)
    // Scroll only the list so keyboard navigation keeps the welcome page in place.
    list.scrollTop += Math.floor(Math.min(0, row.top - top)) + Math.ceil(Math.max(0, row.bottom - bottom))
  }, [suggestionIndex, suggestionPanel, suggestions.length, suggestionsOpen])

  useEffect(() => {
    if (!disabled) return
    setToolPanelOpen(false)
    setSuggestionsOpen(false)
  }, [disabled])

  useEffect(() => {
    keyboardSuggestionRef.current = false
    setSuggestionIndex(0)
  }, [trigger, activeToken?.query, suggestionsOpen])

  useEffect(() => {
    if (suggestionIndex < suggestions.length) return
    setSuggestionIndex(Math.max(suggestions.length - 1, 0))
  }, [suggestions.length, suggestionIndex])

  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    let unlisten: (() => void) | undefined

    getCurrentWebview().onDragDropEvent((event) => {
      if (cancelled || composerLocked) return

      if (event.payload.type === 'enter' || event.payload.type === 'over') {
        setDragActive(true)
        setAttachmentError('')
        return
      }

      if (event.payload.type === 'leave') {
        setDragActive(false)
        return
      }

      if (event.payload.type === 'drop') {
        setDragActive(false)
        const scope = beginComposerAttachmentOperation(draftScopeRef.current.key)
        void pendingFromPaths(event.payload.paths)
          .then((attachments) => addAttachments(attachments, scope))
          .finally(() => { scope.release() })
      }
    }).then((handler) => {
      if (cancelled) {
        handler()
      } else {
        unlisten = handler
      }
    }).catch((err) => {
      console.error('Failed to listen for chat attachment drops:', err)
    })

    return () => {
      cancelled = true
      setDragActive(false)
      unlisten?.()
    }
  }, [addAttachments, composerLocked, pendingFromPaths])

  const canSend = (Boolean(input.trim()) || attachments.length > 0)
    && !suggestionsOpen
    && (!disabled || runningInputMode)
    && !sendDisabledReason
    && !sendPending && !changingBranch
  // 发送键与停止键共用输入行右侧那一个槽位（crossfade）。生成中**有东西可发**时把槽位还给
  // 发送键 —— 就是原本那个键、原本的样子，按下去直接发送补充消息。这一刻停止走 Esc（见
  // handleKeyDown）或清空输入框让停止键回来；否则用户在生成中打完字会发现没有键可按。
  const stopOwnsSendSlot = Boolean(cancelVisible && onCancel) && !(runningInputMode && canSend)

  const wrapperClass =
    layout === 'inline'
      ? 'w-full'
      : 'chat-composer-footer shrink-0 px-6 pb-4 pt-2'

  const innerClass = layout === 'inline' ? 'w-full' : 'mx-auto w-full max-w-4xl'
  const suggestionPanelDown = suggestionPanel ? suggestionPanel.direction === 'down' : layout === 'inline'
  const suggestionPanelLeft = suggestionPanel?.left ?? 0
  const hoverSuggestion = (index: number) => {
    keyboardSuggestionRef.current = false
    setSuggestionIndex(index)
  }
  const menuOrigin = layout === 'inline' ? 'top left' : 'bottom left'
  const menuPlacementClass = layout === 'inline'
    ? 'top-full mt-1.5'
    : 'bottom-full mb-1.5'
  // 模式菜单移到发送键旁、右对齐：原点跟随展开方向用右侧
  const modePanelOrigin = layout === 'inline' ? 'top right' : 'bottom right'
  const externalMcpTools = enabledTools.filter(isExternalMcpTool)
  const showMcpSection = externalMcpTools.length > 0 || Boolean(toolsDisabledReason)
  const mcpStatusLine = toolsDisabledReason
    || (externalMcpTools.length > 0 ? `MCP ${externalMcpTools.length}` : '')

  return (
    <div className={wrapperClass}>
      <div ref={innerRef} className={`relative ${innerClass}`}>
        {toolPanelOpen && (
          <>
            <div className="fixed inset-0 z-30" onClick={() => setToolPanelOpen(false)} aria-hidden />
            <div
              ref={toolPanelRef}
              className={`chat-motion-popover absolute inset-x-0 z-40 overflow-hidden kv-menu ${menuPlacementClass}`}
              style={{ ['--chat-popover-origin' as string]: menuOrigin }}
              data-tauri-drag-region="false"
            >
              <div className="space-y-1.5 px-3 py-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-semibold text-neutral-800">Skill</span>
                  {onOpenSkillSettings && (
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() => {
                        setToolPanelOpen(false)
                        onOpenSkillSettings()
                      }}
                    >
                      {t.chatManage}
                    </Button>
                  )}
                </div>
                <div className="text-[11px] leading-4 text-neutral-600">
                  <span className="text-neutral-500">
                    {t.chatSkillsEnabledCount.replace('{n}', String(enabledSkills.length))}
                  </span>
                  {enabledSkills.length > 0 && (
                    <>
                      <span className="text-neutral-300 dark:text-neutral-600"> · </span>
                      <span className="text-neutral-700">
                        {enabledSkills.map((skill) => skill.name).join('、')}
                      </span>
                    </>
                  )}
                </div>

                {showMcpSection && mcpStatusLine && (
                  <div className="border-t border-neutral-200/80 pt-1.5 text-[11px] text-neutral-500">
                    {mcpStatusLine}
                  </div>
                )}

                {(sendDisabledReason || toolStatusHint) && (
                  <p className="rounded-md bg-amber-50 px-2 py-1 text-[11px] leading-4 text-amber-700 dark:bg-amber-400/10 dark:text-amber-200">
                    {sendDisabledReason || toolStatusHint}
                  </p>
                )}
              </div>
            </div>
          </>
        )}
        {suggestionsOpen && (
          <div
            className={`chat-motion-popover absolute z-40 flex flex-col overflow-hidden kv-menu font-sans ${suggestionPanelDown ? 'top-full mt-1' : 'bottom-full mb-1'}`}
            style={{
              ['--chat-popover-origin' as string]: suggestionPanelDown ? 'top left' : 'bottom left',
              ['--chat-popover-start-y' as string]: '0px',
              left: suggestionPanelLeft,
              maxHeight: suggestionPanel?.maxHeight,
              width: trigger === '@'
                ? `min(324px, calc(100% - ${suggestionPanelLeft}px))`
                : `calc(100% - ${suggestionPanelLeft}px)`,
            }}
            data-chat-slash-panel="true"
            data-tauri-drag-region="false"
          >
            <div
              ref={suggestionListRef}
              role="listbox"
              className={`chat-popover-scroll min-h-0 ${trigger === '@' ? 'max-h-[min(308px,46vh)] p-1' : 'max-h-[min(184px,34vh)]'} overflow-x-hidden overflow-y-auto overscroll-contain`}
            >
              {suggestions.length > 0 && (
                suggestions.map((item, index) => {
                  const selected = index === suggestionIndex
                  if (trigger === '@') {
                    const isFolder = !item.bot && !item.plugin && /[\\/]$/.test(item.label)
                    const tooltip = item.bot || item.plugin
                      ? (item.description ? `${item.label} — ${item.description}` : item.label)
                      : item.label
                    const pluginStatusLabel = item.plugin
                      ? item.plugin.status === 'connected'
                        ? (zh ? '已连接' : 'Connected')
                        : item.plugin.status === 'needs_auth'
                          ? (zh ? '需要授权' : 'Needs auth')
                          : (zh ? '未启用' : 'Disabled')
                      : null
                    const kindLabel = item.bot
                      ? (item.bot.paused ? (zh ? '已暂停' : 'Paused') : 'Bot')
                      : item.plugin
                        ? (item.plugin.kind === 'mcp' ? 'MCP' : (zh ? '插件' : 'Plugin'))
                        : isFolder
                          ? (zh ? '文件夹' : 'Folder')
                          : (zh ? '文件' : 'File')
                    return (
                      <button
                        key={item.id}
                        type="button"
                        role="option"
                        aria-selected={selected}
                        title={tooltip}
                        onMouseMove={() => hoverSuggestion(index)}
                        onMouseDown={(event) => event.preventDefault()}
                        onClick={() => selectSuggestion(item)}
                        className={`flex h-[32px] w-full min-w-0 items-center gap-2 rounded-lg px-2.5 text-left transition-colors ${
                          selected
                            ? 'bg-neutral-100 text-neutral-900 dark:bg-white/10 dark:text-neutral-100'
                            : 'text-neutral-800 hover:bg-neutral-50 dark:text-neutral-200 dark:hover:bg-white/5'
                        }`}
                      >
                        {item.bot ? (
                          <BotAvatar
                            avatar={item.bot.avatar}
                            color={item.bot.color}
                            paused={item.bot.paused}
                            size={18}
                            roundedFull
                          />
                        ) : item.plugin ? (
                          <PluginEntityIcon plugin={item.plugin} size={18} />
                        ) : (
                          <FileIcon name={item.label} folder={isFolder} size={16} />
                        )}
                        <span className="flex min-w-0 flex-1 items-baseline gap-2 overflow-hidden">
                          <span className={`truncate text-[13px] ${item.bot || item.plugin ? 'font-medium' : 'font-normal'}`}>
                            {item.label}
                          </span>
                          {pluginStatusLabel && (
                            <span
                              aria-hidden="true"
                              data-plugin-status={item.plugin?.status}
                              className="shrink-0 text-[12px] font-normal text-neutral-400 dark:text-neutral-500"
                            >
                              {pluginStatusLabel}
                            </span>
                          )}
                        </span>
                        <span aria-hidden="true" className="shrink-0 text-[11.5px] text-neutral-400 dark:text-neutral-500">
                          {kindLabel}
                        </span>
                      </button>
                    )
                  }
                  return (
                    <button
                      key={item.id}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      onMouseMove={() => hoverSuggestion(index)}
                      onMouseDown={(event) => event.preventDefault()}
                      onClick={() => selectSuggestion(item)}
                      className={`flex h-[28px] w-full min-w-0 items-center gap-1.5 rounded-md px-2 text-left transition-colors ${
                        selected
                          ? 'bg-neutral-100 text-neutral-900 dark:bg-white/10 dark:text-neutral-100'
                          : 'text-neutral-700 hover:bg-neutral-50 dark:text-neutral-200 dark:hover:bg-white/5'
                      }`}
                    >
                      {item.isSkill ? (
                        <SkillIcon size={14} strokeWidth={1.85} className="shrink-0 text-[var(--text-muted)]" />
                      ) : (
                        <Terminal size={14} strokeWidth={1.85} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
                      )}
                      <span className="min-w-0 flex-1 truncate text-[12px] leading-[18px]">
                        <span className="font-medium">{item.label}</span>
                        {item.argumentHint && (
                          <span className="ml-1 text-[11px] font-normal text-neutral-400 dark:text-neutral-500">
                            {item.argumentHint}
                          </span>
                        )}
                        <span className="ml-1.5 text-[11px] font-normal text-neutral-400 dark:text-neutral-500">
                          {item.description}
                        </span>
                      </span>
                    </button>
                  )
                })
              )}
              {(suggestions.length === 0 || (cliPickerOpen && externalCliSlashLoading)) && (
                <div className="flex min-h-[26px] items-center px-2 py-1 text-[11px] font-medium text-neutral-400 [overflow-wrap:anywhere] dark:text-neutral-500">
                  {trigger === '@' ? (fileResult ? fileResult.error || t.dockSearchEmpty : t.dockLoading)
                    : trigger === '$' && !externalCliSlashLoading ? t.chatNoMatchingSkill
                    : usesExternalRuntime
                    ? (externalCliSlashLoading
                      ? t.chatLoadingCliCommands
                      : scopedCatalog?.hint ?? t.chatNoMatchingCliCommand)
                    : t.chatNoMatchingCommand}
                </div>
              )}
            </div>
          </div>
        )}
        {/* 状态条：集、目标及任务。 */}
        {(statusBarVisible || todoBarVisible || goalSlot) && (
          <div className="chat-composer-status" data-tauri-drag-region="false">
            {statusBarVisible && (
              <div className="chat-composer-environment">
            {statusBarVisible && effectiveSet && (
              <button
                type="button"
                onClick={() => {
                  if (disabled || !onSelectSet) return
                  void onSelectSet(null)
                }}
                disabled={disabled || !onSelectSet}
                className="chat-composer-status-item"
                title={t.chatSetChipExit.replace('{name}', effectiveSet.name)}
              >
                <Layers strokeWidth={1.75} />
                <span className="min-w-0 truncate">{effectiveSet.name}</span>
              </button>
            )}
              </div>
            )}
            {goalSlot}
            {!goalSlot && todoBarVisible && (
              <AgentTodoIndicator todoState={agentTodoState} placement="status" />
            )}
          </div>
        )}

        <div
          data-chat-composer="true"
          className={`chat-composer-shell relative select-none z-10 rounded-2xl border px-3 pb-2 pt-4 transition-[box-shadow,border-color] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)] ${
            dragActive
              ? 'border-accent shadow-[0_2px_12px_rgba(0,0,0,0.06)] ring-2 ring-[var(--accent)]/25 dark:shadow-none'
              : agentPlanActive
                ? 'border-emerald-500 shadow-[0_1px_2px_rgba(0,0,0,0.04),0_4px_10px_-4px_rgba(0,0,0,0.06),0_12px_32px_-14px_rgba(0,0,0,0.14)] focus-within:border-emerald-500 focus-within:shadow-[0_1px_3px_rgba(0,0,0,0.05),0_6px_14px_-6px_rgba(0,0,0,0.07),0_18px_44px_-16px_rgba(16,185,129,0.22)] dark:border-emerald-400 dark:shadow-none dark:focus-within:border-emerald-400'
                : appearance === 'embedded'
                  ? 'border-[var(--theme-surface-border)] shadow-none focus-within:border-[var(--kv-focus-border)]'
                  : 'border-black/[0.08] shadow-[0_1px_2px_rgba(0,0,0,0.05)] dark:border-white/[0.06] dark:shadow-none'
          }`}
        >
          {dragActive && (
            <div className="chat-motion-fade-up mb-2 rounded-2xl border border-dashed border-[var(--accent)]/70 bg-[var(--accent)]/10 px-3 py-2 text-center text-[13px] font-medium text-accent-hover">
              {t.chatDropToAttach}
            </div>
          )}
          {attachments.length > 0 && (
            <div className="chat-motion-fade-up mb-2 px-1">
              <ChatAttachments
                attachments={attachments}
                variant="composer"
                onRemove={composerLocked ? undefined : removeAttachment}
                onEditAttachment={setEditingAttachment}
                onImageThumbnail={onImageThumbnail}
              />
            </div>
          )}
          {commandStatus && !commandError && (
            <div role="status" className="text-xs text-muted">{commandStatus}</div>
          )}
          {attachmentError && (
            <ErrorNotice message={attachmentError} />
          )}
          {optimizeError && !attachmentError && (
            <ErrorNotice message={optimizeError} />
          )}
          {commandError && (
            <ErrorNotice message={commandError} />
          )}
          {(botDirectReply || quotes.length > 0) && (
            <div className="chat-motion-fade-up mb-2 flex flex-col gap-1.5">
              {botDirectReply && <div className="kv-quote-chip">
                <TextQuote size={14} className="kv-quote-chip-icon" aria-hidden="true" />
                <span className="kv-quote-chip-text" title={botDirectReply.label}>{botDirectReply.label}</span>
                <IconButton size="xs" variant="ghost" label={t.chatRemoveQuote} onClick={() => setBotDirectReply(undefined)}>
                  <X size={13} aria-hidden="true" />
                </IconButton>
              </div>}
              {quotes.map((q, i) => (
                <div key={i} className="kv-quote-chip">
                  <TextQuote size={14} className="kv-quote-chip-icon" />
                  <span className="kv-quote-chip-text">{q.replace(/\[([^\]]+)\]\((#[^)]+)\)/g, '$1')}</span>
                  <button
                    type="button"
                    className="kv-quote-chip-remove"
                    onClick={() => setQuotes((prev) => prev.filter((_, idx) => idx !== i))}
                    aria-label={t.chatRemoveQuote}
                    data-tauri-drag-region="false"
                  >
                    <X size={13} />
                  </button>
                </div>
              ))}
            </div>
          )}
          {(sendDisabledReason || toolStatusHint) && !attachmentError && (
            <div className="chat-motion-fade-up mb-2 px-1 text-[12px] text-warning">
              {sendDisabledReason || toolStatusHint}
            </div>
          )}
          <div className="relative px-1">
            <div className="relative w-full">
              <ComposerEditor
                ref={editorRef}
                value={input}
                scopeKey={draftKeyValue}
                commands={allSlashCommands}
                bots={mentionableBots}
                plugins={usesChatRuntime ? undefined : composerPlugins}
                attachments={attachments}
                imageThumbnails={imageThumbnails}
                readOnly={sendPending || optimizeBusy}
                busy={sendPending || optimizeBusy}
                onChange={handleInput}
                onPaste={(e) => { if (e.clipboardData) void handlePaste({ clipboardData: e.clipboardData, preventDefault: () => e.preventDefault() }) }}
                onContextMenu={composerContextMenu.onContextMenu}
                onKeyDown={handleKeyDown}
                onSelect={handleSelect}
                onAnimationEnd={(event) => {
                  if (event.animationName === 'chat-composer-optimize-in') setOptimizeMotion('idle')
                }}
                placeholder={usesChatRuntime ? t.chatComposerChatPlaceholder : t.chatComposerPlaceholder}
                className={`${optimizing ? 'is-optimizing' : ''} ${optimizeMotion === 'out' ? 'is-optimize-out' : ''} ${optimizeMotion === 'in' ? 'is-optimize-reveal' : ''}`}
              />
              {composerContextMenu.menu}
            </div>
          </div>

        {/* 底部功能栏：在卡片内，左侧操作与状态，右侧上下文和发送。 */}
        <div className="chat-composer-tools" data-tauri-drag-region="false">
            <div className="chat-composer-tool-group">
            <ComposerAddMenu
              onAddAttachment={() => void openAttachmentPicker()}
              directories={additionalDirectories}
              onChangeAdditionalDirectories={onChangeAdditionalDirectories}
              primaryRootPath={additionalDirectoryPrimaryRoot}
              externalAgentId={usesExternalRuntime ? externalAgentName : null}
              disabled={disabled}
              layout={layout}
              onBeforeOpen={() => {
                setSuggestionsOpen(false)
                setToolPanelOpen(false)
                closePresetMenu()
              }}
              sourcesPanel={
                onChangeKnowledgeBaseIds && onSetWebSearchMode ? (
                  <SourcesButton
                    knowledgeBaseIds={effectiveKnowledgeBaseIds}
                    onChangeKnowledgeBaseIds={onChangeKnowledgeBaseIds}
                    forceKnowledgeSearch={forceKnowledgeSearch}
                    onToggleForceKnowledgeSearch={onToggleForceKnowledgeSearch}
                    mcpServers={mcpServers}
                    onToggleMcpServer={onToggleMcpServer ?? (() => {})}
                    webSearchMode={webSearchMode}
                    onSetWebSearchMode={onSetWebSearchMode}
                    builtinWebSearchSupported={builtinWebSearchSupported}
                    onOpenSettings={onOpenSettings}
                  />
                ) : undefined
              }
              sourcesActive={effectiveKnowledgeBaseIds.length > 0 || webSearchMode !== 'off'}
            />
            {showAssistantEntry && onOpenAssistantCenter && (
              <AssistantPicker
                currentAssistant={currentAssistant}
                onSelect={onSelectAssistant ?? (() => {})}
                onOpenCenter={onOpenAssistantCenter}
                disabled={disabled}
                layout={layout}
              />
            )}
            {!usesExternalRuntime && onChangeReplyModels && (
              <div className="min-w-0 shrink" data-tauri-drag-region="false">
                <MultiModelSelector
                  value={replyModels}
                  onChange={(models) => void onChangeReplyModels(models)}
                  placement={layout === 'inline' ? 'down' : 'up'}
                />
              </div>
            )}

            <IconButton
              size="sm"
              shape="circle"
              label={
                optimizing
                  ? t.chatOptimizePrompt
                  : canUndoOptimize
                    ? t.chatOptimizePromptUndo
                    : !input.trim()
                      ? t.chatOptimizePromptEmpty
                      : input.trim().startsWith('/')
                        ? t.chatOptimizePromptSlash
                        : t.chatOptimizePrompt
              }
              onClick={() => void handleOptimizePrompt()}
              disabled={composerLocked || optimizeBusy || (!canUndoOptimize && !canOptimizeComposerText(input))}
              className={`shrink-0 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-neutral-300/60 disabled:opacity-50 dark:focus-visible:ring-neutral-600 ${
                optimizing ? 'is-prompt-optimizing' : ''
              } ${
                canUndoOptimize
                  ? 'text-success'
                  : 'text-neutral-500'
              }`}
            >
              <WandSparkles size={18} strokeWidth={1.75} />
            </IconButton>
            {layout === 'inline' && workspacePicker && (
              <ComposerWorkspacePicker key={workspacePicker.project?.id ?? ''} {...workspacePicker}
                disabled={Boolean(disabled) || sendPending || changingBranch} onBranchBusy={setChangingBranch} />
            )}
            </div>
            <div className="chat-composer-tool-actions ml-auto flex items-center justify-end gap-2">
            {presetEntryEnabled && activePresetOption && (
              <div className="relative min-w-0 max-w-full shrink-0 self-center">
                <button
                  type="button"
                  onClick={togglePresetMenu}
                  onMouseDown={(event) => event.preventDefault()}
                  disabled={disabled}
                  className={`inline-flex h-[26px] max-w-full items-center gap-0.5 rounded-full px-1.5 text-left text-[12px] font-semibold transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-neutral-300/60 dark:focus-visible:ring-neutral-600 ${
                    presetMenuOpen
                      ? 'bg-neutral-200 text-neutral-800'
                      : activePresetPillClass.idle
                  } disabled:cursor-default disabled:opacity-50`}
                  aria-expanded={presetMenuOpen}
                  aria-haspopup="menu"
                  title={presetLocked && presetLockedReason ? presetLockedReason : t.chatSwitchAgentPreset}
                >
                  <span className="min-w-0 truncate">{activePresetOption.label}</span>
                  <ChevronDown
                    size={12}
                    strokeWidth={2}
                    className={`shrink-0 text-neutral-400 transition-transform ${
                      presetMenuOpen ? 'rotate-180' : ''
                    }`}
                  />
                </button>
                {presetMenuOpen && (
                  <>
                    <div className="fixed inset-0 z-30" onClick={closePresetMenu} aria-hidden />
                    <div
                      className={`chat-motion-popover absolute right-0 z-40 w-[min(236px,calc(100vw-32px))] overflow-visible kv-menu ${menuPlacementClass}`}
                      style={{ ['--chat-popover-origin' as string]: modePanelOrigin }}
                      data-tauri-drag-region="false"
                      role="menu"
                    >
                      {presetOptions.map((option) => {
                        const active = option.value === presetValue
                        return (
                          <button
                            key={option.value}
                            type="button"
                            role="menuitemradio"
                            aria-checked={active}
                            disabled={presetLocked && !active}
                            onClick={() => void pickPreset(option.value)}
                            className={`kv-menu-row transition-colors ${
                              active
                                ? 'bg-neutral-100 text-neutral-950'
                                : 'text-neutral-800 hover:bg-neutral-100'
                            } disabled:cursor-default disabled:opacity-50`}
                          >
                            <span className="min-w-0 flex-1 leading-tight">
                              <span className="block truncate text-[12px] font-semibold">{option.label}</span>
                              {option.description && (
                                <span className="block truncate text-[10px] font-medium text-neutral-400 dark:text-neutral-500">
                                  {option.description}
                                </span>
                              )}
                            </span>
                            {active && (
                              <Check size={13} strokeWidth={2} className="shrink-0 text-neutral-500" />
                            )}
                          </button>
                        )
                      })}
                    </div>
                  </>
                )}
              </div>
            )}

            {/* 注入 placement：上下文弹层贴按钮紧凑展开，仅翻转方向随 layout */}
            {isValidElement<{ placement?: 'up' | 'down' }>(contextSlot)
              ? cloneElement(contextSlot, {
                  placement: layout === 'inline' ? 'down' : 'up',
                })
              : contextSlot}

            {/* 发送 / 停止：卡片底部右端的圆钮。两按钮共存于同一槽位，做 opacity+scale
                crossfade。谁占槽位见 `stopOwnsSendSlot`：生成中打了字就归发送键。 */}
            <div className="chat-composer-send-slot relative h-8 w-8 shrink-0">
              <button
                type="button"
                onClick={() => void handleSend()}
                disabled={!canSend}
                tabIndex={stopOwnsSendSlot ? -1 : undefined}
                title={sendDisabledReason || (canSend ? t.chatSend : t.chatSendHintEmpty)}
                aria-label={sendDisabledReason || t.chatSend}
                aria-hidden={stopOwnsSendSlot}
                className={`chat-composer-send absolute inset-0 flex items-center justify-center rounded-full transition-[opacity,transform,background-color,color] ease-kv-standard ${
                  stopOwnsSendSlot
                    ? 'pointer-events-none scale-90 opacity-0'
                    : 'opacity-100'
                } ${canSend ? 'is-ready' : ''}`}
              >
                <ArrowUp size={14} strokeWidth={1.8} />
              </button>
              {onCancel ? (
                <button
                  type="button"
                  onClick={onCancel}
                  disabled={cancelling}
                  tabIndex={stopOwnsSendSlot ? undefined : -1}
                  aria-hidden={!stopOwnsSendSlot}
                  className={`absolute inset-0 flex items-center justify-center rounded-full bg-neutral-900 text-neutral-50 transition-[opacity,transform,background-color,color] ease-kv-standard hover:bg-neutral-700 disabled:bg-neutral-300 disabled:text-neutral-500 dark:disabled:text-neutral-500 ${
                    stopOwnsSendSlot ? 'opacity-100' : 'pointer-events-none scale-90 opacity-0'
                  }`}
                  title={cancelling ? t.chatStopping : t.chatStopGenerating}
                  aria-label={cancelling ? t.chatStopping : t.chatStopGeneratingShort}
                >
                  <Square size={12} strokeWidth={2.4} fill="currentColor" />
                </button>
              ) : null}
            </div>
            </div>
          </div>
        </div>

          {/* 虚拟文本附件（粘贴长文本生成的 txt）编辑弹窗 */}
          {editingAttachment?.content !== undefined && (
            <PastedTextEditorModal
              name={editingAttachment.name}
              initialContent={editingAttachment.content}
              onSave={(content) => updateAttachmentContent(editingAttachment.id, content)}
              onClose={() => setEditingAttachment(null)}
            />
          )}
      </div>
    </div>
  )
})
