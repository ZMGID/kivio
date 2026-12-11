import type { ChatMessageSegment, ToolCallRecord } from './types'
import type { Lang } from '../components/i18n'
import type { ToolBrandId } from '../components/ToolBrandIcon'
import remarkParse from 'remark-parse'
import { unified } from 'unified'
import { foldToolName } from './askUserTools'
import { normalizeToolCallStatus } from './toolStatus'
import { isImageArtifact } from './artifacts'
import { kivioMcpInvocation, kivioMcpResult } from './kivioMcpTool'
import { parseMcpToolCall } from './mcpToolDisplay'

export function segmentToolCallId(segment: ChatMessageSegment): string {
  return segment.tool_call_id ?? segment.toolCallId ?? ''
}

export function toolRecordRawName(toolCall: ToolCallRecord): string {
  return toolCall.tool_name || toolCall.toolName || toolCall.name || ''
}

/**
 * 展示/分类用的规范工具名：小写 + 去分隔符后查别名。
 * dsh 在 Windows 上把 bash 报成 `pwsh`；claude 是 PascalCase 的 `Bash` / `Read`。
 */
const TOOL_NAME_ALIASES: Record<string, string> = {
  webfetch: 'web_fetch',
  fetchurl: 'web_fetch',
  webextract: 'web_fetch',
  readurlcontent: 'web_fetch',
  websearch: 'web_search',
  searchweb: 'web_search',
  googlewebsearch: 'google_web_search',
  googlesearch: 'google_web_search',
  xsearch: 'x_search',
  webfindinpage: 'web_find_in_page',
  todowrite: 'todo_write',
  todoread: 'todo_read',
  settodolist: 'todo_write',
  todolist: 'todo_write',
  updatesteps: 'todo_write',
  multiedit: 'edit',
  notebookedit: 'edit',
  notebookread: 'read',
  applypatch: 'edit',
  patch: 'edit',
  replace: 'edit',
  strreplacefile: 'edit',
  searchreplace: 'edit',
  hashlineedit: 'edit',
  replacefilecontent: 'edit',
  multireplacefilecontent: 'edit',
  writetofile: 'write',
  hashlineread: 'read',
  codexreadfile: 'read',
  readmanyfiles: 'read',
  readmediafile: 'read',
  hashlinegrep: 'grep',
  codexgrepfiles: 'grep',
  grepsearch: 'grep',
  codesearch: 'code_search',
  findbyname: 'glob',
  codexlistdir: 'list_dir',
  listdirectory: 'list_dir',
  list: 'list_dir',
  viewfileoutline: 'view_file_outline',
  viewcodeitem: 'view_code_item',
  askuserquestion: 'ask_user',
  question: 'ask_user',
  clarify: 'ask_user',
  pwsh: 'bash',
  powershell: 'bash',
  cmd: 'bash',
  shell: 'bash',
  terminal: 'bash',
  runshellcommand: 'bash',
  runterminalcmd: 'bash',
  runterminalcommand: 'bash',
  executecode: 'eval',
  writestdin: 'write_stdin',
  commandstatus: 'command_status',
  sendcommandinput: 'send_command_input',
  managetask: 'manage_task',
  listbackgroundprocesses: 'manage_task',
  process: 'manage_task',
  processmanage: 'manage_task',
  joboutput: 'run_command',
  joblist: 'run_command',
  jobkill: 'run_command',
  gettaskoutput: 'task_output',
  getcommandorsubagentoutput: 'task_output',
  readbackgroundoutput: 'task_output',
  taskoutput: 'task_output',
  waittasks: 'wait_tasks',
  waitagent: 'wait_tasks',
  waitcommandsorsubagents: 'wait_tasks',
  waitfor: 'wait_tasks',
  killtask: 'kill_task',
  killcommandorsubagent: 'kill_task',
  killterminalcommand: 'kill_task',
  taskstop: 'kill_task',
  taskget: 'task_get',
  getgoal: 'get_goal',
  creategoal: 'create_goal',
  updategoal: 'update_goal',
  readimage: 'read',
  viewfile: 'read',
  viewimage: 'image_view',
  readfile: 'read_file',
  writefile: 'write_file',
  editfile: 'edit_file',
  visionanalyze: 'mixer_vision',
  imagegen: 'image_generation',
  imagegeneration: 'image_generation',
  generateimage: 'image_generation',
  imageedit: 'image_edit',
  imagetovideo: 'video_gen',
  referencetovideo: 'video_gen',
  videogen: 'video_gen',
  runcode: 'bash',
  toolsearch: 'tool_search',
  searchtool: 'tool_search',
  usetool: 'tool_call',
  activateskill: 'skill',
  skillview: 'skill_view',
  skillmanage: 'skill_manage',
  skillslist: 'skills_list',
  sessionsearch: 'session_search',
  enterplanmode: 'enter_plan_mode',
  exitplanmode: 'exit_plan_mode',
  planenter: 'enter_plan_mode',
  planexit: 'exit_plan_mode',
  schedulercreate: 'schedule_create',
  schedulerlist: 'schedule_list',
  schedulerdelete: 'schedule_delete',
  scheduleedit: 'schedule_update',
  scheduleview: 'schedule_view',
  croncreate: 'cron_create',
  crondelete: 'cron_delete',
  cronlist: 'cron_list',
  schedulewakeup: 'schedule_wakeup',
  enterworktree: 'enter_worktree',
  exitworktree: 'exit_worktree',
  teamcreate: 'team_create',
  teamdelete: 'team_delete',
  listmcpresourcestool: 'list_mcp_resources',
  readmcpresourcetool: 'read_mcp_resource',
  remotetrigger: 'remote_trigger',
  pushnotification: 'push_notification',
  notifyuser: 'push_notification',
  requestaccess: 'request_access',
  getaccess: 'get_access',
  present: 'present_artifacts',
  listsubagentmodels: 'list_subagent_models',
  browsersubagent: 'browser_subagent',
  updatefocus: 'update_focus',
  updatetopic: 'update_topic',
  definesubagent: 'define_subagent',
  managesubagents: 'manage_subagents',
  sendsubagentmessage: 'send_message',
  runworkflow: 'run_workflow',
  searchmarketplace: 'search_marketplace',
  listpluginaccounts: 'list_plugin_accounts',
  subagent: 'agent',
  subagentfork: 'agent',
  listagents: 'agent',
  sendmessage: 'agent',
  interruptagent: 'agent',
  workflow: 'agent',
  ralph: 'agent',
  cordisdefine: 'run_command',
  cordisrun: 'run_command',
  cordisstop: 'run_command',
  cordisundefine: 'run_command',
}

const KNOWN_ACP_RUN_TOOLS = new Set([
  'read_file', 'view_file', 'write_file', 'write_to_file', 'edit_file',
  'replace_file_content', 'multi_replace_file_content', 'view_file_outline', 'view_code_item',
  'grep_search', 'find_by_name', 'list_dir', 'search_web', 'read_url_content',
  'run_command', 'command_status', 'send_command_input', 'manage_task',
  'generate_image', 'browser_subagent', 'invoke_subagent', 'start_subagent',
  'update_steps', 'update_focus',
  'ask_question', 'define_subagent', 'manage_subagents', 'send_message',
  'run_workflow', 'swarm', 'post_message', 'read_board', 'swarm_wait',
  'search_marketplace', 'list_plugin_accounts',
  'x_search', 'web_search', 'web_fetch', 'image_gen', 'image_edit', 'video_gen',
  'view_image', 'lsp', 'monitor', 'sleep', 'clock',
  'scheduler_create', 'scheduler_list', 'scheduler_delete',
  'enter_plan_mode', 'exit_plan_mode', 'memory_search', 'update_goal',
])

interface CodexCommandAction {
  type: 'read' | 'listFiles' | 'search'
  path?: string
  query?: string
}

function codexSingleCommandAction(args: Record<string, unknown> | null): CodexCommandAction | null {
  const actions = Array.isArray(args?.commandActions) ? args.commandActions : null
  if (!actions || actions.length !== 1) return null
  const action = recordObject(actions[0])
  const type = recordString(action?.type)
  if (type === 'read') {
    const path = recordString(action?.path).trim()
    return path ? { type: 'read', path } : null
  }
  if (type === 'listFiles') {
    const path = recordString(action?.path).trim()
    return { type: 'listFiles', path: path || '.' }
  }
  if (type === 'search') {
    const query = recordString(action?.query).trim()
    const path = recordString(action?.path).trim()
    return query ? { type: 'search', query, path: path || undefined } : null
  }
  return null
}

function foldedToolName(toolCall: ToolCallRecord): string {
  return foldToolName(toolRecordRawName(toolCall))
}

export function canonicalToolName(toolCall: ToolCallRecord): string {
  const kivio = kivioMcpInvocation(toolCall)
  switch (kivio?.name) {
    case 'kivio_web_search': return 'web_search'
    case 'kivio_web_fetch': return 'web_fetch'
    case 'kivio_knowledge_search': return 'knowledge_search'
    case 'kivio_generate_image': return 'mixer_generate_image'
  }
  const reportedName = toolRecordRawName(toolCall)
  const frame = kivio ? null : acpToolFrame(toolCall)
  const resolved = acpToolAction(frame, reportedName)
    ?? (toolCall.source === 'external_cli' ? acpTitleAction(reportedName) : undefined)
    ?? reportedName
  const raw = resolved.toLowerCase()
  if (toolCall.source === 'native' && (raw === 'native__task' || raw === 'native__wait')) return raw.slice(8)
  if (raw === 'send_message') return 'send_message'
  if (raw === 'sendmessage') {
    const args = parsedToolArguments(toolCall)
    if (args && (args.to || args.recipient || args.summary || args.message)) return 'send_message'
  }
  const folded = foldToolName(raw)
  if (folded === 'strreplaceeditor') {
    const command = recordString(parsedToolArguments(toolCall)?.command)
    if (command === 'view') return 'read'
    if (command === 'create') return 'write'
    return 'edit'
  }
  if (folded.startsWith('cordisinspect')) return 'read'
  const canonical = TOOL_NAME_ALIASES[folded] ?? raw
  if (toolCall.source === 'external_cli') {
    if (canonical === 'web_search') {
      const action = recordString(parsedToolArguments(toolCall)?.action)
      if (action === 'openPage' || action === 'open_page') return 'web_fetch'
      if (action === 'findInPage' || action === 'find_in_page') return 'web_find_in_page'
    }
    if (canonical === 'bash' || canonical === 'run_command') {
      const rawArgs = toolCall.arguments ?? toolCall.args ?? toolCall.input
      if (typeof rawArgs !== 'string' || rawArgs.includes('commandActions')) {
        const action = codexSingleCommandAction(parsedToolArguments(toolCall))
        if (action?.type === 'read') return 'read'
        if (action?.type === 'listFiles') return 'list_dir'
        if (action?.type === 'search') return 'grep'
      }
    }
  }
  return canonical
}

const BRAND_TOKEN_MAP: Record<string, ToolBrandId> = {
  x: 'x',
  twitter: 'x',
  google: 'google',
  gdocs: 'google',
  gsheets: 'google',
  gslides: 'google',
  gmail: 'google',
  gcal: 'google',
  gdrive: 'google',
  gemini: 'google',
  github: 'github',
  gh: 'github',
  notion: 'notion',
  figma: 'figma',
  linear: 'linear',
  slack: 'slack',
  chrome: 'chrome',
  chromedevtools: 'chrome',
  playwright: 'chrome',
  tavily: 'tavily',
  exa: 'exa',
  examcp: 'exa',
  perplexity: 'perplexity',
  grok: 'grok',
  xai: 'grok',
  openai: 'openai',
  claude: 'claude',
  anthropic: 'claude',
  kimi: 'kimi',
  moonshot: 'kimi',
  deepseek: 'deepseek',
  ollama: 'ollama',
  zhipu: 'zhipu',
  chatglm: 'zhipu',
  glm: 'zhipu',
  brave: 'brave',
  bravesearch: 'brave',
  bocha: 'bocha',
  serper: 'serper',
  tinyfish: 'tinyfish',
  tinyfishmcp: 'tinyfish',
  searxng: 'searxng',
  sofya: 'sofya',
  specstream: 'specstream',
  keenable: 'keenable',
  vercel: 'vercel',
  cloudflare: 'cloudflare',
  huggingface: 'huggingface',
  hf: 'huggingface',
  aws: 'aws',
  azure: 'azure',
  onedrive: 'azure',
  outlook: 'azure',
  sharepoint: 'azure',
  gcp: 'google',
  obsidian: 'obsidian',
  snowflake: 'snowflake',
  zapier: 'zapier',
}

export function matchBrandToken(value: string): ToolBrandId | null {
  const trimmed = value.trim().toLowerCase()
  if (!trimmed) return null
  const compact = trimmed.replace(/[_\-\s]+/g, '')
  if (BRAND_TOKEN_MAP[compact]) return BRAND_TOKEN_MAP[compact]
  for (const part of trimmed.split(/[^a-z0-9]+/)) {
    if (!part || part === 'mcp' || part === 'server' || part === 'plugin' || part === 'official') continue
    if (BRAND_TOKEN_MAP[part]) return BRAND_TOKEN_MAP[part]
  }
  return null
}

function mcpQualifiedServer(rawName: string): string {
  const lower = rawName.trim().toLowerCase()
  const mcpPrefixed = /^mcp__([a-z0-9_-]+)__/.exec(lower)?.[1]
  if (mcpPrefixed) return mcpPrefixed
  const sep = /^([a-z0-9_-]+)(?:__|\/|\.)[a-z0-9_-]+/.exec(lower)?.[1]
  if (sep && sep !== 'mcp' && sep !== 'native') return sep
  return ''
}

/** 识别工具对应的专属品牌图标：优先原生品牌工具（X search / Google search）和
 *  带明确服务商的 web_search，其次识别第三方 MCP 服务或品牌前缀工具。 */
export function resolveToolBrand(toolCall: ToolCallRecord): ToolBrandId | null {
  const canonical = canonicalToolName(toolCall)
  if (canonical === 'x_search') return 'x'
  if (canonical === 'google_web_search') return 'google'
  if (canonical === 'web_search' || canonical === 'search_web') {
    const structured = kivioMcpInvocation(toolCall)?.name === 'kivio_web_search'
      ? kivioMcpResult(toolCall)
      : recordObject(toolCall.structured_content ?? toolCall.structuredContent)
    const provider = recordString(structured?.provider)
    return provider ? matchBrandToken(provider) : null
  }
  const mcp = parseMcpToolCall(toolCall)
  if (mcp) {
    const mcpBrand = matchBrandToken(mcp.serverKey) ?? matchBrandToken(mcp.serverDisplayName)
    if (mcpBrand) return mcpBrand
    return null
  }
  const server = recordString(toolCall.server_name || toolCall.serverName || toolCall.server_id || toolCall.serverId)
  if (/^(?:kivio-server|kivio)$/i.test(server)) return null
  if (server) {
    const serverBrand = matchBrandToken(server)
    if (serverBrand) return serverBrand
  }
  const rawName = toolRecordRawName(toolCall)
  const qualifiedServer = mcpQualifiedServer(rawName)
  if (qualifiedServer && !/^(?:kivio-server|kivio)$/i.test(qualifiedServer)) {
    const qualifiedBrand = matchBrandToken(qualifiedServer)
    if (qualifiedBrand) return qualifiedBrand
  }
  const prefix = /^([a-z0-9]+)_/.exec(rawName.trim().toLowerCase())?.[1]
  if (prefix && prefix !== 'x' && prefix !== 'gh' && prefix !== 'hf' && BRAND_TOKEN_MAP[prefix]) {
    return BRAND_TOKEN_MAP[prefix]
  }
  return null
}

/** Edit/Write 类工具名（含外部 CLI 的 Edit/Write/MultiEdit/NotebookEdit 变体）。 */
function isFileWriteToolName(toolCall: ToolCallRecord): boolean {
  const name = canonicalToolName(toolCall)
  return name === 'write' || name === 'write_file' || name === 'edit' || name === 'edit_file'
}

function recordObject(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function recordString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

const parsedArgsCache = new WeakMap<ToolCallRecord, { raw: unknown; parsed: Record<string, unknown> | null }>()

function parsedToolArguments(toolCall: ToolCallRecord): Record<string, unknown> | null {
  const value = toolCall.arguments ?? toolCall.args ?? toolCall.input
  const cached = parsedArgsCache.get(toolCall)
  if (cached && cached.raw === value) return cached.parsed
  let parsed: Record<string, unknown> | null
  if (typeof value !== 'string') {
    parsed = recordObject(value)
  } else {
    try {
      parsed = recordObject(JSON.parse(value))
    } catch {
      parsed = null
    }
  }
  parsedArgsCache.set(toolCall, { raw: value, parsed })
  return parsed
}

function acpToolFrame(toolCall: ToolCallRecord, parsed?: ReturnType<typeof parsedToolArguments>): Record<string, unknown> | null {
  if (toolCall.source !== 'external_cli') return null
  const structured = recordObject(toolCall.structured_content ?? toolCall.structuredContent)
  if (structured?.sessionUpdate === 'tool_call' || structured?.sessionUpdate === 'tool_call_update') return structured
  const args = parsed === undefined ? parsedToolArguments(toolCall) : parsed
  return args?.sessionUpdate === 'tool_call' || args?.sessionUpdate === 'tool_call_update' ? args : null
}

export function isAcpToolCall(toolCall: ToolCallRecord): boolean {
  return acpToolFrame(toolCall) !== null
}

function acpTitleAction(title: string): string | undefined {
  const trimmed = title.trim()
  if (!trimmed) return undefined
  if (/^x[\s_]+search(?=$|[:\s])/i.test(trimmed)) return 'x_search'
  if (/^web[\s_]?search(?=$|[:\s])/i.test(trimmed)) return 'web_search'
  if (/^(?:web[\s_]?fetch|fetch)(?=$|[:\s])/i.test(trimmed)) return 'web_fetch'
  if (/^imagine-edit(?=$|[:\s])/i.test(trimmed)) return 'image_edit'
  if (/^imagine(?=$|[:\s])/i.test(trimmed)) return 'image_generation'
  if (/^(?:reference-to-video|image-to-video)(?=$|[:\s])/i.test(trimmed)) return 'video_gen'
  if (/^memory[\s_]+search(?=$|[:\s])/i.test(trimmed)) return 'memory_search'
  if (/^apply[\s_]+patch(?=$|[:\s])/i.test(trimmed)) return 'edit'
  if (/^task[\s_]+output(?=$|[:\s])/i.test(trimmed)) return 'task_output'
  if (/^(?:wait[\s_]+tasks|await)(?=$|[:\s])/i.test(trimmed)) return 'wait_tasks'
  if (/^kill[\s_]+task(?=$|[:\s])/i.test(trimmed)) return 'kill_task'
  if (/^sleep(?=$|[:\s])/i.test(trimmed)) return 'sleep'
  if (/^skill(?=$|:)/i.test(trimmed)) return 'skill'
  const runMatch = /^(?:run|running)\s+([a-z][a-z0-9_]+)\??$/i.exec(trimmed)
  if (runMatch) {
    const candidate = runMatch[1].toLowerCase()
    if (KNOWN_ACP_RUN_TOOLS.has(candidate)) return candidate
  }
  const action = /^(read(?:_file)?|edit(?:_file)?|write(?:_file)?|grep|glob(?:_files)?|search_files|list_dir|view_file|web_?search|web_?fetch)(?=$|[:\s])/i.exec(trimmed)?.[1]
  return action || undefined
}

function acpTitleSuffix(title: string): string {
  const colon = title.indexOf(':')
  if (colon < 0) return ''
  return title.slice(colon + 1).trim()
}

function acpToolAction(frame: Record<string, unknown> | null, title: string): string | undefined {
  if (!frame) return undefined
  const input = recordObject(frame.rawInput) ?? recordObject(frame.args)
  const meta = recordObject(frame._meta)
  const xaiTool = recordObject(meta?.['x.ai/tool'])
  const name = [xaiTool?.name, frame.toolName, frame.name, input?.variant]
    .map(recordString)
    .find(value => value.trim())
  if (name) return name.trim()
  // ACP kinds are broad. A title can still identify the actual tool (e.g. Glob, Write, or X search).
  const titleText = recordString(frame.title).trim() || title
  const action = acpTitleAction(titleText)
  if (action) return action
  switch (frame.kind) {
    case 'read': return 'read'
    case 'edit': return 'edit'
    case 'execute':
      // Gemini can send the command as its title with no rawInput.
      return !input || Object.keys(input).length === 0 || acpCommand(input) ? 'run_command' : undefined
    case 'search': return 'search_files'
    case 'fetch': return 'web_fetch'
    case 'delete': return 'delete'
    case 'move': return 'move'
    case 'think': return 'think'
    default: return undefined
  }
}

function acpCommand(input: Record<string, unknown>): string | undefined {
  return [input.CommandLine, input.command, input.commandLine, input.command_line]
    .map(recordString).find(value => value.trim())
}

function joinedStringList(value: unknown): string {
  if (!Array.isArray(value)) return ''
  return value
    .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
    .map(item => item.trim())
    .join(' · ')
}

export function toolDisplayArguments(toolCall: ToolCallRecord): Record<string, unknown> | null {
  const parsed = parsedToolArguments(toolCall)
  if (toolCall.sensitive) return parsed
  const frame = acpToolFrame(toolCall, parsed)
  if (!frame) {
    if (toolCall.source === 'external_cli') {
      const codexAction = codexSingleCommandAction(parsed)
      if (codexAction && parsed) {
        const args: Record<string, unknown> = { ...parsed }
        if (codexAction.path) args.path = codexAction.path
        if (codexAction.query) args.query = codexAction.query
        return args
      }
    }
    return parsed
  }
  // Imported ACP history stores the provider arguments directly. Live calls and saved
  // Kivio turns carry them inside the event, including its file locations.
  const standaloneArgs = parsed?.sessionUpdate === 'tool_call' || parsed?.sessionUpdate === 'tool_call_update' ? null : parsed
  const input = recordObject(frame.rawInput) ?? recordObject(frame.args) ?? standaloneArgs
  const location = Array.isArray(frame.locations)
    ? frame.locations.map(recordObject).find(item => recordString(item?.path).trim())
    : undefined
  const rawOutputFiles = recordObject(recordObject(frame.rawOutput)?.metadata)?.files
  const outputFile = Array.isArray(rawOutputFiles)
    ? rawOutputFiles.map(recordObject).find(item => recordString(item?.relativePath || item?.filePath || item?.path).trim())
    : undefined
  const path = location?.path
    ?? input?.Path ?? input?.path
    ?? input?.filePath ?? input?.file_path
    ?? input?.target_file ?? input?.TargetFile
    ?? input?.AbsolutePath ?? input?.absolute_path
    ?? input?.DirectoryPath ?? input?.directory_path
    ?? input?.dir_path ?? input?.directory
    ?? input?.SearchPath ?? input?.SearchDirectory
    ?? outputFile?.relativePath ?? outputFile?.filePath ?? outputFile?.path
  const args: Record<string, unknown> = input ? { ...input } : {}
  if (input) {
    const command = acpCommand(input)
    if (command) {
      args.command = command
      for (const key of ['CommandLine', 'commandLine', 'command_line']) delete args[key]
    }
    if (input.Query && !args.query) args.query = input.Query
    if (input.search_term && !args.query) args.query = input.search_term
    if (input.SearchTerm && !args.query) args.query = input.SearchTerm
    if (!args.query && Array.isArray(input.queries)) {
      const joined = joinedStringList(input.queries)
      if (joined) args.query = joined
    }
    if (input.Pattern && !args.pattern) args.pattern = input.Pattern
    if (input.Url && !args.url) args.url = input.Url
    if (!args.url && Array.isArray(input.urls)) {
      const firstUrl = input.urls.find((item): item is string => typeof item === 'string' && item.trim().length > 0)
      if (firstUrl) args.url = firstUrl.trim()
    }
    if (input.Prompt && !args.prompt) args.prompt = input.Prompt
    if (input.revisedPrompt && !args.prompt) args.prompt = input.revisedPrompt
    if (input.CommandId && !args.commandId) args.commandId = input.CommandId
    if (input.TaskId && !args.taskId) args.taskId = input.TaskId
    if (input.Action && !args.action) args.action = input.Action
    if (input.TaskName && !args.taskName) args.taskName = input.TaskName
    if (input.NodePaths && !args.nodePaths) args.nodePaths = input.NodePaths
  }
  if (path) args.path = path
  const titleText = recordString(frame.title).trim() || toolRecordRawName(toolCall)
  const suffix = acpTitleSuffix(titleText)
  if (suffix) {
    const titleAction = acpTitleAction(titleText)
    const canonical = titleAction ? (TOOL_NAME_ALIASES[foldToolName(titleAction)] ?? titleAction) : ''
    if ((canonical === 'x_search' || canonical === 'web_search' || canonical === 'memory_search') && !args.query) {
      args.query = suffix
    } else if (canonical === 'web_fetch' && !args.url) {
      args.url = suffix
    } else if ((canonical === 'image_generation' || canonical === 'image_edit' || canonical === 'video_gen') && !args.prompt) {
      args.prompt = suffix
    } else if (canonical === 'skill' && !args.name) {
      args.name = suffix
    }
  }
  return Object.keys(args).length ? args : null
}

export function antigravitySchedule(toolCall: ToolCallRecord): { seconds?: number; prompt: string } | null {
  const name = toolRecordRawName(toolCall)
  if (toolCall.source !== 'external_cli' || (name !== 'Run schedule' && name !== 'Running schedule')) return null
  const args = parsedToolArguments(toolCall) ?? recordObject(toolCall.structured_content ?? toolCall.structuredContent)
  const input = recordObject(args?.rawInput) ?? recordObject(args?.args) ?? args
  const seconds = input?.DurationSeconds
  return {
    seconds: typeof seconds === 'number' && Number.isFinite(seconds) && seconds >= 0 ? seconds : undefined,
    prompt: toolCall.sensitive ? '' : recordString(input?.Prompt).trim(),
  }
}

/** Detect an in-flight non-daemon external CLI command or wait tool so the status line can surface what is running. */
export function externalBackgroundWaitLabel(toolCall: ToolCallRecord): { kind: 'command' | 'swarm_wait'; summary: string } | null {
  if (toolCall.source !== 'external_cli' || toolCall.sensitive) return null
  const canonical = canonicalToolName(toolCall)
  if (canonical === 'swarm_wait') {
    return { kind: 'swarm_wait', summary: '' }
  }
  const frame = acpToolFrame(toolCall)
  if (frame?.kind === 'execute') {
    const input = recordObject(frame.rawInput) ?? recordObject(frame.args)
    if (input?.IsDaemon === true) return null
    const summary = recordString(input?.toolSummary).trim()
      || recordString(input?.description).trim()
      || (input ? (acpCommand(input)?.trim() ?? '') : '')
      || recordString(frame.title).trim()
    return { kind: 'command', summary }
  }
  if (canonical === 'bash' || canonical === 'run_command' || canonical === 'shell' || canonical === 'powershell' || canonical === 'monitor' || canonical === 'sleep' || canonical === 'schedule_wakeup') {
    const args = parsedToolArguments(toolCall)
    if (args?.IsDaemon === true || args?.is_daemon === true) return null
    const sleepMs = typeof args?.durationMs === 'number'
      ? args.durationMs
      : typeof args?.duration_ms === 'number'
        ? args.duration_ms
        : typeof args?.seconds === 'number'
          ? args.seconds * 1000
          : undefined
    const sleepLabel = canonical === 'sleep' && sleepMs && sleepMs > 0
      ? `${Math.max(1, Math.round(sleepMs / 1000))}s`
      : ''
    const summary = recordString(args?.toolSummary).trim()
      || recordString(args?.description).trim()
      || recordString(args?.command).trim()
      || recordString(args?.CommandLine).trim()
      || recordString(args?.cmd).trim()
      || recordString(args?.reason).trim()
      || sleepLabel
    return summary ? { kind: 'command', summary } : null
  }
  return null
}

export interface DiffStats {
  additions: number
  removals: number
}

/** Edit/Write 类工具的 `+N -N`：优先读后端 structured_content 的真实 additions/removals；
 *  外部 CLI 的记录没有统计时，按参数新旧文本（old_string/new_string/edits[]/content）的
 *  行数估算。非文件写入工具、未完成的调用返回 null。
 *  ponytail: replace_all 的多处命中会被低估成一处，参数即所见，够用。 */
const diffStatsCache = new WeakMap<ToolCallRecord, { status: unknown; args: unknown; structured: unknown; stats: DiffStats | null }>()

export function toolCallDiffStats(toolCall: ToolCallRecord): DiffStats | null {
  const rawArgs = toolCall.arguments ?? toolCall.args ?? toolCall.input
  const rawStructured = toolCall.structured_content ?? toolCall.structuredContent
  const cached = diffStatsCache.get(toolCall)
  if (cached && cached.status === toolCall.status && cached.args === rawArgs && cached.structured === rawStructured) {
    return cached.stats
  }
  const stats = computeToolCallDiffStats(toolCall)
  diffStatsCache.set(toolCall, { status: toolCall.status, args: rawArgs, structured: rawStructured, stats })
  return stats
}

function countUnifiedDiffStats(diff: string): DiffStats | null {
  if (!diff.trim()) return null
  let additions = 0
  let removals = 0
  for (const line of diff.split('\n')) {
    if (line.startsWith('+++') || line.startsWith('---')) continue
    if (line.startsWith('+')) additions += 1
    else if (line.startsWith('-')) removals += 1
  }
  return additions || removals ? { additions, removals } : null
}

function computeToolCallDiffStats(toolCall: ToolCallRecord): DiffStats | null {
  if (!isFileWriteToolName(toolCall) || isOnDemandToolUriCall(toolCall)) return null
  if (normalizeToolCallStatus(toolCall.status) !== 'completed') return null

  const lines = (text: string) => (text ? text.split('\n').length : 0)
  const structured = recordObject(toolCall.structured_content ?? toolCall.structuredContent)
  if (structured && !recordObject(structured.toolDraft)) {
    const rawOutput = recordObject(structured.rawOutput)
    const rawMeta = recordObject(rawOutput?.metadata)
    const files = Array.isArray(structured.files)
      ? structured.files.map(recordObject)
      : Array.isArray(rawMeta?.files)
        ? rawMeta.files.map(recordObject)
        : []
    if (typeof structured.additions === 'number' || typeof structured.removals === 'number' || files.length) {
      let additions = typeof structured.additions === 'number' ? structured.additions : 0
      let removals = typeof structured.removals === 'number' ? structured.removals : 0
      if (!additions && !removals) {
        for (const file of files) {
          additions += typeof file?.additions === 'number' ? file.additions : 0
          removals += typeof file?.removals === 'number' ? file.removals : 0
        }
      }
      if (additions || removals) return { additions, removals }
    }
    const unified = recordString(structured.diff)
      || recordString(structured.patch)
      || recordString(rawMeta?.diff)
      || recordString(rawMeta?.patch)
    const unifiedStats = countUnifiedDiffStats(unified)
    if (unifiedStats) return unifiedStats

    const diffBlocks = Array.isArray(structured.diffBlocks)
      ? structured.diffBlocks
      : Array.isArray(structured.content)
        ? structured.content
        : null
    if (diffBlocks) {
      let additions = 0
      let removals = 0
      for (const item of diffBlocks) {
        const block = recordObject(item)
        if (!block || (block.type && block.type !== 'diff')) continue
        const patchStats = countUnifiedDiffStats(recordString(block.patch) || recordString(block.diff))
        if (patchStats) {
          additions += patchStats.additions
          removals += patchStats.removals
        } else {
          additions += lines(recordString(block.newText) || recordString(block.new_text))
          removals += lines(recordString(block.oldText) || recordString(block.old_text))
        }
      }
      if (additions || removals) return { additions, removals }
    }
  }

  const args = parsedToolArguments(toolCall)
  let additions = 0
  let removals = 0
  const edits = Array.isArray(args?.edits) ? args.edits : null
  const chunks = Array.isArray(args?.ReplacementChunks) ? args.ReplacementChunks : null
  if (edits) {
    for (const edit of edits) {
      const pair = recordObject(edit)
      additions += lines(
        recordString(pair?.new_string)
        || recordString(pair?.newString)
        || recordString(pair?.newText)
        || recordString(pair?.new_text),
      )
      removals += lines(
        recordString(pair?.old_string)
        || recordString(pair?.oldString)
        || recordString(pair?.oldText)
        || recordString(pair?.old_text),
      )
    }
  } else if (chunks) {
    for (const chunk of chunks) {
      const pair = recordObject(chunk)
      additions += lines(recordString(pair?.ReplacementContent))
      removals += lines(recordString(pair?.TargetContent))
    }
  } else if (
    recordString(args?.old_string)
    || recordString(args?.new_string)
    || recordString(args?.oldString)
    || recordString(args?.newString)
    || recordString(args?.oldText)
    || recordString(args?.newText)
    || recordString(args?.old_str)
    || recordString(args?.new_str)
    || recordString(args?.TargetContent)
    || recordString(args?.ReplacementContent)
  ) {
    additions = lines(
      recordString(args?.new_string)
      || recordString(args?.newString)
      || recordString(args?.newText)
      || recordString(args?.new_str)
      || recordString(args?.ReplacementContent),
    )
    removals = lines(
      recordString(args?.old_string)
      || recordString(args?.oldString)
      || recordString(args?.oldText)
      || recordString(args?.old_str)
      || recordString(args?.TargetContent),
    )
  } else {
    additions = lines(
      recordString(args?.content)
      || recordString(args?.text)
      || recordString(args?.CodeContent)
      || recordString(args?.new_source),
    )
  }
  return additions || removals ? { additions, removals } : null
}

/**
 * 用户在生成中「立刻引导」插进来的那句话（后端合成的 display-only 记录，见
 * `chat/agent/steering.rs`）。渲染成一条用户小气泡而不是工具卡。
 *
 * 三条判据全要 —— 这张卡呈现的是「用户说过的话」，冒充它比冒充一张搜索卡严重：
 * 只有 native 通道、保留工具名、structured type 三者同时对上才认。
 */
export function isUserSteerToolCall(toolCall: ToolCallRecord): boolean {
  if (toolCall.source !== 'native') return false
  if (toolRecordRawName(toolCall) !== 'user_steer') return false
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object') return false
  return (structured as { type?: unknown }).type === 'user_steer'
}

/** 插话卡里那句话（空串 = 不是插话卡 / 载荷缺字段）。 */
export function userSteerText(toolCall: ToolCallRecord): string {
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object') return ''
  const text = (structured as { text?: unknown }).text
  return typeof text === 'string' ? text : ''
}

export function isUserFollowUpToolCall(toolCall: ToolCallRecord): boolean {
  if (toolCall.source !== 'native') return false
  if (toolRecordRawName(toolCall) !== 'user_follow_up') return false
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object') return false
  return (structured as { type?: unknown }).type === 'user_follow_up'
}

export function userFollowUpText(toolCall: ToolCallRecord): string {
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object') return ''
  const text = (structured as { text?: unknown }).text
  return typeof text === 'string' ? text : ''
}

function structuredStringField(
  toolCall: ToolCallRecord,
  snake: string,
  camel: string,
): string | null {
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object') return null
  const value = (structured as Record<string, unknown>)[snake]
    ?? (structured as Record<string, unknown>)[camel]
  return typeof value === 'string' ? value : null
}

/** 插话卡上的前端队列 id。蛇/驼峰都认，协议层 Value 原样穿过。 */
export function userSteerId(toolCall: ToolCallRecord): string | null {
  if (!isUserSteerToolCall(toolCall)) return null
  return structuredStringField(toolCall, 'steer_id', 'steerId')
}

export function userFollowUpId(toolCall: ToolCallRecord): string | null {
  if (!isUserFollowUpToolCall(toolCall)) return null
  return structuredStringField(toolCall, 'follow_up_id', 'followUpId')
}

/** 外部 CLI 的子代理工具调用：claude 新版报 `Agent`、旧版报 `Task`；dsh 报
 *  `subagent` / `subagent_fork` / `workflow` / `ralph`（source 恒为 `external_cli`）。
 *  精确匹配整名，MCP/native 不受影响。 */
export function isExternalSubagentToolCall(toolCall: ToolCallRecord): boolean {
  if (toolCall.source !== 'external_cli') return false
  const name = foldedToolName(toolCall)
  return name === 'agent'
    || name === 'task'
    || name === 'subagent'
    || name === 'subagentfork'
    || name === 'workflow'
    || name === 'ralph'
}

export type LifecycleSubagentProvider = 'codex' | 'claude' | 'grok' | 'opencode' | 'gemini' | 'kimi' | 'pi' | 'hermes' | 'dsh' | 'antigravity' | 'external'

export function externalSubagentInput(toolCall: ToolCallRecord): Record<string, unknown> {
  return { ...recordObject(toolCall.structured_content ?? toolCall.structuredContent), ...parsedToolArguments(toolCall) }
}

export function isExternalChildToolCall(toolCall: ToolCallRecord): boolean {
  return toolCall.source === 'external_cli'
    && Object.hasOwn(recordObject(externalSubagentInput(toolCall)._meta) ?? {}, 'opencode/child-session')
}

export function geminiSubagentTitle(title: string) {
  return /^Running subagent ['"]([^'"]+)['"](?: with inputs: ([\s\S]+))?$/.exec(title)
}

export function lifecycleSubagentProvider(toolCall: ToolCallRecord, externalAgentId?: string): LifecycleSubagentProvider | null {
  if (toolCall.source !== 'external_cli' || isExternalChildToolCall(toolCall)) return null
  const name = foldedToolName(toolCall)
  const args = externalSubagentInput(toolCall)
  if (name === 'subagent' && args.provider === 'codex') return 'codex'
  if (name === 'subagent' && args.provider === 'grok') return 'grok'
  if (args.sessionUpdate === 'tool_call' || args.sessionUpdate === 'tool_call_update') {
    const meta = recordObject(args._meta)
    const grok = recordObject(meta?.['x.ai/tool'])
    if (grok?.namespace === 'grok_build' && grok.kind === 'task' && grok.name === 'spawn_subagent') return 'grok'
    if (meta?.is_mcp_tool_call === true || recordObject(meta?.['gemini-cli'])?.mcp) return null
    const title = recordString(args.title) || toolRecordRawName(toolCall)
    const tool = foldToolName(recordString(args.name) || recordString(args.toolName) || name)
    const rawInput = recordObject(args.rawInput) ?? args
    if (externalAgentId === 'gemini') return args.kind === 'think' && geminiSubagentTitle(title) ? 'gemini' : null
    if (!externalAgentId && args.kind === 'think' && geminiSubagentTitle(title)) return 'gemini'
    if (externalAgentId === 'kimi') {
      const kimiLaunchTitle = /^Launching (?:background )?(?:agent swarm|\S+ agent)(?::|$)/i.test(title)
      const agent = typeof rawInput?.prompt === 'string'
        && (typeof rawInput.description === 'string'
          || typeof rawInput.subagent_type === 'string'
          || typeof rawInput.resume === 'string'
          || typeof rawInput.run_in_background === 'boolean')
      const resumeIds = rawInput?.resume_agent_ids
      const swarm = typeof rawInput?.prompt_template === 'string'
        && (Array.isArray(rawInput.items) || (resumeIds != null && typeof resumeIds === 'object'))
      return (!args.kind || args.kind === 'other') && (tool === 'agent' || tool === 'agentswarm' || kimiLaunchTitle || agent || swarm)
        ? 'kimi' : null
    }
    if (externalAgentId === 'hermes') {
      const action = recordString(rawInput?.action)
      const hermesDelegate = tool === 'delegatetask' || /^delegate_task(?:$|:\s)/i.test(title)
      return hermesDelegate
        && !['list', 'steer', 'stop'].includes(action)
        && !/^delegate_task:\s*(?:list|(?:steer|stop)\s+\S+)(?:\s+…)?$/i.test(title) ? 'hermes' : null
    }
    const antigravitySubagent = (!args.kind || args.kind === 'other')
      && (tool === 'invokesubagent' || tool === 'startsubagent'
        || /^(?:Running|Run) (?:start|invoke)_subagent\??$/.test(title))
    if (externalAgentId === 'antigravity') {
      const action = recordString(rawInput?.action ?? args.action)
      return antigravitySubagent || ((!args.kind || args.kind === 'other') && tool === 'swarm' && action === 'add')
        ? 'antigravity' : null
    }
    if (!externalAgentId && antigravitySubagent) return 'antigravity'
    if (externalAgentId === 'opencode') {
      const opencodeTaskInput = typeof rawInput?.prompt === 'string'
        && (typeof rawInput.subagent_type === 'string' || typeof rawInput.agent === 'string')
      const subagentKind = !args.kind || args.kind === 'think' || args.kind === 'other'
      return subagentKind && (tool === 'subagent' || tool === 'task' || opencodeTaskInput) ? 'opencode' : null
    }
    if (args.kind === 'think' && tool === 'subagent') return 'opencode'
    if (args.kind && args.kind !== 'think') return null
  }
  if (externalAgentId === 'pi') return name === 'subagent' || args.type === 'subagent' ? 'pi' : null
  if (externalAgentId === 'dsh' && (isExternalSubagentToolCall(toolCall) || args.type === 'subagent' || recordObject(args.subagentProgress))) return 'dsh'
  if ((name === 'agent' || name === 'task')
    && typeof args.description === 'string' && typeof args.prompt === 'string') return 'claude'
  // `SendMessage` 继续已有子代理：后端在任务开工时记下 `resumedSubagent`；其他 SendMessage 仍是普通工具。
  if (name === 'sendmessage' && resumedSubagentName(toolCall) !== null) return 'claude'
  return isExternalSubagentToolCall(toolCall) || args.type === 'subagent' || recordObject(args.subagentProgress)
    ? 'external' : null
}

/** `SendMessage` 卡继续的那个子代理的名字；不是继续子代理时为 `null`。 */
export function resumedSubagentName(toolCall: ToolCallRecord): string | null {
  const structured = recordObject(toolCall.structured_content ?? toolCall.structuredContent)
  const resumed = recordObject(structured?.resumedSubagent)
  if (!resumed || !recordString(resumed.taskId)) return null
  return recordString(resumed.name)
}

export function isNativeTaskToolCall(toolCall: ToolCallRecord): boolean {
  return toolCall.source === 'native' && canonicalToolName(toolCall) === 'task'
}

export function isNativeWaitToolCall(toolCall: ToolCallRecord): boolean {
  return toolCall.source === 'native' && canonicalToolName(toolCall) === 'wait'
}

export function isNativeIrcToolCall(toolCall: ToolCallRecord): boolean {
  if (toolCall.source !== 'native' || !['write', 'native__write'].includes(toolRecordRawName(toolCall))) return false
  return recordString(parsedToolArguments(toolCall)?.path).startsWith('agent://')
}

const IMAGE_READ_EXT = /\.(png|jpe?g|gif|webp|bmp|tiff?|heic|heif)$/i

function isOnDemandToolPath(value: unknown): boolean {
  return typeof value === 'string' && value.trim().startsWith('tool://')
}

function isOnDemandToolUriCall(toolCall: ToolCallRecord): boolean {
  const input = toolDisplayArguments(toolCall)
  const args = recordObject(input?.rawInput) ?? input
  return isOnDemandToolPath(args?.path ?? args?.file_path ?? args?.filePath)
}

function stripLeadingAtPath(raw: string): string {
  const trimmed = raw.trim()
  return trimmed.startsWith('@') && /[\\/]/.test(trimmed.slice(1)) ? trimmed.slice(1) : trimmed
}

function toolCallPathList(toolCall: ToolCallRecord): string[] {
  const input = toolDisplayArguments(toolCall)
  const args = recordObject(input?.rawInput) ?? input
  const paths: string[] = []
  const extra = args?.paths
  if (Array.isArray(extra)) {
    for (const item of extra) {
      if (typeof item === 'string' && item.trim() && !isOnDemandToolPath(item)) {
        paths.push(stripLeadingAtPath(item))
      }
    }
  }
  const path = args?.path ?? args?.file_path ?? args?.filePath
  if (typeof path === 'string' && path.trim() && !isOnDemandToolPath(path)) {
    const clean = stripLeadingAtPath(path)
    if (!paths.includes(clean)) paths.unshift(clean)
  }
  return paths
}

function pathBasename(path: string): string {
  const slash = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'))
  return slash >= 0 ? path.slice(slash + 1) : path
}

/** `read` 正在看图片：结果带 image_read / 图片 artifact，或参数路径是图片。 */
export function isImageReadToolCall(toolCall: ToolCallRecord): boolean {
  const status = normalizeToolCallStatus(toolCall.status)
  if (status === 'error' || status === 'cancelled' || status === 'skipped') return false
  const folded = foldToolName(canonicalToolName(toolCall))
  if (folded !== 'read' && folded !== 'readfile') return false
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (structured && typeof structured === 'object' && (structured as { type?: unknown }).type === 'image_read') {
    return true
  }
  if ((toolCall.artifacts ?? []).some(isImageArtifact)) return true
  return toolCallPathList(toolCall).some((path) => IMAGE_READ_EXT.test(path))
}

export type ImageReadItem = {
  id?: string
  path: string
  name: string
  dataUrl: string
}

export function imageReadItems(toolCall: ToolCallRecord): ImageReadItem[] {
  const fromArtifacts = (toolCall.artifacts ?? []).filter(isImageArtifact).map((artifact) => {
    const path = artifact.path ?? artifact.filePath ?? artifact.localPath ?? ''
    return {
      id: artifact.id ?? undefined,
      path,
      name: artifact.name || pathBasename(path) || 'image',
      dataUrl: artifact.dataUrl ?? artifact.data_url ?? '',
    }
  })
  if (fromArtifacts.length > 0) return fromArtifacts
  return toolCallPathList(toolCall)
    .filter((path) => IMAGE_READ_EXT.test(path))
    .map((path) => ({ path, name: pathBasename(path) || 'image', dataUrl: '' }))
}

export function imageReadCount(toolCall: ToolCallRecord): number {
  const items = imageReadItems(toolCall)
  if (items.length > 0) return items.length
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (structured && typeof structured === 'object') {
    const count = (structured as { count?: unknown }).count
    if (typeof count === 'number' && count > 0) return count
  }
  return 1
}

export type ToolDisplayCluster =
  | { type: 'imageRead'; toolCalls: ToolCallRecord[] }
  | { type: 'tool'; toolCall: ToolCallRecord }

/** 连续的读图调用收成一组，好画成一行缩略图。 */
export function clusterToolCallsForDisplay(toolCalls: ToolCallRecord[]): ToolDisplayCluster[] {
  const items: ToolDisplayCluster[] = []
  let cluster: ToolCallRecord[] | null = null
  const flush = () => {
    if (cluster?.length) items.push({ type: 'imageRead', toolCalls: cluster })
    cluster = null
  }
  for (const toolCall of toolCalls) {
    if (isImageReadToolCall(toolCall)) {
      if (!cluster) cluster = []
      cluster.push(toolCall)
      continue
    }
    flush()
    items.push({ type: 'tool', toolCall })
  }
  flush()
  return items
}

/** tool record 的唯一 id（兼容多种字段命名）。 */
export function toolRecordId(toolCall: ToolCallRecord): string {
  return toolCall.id || toolCall.toolCallId || toolCall.call_id || toolCall.callId || ''
}

export function segmentStepNumber(segment: ChatMessageSegment): number | null | undefined {
  return segment.step_number ?? segment.stepNumber
}

function segmentDisplayRank(segment: ChatMessageSegment): number {
  if (segment.kind === 'reasoning') return 0
  if (segment.kind === 'text') return 1
  return 2
}

function segmentStepPhaseKey(phase: ChatMessageSegment['phase']): string {
  return phase === 'plain' || phase === 'synthesis' || phase === 'answer' || phase === 'partial_answer'
    ? 'answer'
    : phase
}

export function compareTimelineSegments(
  a: ChatMessageSegment,
  b: ChatMessageSegment,
): number {
  const aStepNumber = segmentStepNumber(a)
  const bStepNumber = segmentStepNumber(b)
  const sameModelStep =
    aStepNumber != null &&
    aStepNumber === bStepNumber &&
    (a.round ?? null) === (b.round ?? null) &&
    segmentStepPhaseKey(a.phase) === segmentStepPhaseKey(b.phase)
  if (sameModelStep) {
    const rankDelta = segmentDisplayRank(a) - segmentDisplayRank(b)
    if (rankDelta !== 0) return rankDelta
  }
  return a.order - b.order
}

type SubagentSegment = ChatMessageSegment & { kind: Exclude<ChatMessageSegment['kind'], string> }
const SUBAGENT_TIMELINE_TAIL_ORDER = 0xffff_ffff
const timelineMarkdownParser = unified().use(remarkParse)

export function isSubagentTimelineSegment(segment: ChatMessageSegment): segment is SubagentSegment {
  return segment.kind !== null && typeof segment.kind === 'object' && 'subagent' in segment.kind
}

export function positionSubagentTimeline(segments: ChatMessageSegment[]): ChatMessageSegment[] {
  const events = segments.filter(isSubagentTimelineSegment).sort((left, right) => {
    const tailOrder = Number(left.kind.subagent.afterOrder === SUBAGENT_TIMELINE_TAIL_ORDER)
      - Number(right.kind.subagent.afterOrder === SUBAGENT_TIMELINE_TAIL_ORDER)
    return tailOrder || left.order - right.order
  })
  if (events.length === 0) return segments

  const content = segments.filter(segment => !isSubagentTimelineSegment(segment))
  const indexById = new Map(content.map((segment, index) => [segment.id, index]))
  const eventsByAnchor = new Map<number, SubagentSegment[]>()
  for (const event of events) {
    const { afterSegmentId, afterOrder } = event.kind.subagent
    let index = afterSegmentId === null ? undefined : indexById.get(afterSegmentId)
    if (index === undefined) {
      index = afterOrder === null ? -1 : content.length - 1
      if (afterOrder !== null && afterOrder !== SUBAGENT_TIMELINE_TAIL_ORDER) {
        while (index >= 0 && content[index].order > afterOrder) index -= 1
      }
    }
    const anchored = eventsByAnchor.get(index)
    if (anchored) anchored.push(event)
    else eventsByAnchor.set(index, [event])
  }

  const result: ChatMessageSegment[] = [...(eventsByAnchor.get(-1) ?? [])]
  content.forEach((segment, index) => {
    const anchored = eventsByAnchor.get(index)
    const text = segment.text ?? ''
    if (!anchored || segment.kind !== 'text' || !text) {
      result.push(segment, ...(anchored ?? []))
      return
    }

    const chars = Array.from(text)
    const rich = /[\r\n`*_~[\]<>\\|$#@]|^\s*(?:[+-]\s|\d+[.)]\s)|https?:\/\/|www\./i.test(text)
    const blocks = rich && anchored.some(event => {
      const count = event.kind.subagent.textChars
      return count !== null && count < chars.length
    })
      ? timelineMarkdownParser.parse(text).children
      : []
    const hasDefinitions = blocks.some(block => block.type === 'definition')
    let offset = 0
    let partId = segment.id
    for (const event of anchored) {
      const marker = event.kind.subagent
      let end = text.length
      if (!hasDefinitions && marker.afterSegmentId === segment.id && marker.textChars !== null) {
        end = Math.max(offset, chars.slice(0, marker.textChars).join('').length)
        for (const block of blocks) {
          const start = block.position?.start.offset
          const blockEnd = block.position?.end.offset
          if (start != null && blockEnd != null && start < end && end < blockEnd) {
            end = blockEnd
            break
          }
        }
      }
      if (end > offset) result.push({
        ...segment, id: partId, text: text.slice(offset, end),
      })
      result.push(event)
      offset = end
      partId = `${segment.id}-after-${event.id}`
    }
    if (offset < text.length) result.push({ ...segment, id: partId, text: text.slice(offset) })
  })
  return result
}

/** 渲染前的「有内容」判定：reasoning/text 段空白则不渲染，也不应单独成组/打断分组。
 *  tool 段始终保留（其记录可能缺失，交由 UI 兜底）。 */
function segmentHasContent(segment: ChatMessageSegment): boolean {
  if (segment.kind === 'tool' || isSubagentTimelineSegment(segment)) return true
  return Boolean((segment.text ?? '').trim())
}

export type TimelineGroupItem =
  | { type: 'text'; segment: ChatMessageSegment }
  | { type: 'presentation'; segment: ChatMessageSegment }
  | { type: 'group'; segments: ChatMessageSegment[] }

/** 过程按交付位置分段展示，各段共享同一个 Work 开关。
 * 过程段在中断后仍属于过程；保留末尾答复和无法判定为过程的部分正文。
 * 这里只改变展示，不改存储正文、复制或模型回放。
 */
export function groupTimelineSegments(
  orderedSegments: ChatMessageSegment[],
  state: 'running' | 'completed' | 'stopped' = 'completed',
  toolRole?: (segment: ChatMessageSegment, afterReply: boolean) => 'presentation' | 'external_cli' | undefined,
): TimelineGroupItem[] {
  const lastTextIndex = orderedSegments.reduce((last, segment, index) =>
    segment.kind === 'text' && segmentHasContent(segment) ? index : last, -1)
  const presentations = new Set<ChatMessageSegment>()
  let lastCliToolIndex = -1
  let lastProcessIndex = -1
  let lastAnswerIndex = -1
  orderedSegments.forEach((segment, index) => {
    if (isSubagentTimelineSegment(segment)) return
    if (segment.kind === 'tool') {
      const afterReply = lastTextIndex >= 0 && index > lastTextIndex
        && (state !== 'running' || orderedSegments[lastTextIndex].phase === 'answer')
      const role = toolRole?.(segment, afterReply)
      if (role === 'presentation') {
        presentations.add(segment)
        return
      }
      if (role === 'external_cli') lastCliToolIndex = index
    }
    if (segment.kind === 'text' && segmentHasContent(segment)
      && (segment.phase === 'answer' || (segment.phase === 'partial_answer' && index === lastTextIndex))) {
      lastAnswerIndex = index
    }
    if (segmentHasContent(segment) && (segment.kind !== 'text'
      || segment.phase === 'tool_loop' || segment.phase === 'auxiliary')) {
      lastProcessIndex = index
    }
  })
  const hasFinalAnswer = orderedSegments.some((segment, index) =>
    segment.kind === 'text' && segmentHasContent(segment)
    && !/^seg_\d+_cancelled_synthesis$/.test(segment.id)
    && (index === lastAnswerIndex || (index > lastProcessIndex
      && (segment.phase === 'plain' || segment.phase === 'synthesis'))))
  const hasCancellationNotice = orderedSegments.some(segment =>
    segment.kind === 'text' && segmentHasContent(segment)
    && /^seg_\d+_cancelled_synthesis$/.test(segment.id))
  // Unphased CLI replies use Plain/Synthesis for both progress and answers.
  // Keep the trailing reply intact, and keep partial output if the turn stopped.
  const foldBefore = lastAnswerIndex < 0 && state === 'completed' && hasFinalAnswer && !hasCancellationNotice
    ? lastCliToolIndex
    : lastAnswerIndex
  let process: ChatMessageSegment[] = []
  const body: TimelineGroupItem[] = []
  const flushProcess = () => {
    if (!process.length) return
    body.push({ type: 'group', segments: process })
    process = []
  }
  orderedSegments.forEach((segment, index) => {
    if (!segmentHasContent(segment)) return
    if (presentations.has(segment)) {
      flushProcess()
      body.push({ type: 'presentation', segment })
      return
    }
    const foldText = state !== 'running'
      && ((index < foldBefore && segment.phase !== 'answer'
        && (state !== 'stopped' || segment.phase !== 'partial_answer'))
        || (state === 'completed' && segment.phase === 'partial_answer' && index < lastTextIndex)
        || ((segment.phase === 'tool_loop' || segment.phase === 'auxiliary')
          && (state === 'stopped' || hasCancellationNotice || hasFinalAnswer)))
    if (segment.kind === 'text' && !foldText) {
      flushProcess()
      body.push({ type: 'text', segment })
    } else {
      process.push(segment)
    }
  })
  flushProcess()
  return body
}

function matchedGroupTools(
  segments: ChatMessageSegment[],
  toolCalls: ToolCallRecord[],
  toolCallById?: ReadonlyMap<string, ToolCallRecord>,
): ToolCallRecord[] {
  const matched: ToolCallRecord[] = []
  for (const segment of segments) {
    if (segment.kind !== 'tool') continue
    const id = segmentToolCallId(segment)
    const record = toolCallById
      ? toolCallById.get(id)
      : toolCalls.find((tool) => toolRecordId(tool) === id)
    if (record) matched.push(record)
  }
  return matched
}

/**
 * 工作耗时文案。英文单位保持 `1h 30s` 这种紧凑写法；中文按「1 小时 30 秒」逐级出单位。
 * 默认 `en`：真正的界面文案由组件把自己的界面语言传进来（LangContext 默认 zh 只影响文案，不该悄悄换单位）。
 */
export function formatWorkDuration(ms: number, lang: Lang = 'en'): string {
  if (lang === 'zh') {
    if (ms < 1000) return `${Math.max(1, Math.round(ms))} 毫秒`
    if (ms < 10_000) return `${Math.round(ms / 100) / 10} 秒`
    const totalSeconds = Math.round(ms / 1000)
    if (totalSeconds < 60) return `${totalSeconds} 秒`
    const hours = Math.floor(totalSeconds / 3600)
    const minutes = Math.floor(totalSeconds / 60) % 60
    const seconds = totalSeconds % 60
    const parts = []
    if (hours > 0) parts.push(`${hours} 小时`)
    if (minutes > 0) parts.push(`${minutes} 分`)
    if (seconds > 0 || minutes > 0) parts.push(`${seconds} 秒`)
    return parts.join(' ')
  }
  if (ms < 1000) return `${Math.max(1, Math.round(ms))}ms`
  if (ms < 10_000) return `${Math.round(ms / 100) / 10}s`
  const totalSeconds = Math.round(ms / 1000)
  if (totalSeconds < 60) return `${totalSeconds}s`
  const hours = Math.floor(totalSeconds / 3600)
  const minutes = Math.floor(totalSeconds / 60) % 60
  const seconds = totalSeconds % 60
  const parts = []
  if (hours > 0) parts.push(`${hours}h`)
  if (minutes > 0) parts.push(`${minutes}m`)
  if (seconds > 0 || minutes > 0) parts.push(`${seconds}s`)
  return parts.join(' ')
}

export type ToolGroupCategory =
  | 'read'
  | 'codeSearch'
  | 'globFiles'
  | 'fileWrite'
  | 'runCommand'
  | 'webFetch'
  | 'webSearch'
  | 'xSearch'
  | 'knowledge'
  | 'listDir'
  | 'fileOps'
  | 'todo'
  | 'schedule'
  | 'automation'
  | 'advisor'
  | 'config'
  | 'memory'
  | 'subAgent'
  | 'skill'
  | 'image'
  | 'notion'
  | 'mcp'
  | 'other'

/** 分组头图标用的代表类别：工具类别全集 + 纯思考组的 `'reasoning'`。 */
export type ToolGroupIcon = ToolGroupCategory | 'reasoning'

const KIVIO_SUBAGENT_ORCHESTRATION_TOOLS = new Set([
  'orchestrator_capabilities',
  'delegate_task',
  'create_threads',
  'task_status',
  'task_cancel',
  'kivio_thread_list',
  'kivio_thread_read',
  'kivio_thread_wait',
  'kivio_thread_launch',
  'kivio_thread_send',
  'kivio_thread_interrupt',
  'kivio_submit_output',
])

const toolCategoryCache = new WeakMap<ToolCallRecord, {
  rawName: string
  source: unknown
  serverId: unknown
  serverName: unknown
  rawArgs: unknown
  rawStructured: unknown
  category: ToolGroupCategory
}>()

function categorizeTool(toolCall: ToolCallRecord): ToolGroupCategory {
  const rawName = toolRecordRawName(toolCall)
  const serverId = toolCall.server_id ?? toolCall.serverId
  const serverName = toolCall.server_name ?? toolCall.serverName
  const rawArgs = toolCall.arguments ?? toolCall.args ?? toolCall.input
  const rawStructured = toolCall.structured_content ?? toolCall.structuredContent
  const cached = toolCategoryCache.get(toolCall)
  if (
    cached
    && cached.rawName === rawName
    && cached.source === toolCall.source
    && cached.serverId === serverId
    && cached.serverName === serverName
    && cached.rawArgs === rawArgs
    && cached.rawStructured === rawStructured
  ) {
    return cached.category
  }
  const category = computeToolCategory(toolCall)
  toolCategoryCache.set(toolCall, {
    rawName,
    source: toolCall.source,
    serverId,
    serverName,
    rawArgs,
    rawStructured,
    category,
  })
  return category
}

function computeToolCategory(toolCall: ToolCallRecord): ToolGroupCategory {
  const kivioName = kivioMcpInvocation(toolCall)?.name
  if (kivioName && KIVIO_SUBAGENT_ORCHESTRATION_TOOLS.has(kivioName)) {
    return 'subAgent'
  }
  const mcp = parseMcpToolCall(toolCall)
  if (mcp) {
    if (mcp.serverKey.includes('notion') || mcp.serverDisplayName.toLowerCase().includes('notion')) {
      return 'notion'
    }
    return 'mcp'
  }
  const raw = canonicalToolName(toolCall)
  if (isNativeTaskToolCall(toolCall) || (toolCall.source === 'external_cli' && (raw === 'agent' || raw === 'task' || raw === 'invoke_subagent' || raw === 'start_subagent' || raw === 'define_subagent' || raw === 'manage_subagents' || raw === 'send_message' || raw === 'swarm' || raw === 'list_subagent_models'))) {
    return 'subAgent'
  }
  switch (raw) {
    case 'read':
    case 'read_file':
      if (isOnDemandToolUriCall(toolCall)) return 'other'
      return 'read'
    case 'view_file_outline':
    case 'view_code_item':
      return 'read'
    case 'grep':
    case 'search_files':
    case 'code_search':
    case 'lsp':
      return 'codeSearch'
    case 'find':
    case 'glob':
    case 'glob_files':
      return 'globFiles'
    case 'write':
    case 'write_file':
      if (isOnDemandToolUriCall(toolCall)) return 'other'
      return 'fileWrite'
    case 'edit':
    case 'edit_file':
      return 'fileWrite'
    case 'bash':
    case 'run_command':
    case 'bash_output':
    case 'kill_background':
    case 'eval':
    case 'write_stdin':
    case 'command_status':
    case 'send_command_input':
    case 'manage_task':
    case 'task_output':
    case 'kill_task':
    case 'monitor':
      return 'runCommand'
    case 'web_fetch':
    case 'web_find_in_page':
    case 'browser_subagent':
      return 'webFetch'
    case 'web_search':
    case 'search_web':
    case 'google_web_search':
      return 'webSearch'
    case 'x_search':
      return 'xSearch'
    case 'knowledge_search':
      return 'knowledge'
    case 'ls':
    case 'list_dir':
      return 'listDir'
    case 'move':
    case 'copy':
    case 'delete':
    case 'create_dir':
    case 'stat':
    case 'stat_path':
      return 'fileOps'
    case 'todo_write':
    case 'todo_read':
    case 'todo_update':
    case 'taskcreate':
    case 'taskupdate':
    case 'tasklist':
    case 'task_get':
    case 'enter_plan_mode':
    case 'exit_plan_mode':
    case 'save_plan':
    case 'create_goal':
    case 'get_goal':
    case 'update_goal':
    case 'initialize_goal_criteria':
    case 'report_goal_progress':
    case 'goal_complete':
    case 'goal_blocked':
    case 'goal_wait':
    case 'update_focus':
    case 'update_topic':
      return 'todo'
    case 'automation':
    case 'automation_run':
    case 'automation_list':
    case 'automation_get':
    case 'automation_upsert':
    case 'automation_set_enabled':
    case 'automation_runs':
    case 'automation_delete':
    case 'run_workflow':
      return 'automation'
    case 'advisor':
      return 'advisor'
    case 'kivio_inspect':
    case 'kivio_configure':
    case 'save_assistant':
      return 'config'
    case 'schedule':
    case 'schedule_create':
    case 'schedule_list':
    case 'schedule_update':
    case 'schedule_delete':
    case 'schedule_view':
    case 'cron_create':
    case 'cron_delete':
    case 'cron_list':
    case 'schedule_wakeup':
    case 'sleep':
    case 'clock':
    case 'wait_tasks':
      return 'schedule'
    case 'memory':
    case 'memory_read':
    case 'memory_search':
    case 'memory_modify':
    case 'session_search':
      return 'memory'
    case 'skill':
    case 'skill_activate':
    case 'skill_view':
    case 'skill_manage':
    case 'skills_list':
      return 'skill'
    case 'mixer_vision':
    case 'mixer_video_analysis':
    case 'mixer_generate_image':
    case 'image_generation':
    case 'image_edit':
    case 'video_gen':
    case 'image_view':
      return 'image'
    default:
      break
  }
  const server = (toolCall.server_name || toolCall.serverName || toolCall.server_id || toolCall.serverId || '')
    .toLowerCase()
  if (server.includes('notion') || raw.toLowerCase().startsWith('notion')) {
    return 'notion'
  }
  const isMcp =
    toolCall.source === 'mcp' ||
    (Boolean(toolCall.server_name || toolCall.serverName) &&
      toolCall.source !== 'native' &&
      toolCall.source !== 'skill' &&
      toolCall.source !== 'mixer')
  if (isMcp) return 'mcp'
  return 'other'
}

/** 去重（保持首次出现顺序）并剔除 `'other'` 后的「有意义类别」集合，文案与图标共用同一判定。 */
function meaningfulCategories(categories: ToolGroupCategory[]): ToolGroupCategory[] {
  const seen = new Set<ToolGroupCategory>()
  const result: ToolGroupCategory[] = []
  for (const category of categories) {
    if (category === 'other' || seen.has(category)) continue
    seen.add(category)
    result.push(category)
  }
  return result
}

/**
 * 每个类别的「动作片段」（不带时态前缀、不带状态后缀）。
 * n = 该类别下的工具数；部分类别不带数量。
 * Codex 风格：动词 + 数量 + 宾语，由调用方加「已/正在」前缀。
 */
function counted(count: number, singular: string, plural = singular + 's'): string {
  return `${count} ${count === 1 ? singular : plural}`
}

function categoryFragment(category: ToolGroupCategory, count: number, fileCountKnown = true): string {
  switch (category) {
    case 'read':
      return fileCountKnown ? `Read ${counted(count, 'file')}` : counted(count, 'read')
    case 'fileWrite':
      return fileCountKnown ? `Edit ${counted(count, 'file')}` : counted(count, 'edit')
    case 'runCommand':
      return `Run ${counted(count, 'command')}`
    case 'webFetch':
      return `Read ${counted(count, 'web page')}`
    case 'listDir':
      return `Browse ${counted(count, 'directory', 'directories')}`
    case 'fileOps':
      return `Process ${counted(count, 'file')}`
    case 'codeSearch':
      return 'Search code'
    case 'webSearch':
      return 'Search the web'
    case 'xSearch':
      return 'Search X'
    case 'knowledge':
      return 'Search the knowledge base'
    case 'globFiles':
      return 'Find files'
    case 'todo':
      return 'Update the task list'
    case 'schedule':
      return 'Schedule and wait'
    case 'automation':
      return 'Run automation'
    case 'advisor':
      return 'Consult an advisor'
    case 'config':
      return 'Configure Kivio'
    case 'memory':
      return 'Search memory'
    case 'subAgent':
      return 'Delegate to subagents'
    case 'skill':
      return 'Run skills'
    case 'image':
      return 'Process images'
    case 'notion':
      return 'Search Notion'
    case 'mcp':
      return 'Call MCP tools'
    case 'other':
    default:
      return 'Tool calls'
  }
}

/** 代表类别：单一有意义类别时取该类别，混合/未知时回退 `'other'`（与文案选择保持一致）。 */
function representativeCategory(categories: ToolGroupCategory[]): ToolGroupCategory {
  const meaningful = meaningfulCategories(categories)
  return meaningful.length === 1 ? meaningful[0] : 'other'
}

export interface ToolGroupSummary {
  text: string
  status: 'running' | 'error' | 'done'
  /** 失败数：折叠摘要刻意不显示（命令失败是探索常态，展开后单行仍可见）。 */
  failedCount: number
  stoppedCount: number
  /** 折叠头图标用的代表类别。 */
  icon: ToolGroupIcon
  /** 组内涉及的「有意义类别」列表（去重、保持首次出现顺序、剔除 `'other'`）。
   *  混合类别时用于在摘要后排一行各类工具图标；纯 reasoning 组为 `[]`。 */
  categories: ToolGroupIcon[]
  /** 组内所有 Edit/Write 的 `+N -N` 总计；没有文件写入（或行数全为 0）时为 null。 */
  diffStats: DiffStats | null
}

/** Generate a bounded semantic summary while retaining all source categories and outcomes. */
export function summarizeToolGroup(
  segments: ChatMessageSegment[],
  toolCalls: ToolCallRecord[],
  toolCallById?: ReadonlyMap<string, ToolCallRecord>,
  active = true,
): ToolGroupSummary {
  const toolSegments = segments.filter((segment) => segment.kind === 'tool')
  // 「步数」按工具步计；纯 reasoning 组（无工具）回退到总段数。
  const stepCount = toolSegments.length || segments.length
  const matchedTools = matchedGroupTools(segments, toolCalls, toolCallById)

  const categories = matchedTools.map((tool) => categorizeTool(tool))
  const meaningful = meaningfulCategories(categories)

  // 图标代表类别：无工具段（纯 reasoning 组）→ 'reasoning'；否则取代表类别。
  const icon: ToolGroupIcon = toolSegments.length
    ? representativeCategory(categories)
    : 'reasoning'

  const statuses = matchedTools.map((tool) => normalizeToolCallStatus(tool.status))
  const running = active && statuses.some((status) => status === 'running' || status === 'pending')
  const failed = statuses.filter((status) => status === 'error').length
  const stopped = statuses.filter((status) => status === 'cancelled' || status === 'skipped').length

  const status: ToolGroupSummary['status'] = running ? 'running' : failed > 0 ? 'error' : 'done'

  // 选出本组的「动作片段」数组（不带时态前缀）。
  const fragments = buildGroupFragments(categories, meaningful, matchedTools, toolSegments.length, stepCount)

  let text = fragments.join(' · ')
  if (running) text = `Running · ${text}…`
  // 失败不进摘要：外部 CLI 的探查命令经常非零退出，「N 项失败」只是噪音。
  if (stopped > 0) text += ` · ${stopped} stopped`

  return {
    text,
    status,
    failedCount: failed,
    stoppedCount: stopped,
    icon,
    categories: meaningful,
    diffStats: matchedTools.reduce<DiffStats | null>((total, tool) => {
      const stats = toolCallDiffStats(tool)
      if (!stats) return total
      return {
        additions: (total?.additions ?? 0) + stats.additions,
        removals: (total?.removals ?? 0) + stats.removals,
      }
    }, null),
  }
}

/** Select up to two categories, counting all remaining tool actions separately. */
function buildGroupFragments(
  categories: ToolGroupCategory[],
  meaningful: ToolGroupCategory[],
  tools: ToolCallRecord[],
  toolSegmentCount: number,
  stepCount: number,
): string[] {
  if (toolSegmentCount === 0) return ['Reasoning']
  if (meaningful.length === 0) return [counted(stepCount, 'tool call')]
  const selected = [
    ...(['fileWrite', 'runCommand'] as ToolGroupCategory[]).filter((category) => meaningful.includes(category)),
    ...meaningful.filter((category) => category !== 'fileWrite' && category !== 'runCommand'),
  ].slice(0, 2)
  const fragments = selected.map((category) => {
    const categoryTools = tools.filter((_, index) => categories[index] === category)
    if (category === 'read' || category === 'fileWrite') {
      const paths = new Set<string>()
      let allKnown = true
      for (const tool of categoryTools) {
        const args = parsedToolArguments(tool)
        const toolPaths = toolCallPathList(tool)
        const extraPath = args?.notebook_path ?? args?.notebookPath ?? args?.relative_path ?? args?.relativePath
        if (typeof extraPath === 'string' && extraPath.trim()) toolPaths.push(extraPath.trim())
        if (!toolPaths.length || (Array.isArray(args?.paths) && args.paths.some(
          (path: unknown) => typeof path !== 'string' || !path.trim(),
        ))) allKnown = false
        for (const path of toolPaths) paths.add(path)
      }
      return categoryFragment(category, allKnown ? paths.size : categoryTools.length, allKnown)
    }
    if (category === 'mcp') {
      const serverNames = new Set(
        categoryTools
          .map((tool) => parseMcpToolCall(tool)?.serverDisplayName ?? '')
          .filter(Boolean),
      )
      if (serverNames.size === 1) {
        const [only] = serverNames
        return `Use the ${only} integration`
      }
      return categoryFragment(category, categoryTools.length)
    }
    return categoryFragment(category, categoryTools.length)
  })
  const remaining = toolSegmentCount - categories.filter((category) => selected.includes(category)).length
  if (remaining > 0) fragments.push(counted(remaining, 'other action'))
  return fragments
}
