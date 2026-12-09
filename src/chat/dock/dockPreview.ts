import { createContext } from 'react'
import type { DockTab } from './RightDock'

export const ChatDockTabContext = createContext<((tab: DockTab) => void) | null>(null)

// 消息区工具卡片「点文件名 / 点 +N -N」→ 右侧 dock 查看器 的单监听信道。
// 模式同 composerInsert：同一时刻只有一个活跃 Chat 实例，单监听足够。
type FileLinkPosition = { line?: number; conversationId?: string | null }
type Listener = (path: string, link?: FileLinkPosition) => boolean

let listener: Listener | null = null

export function onDockPreviewRequest(cb: Listener): () => void {
  listener = cb
  return () => {
    if (listener === cb) listener = null
  }
}

/** path 可以是会话 workdir 内的相对路径，也可以是任意绝对路径（Chat.tsx 负责解析）。 */
export function requestDockPreview(path: string, link?: FileLinkPosition): boolean {
  return listener?.(path, link) ?? false
}

// diff 预览信道：点工具卡片的 +N -N 徽标或轮次更改卡片 → 右侧栏渲染整份带色 diff。
export type DockDiffPayload = {
  title: string
  patch: string
  truncated?: boolean
  focusPath?: string
  conversationId?: string | null
  turnMessageId?: string
}
type DiffListener = (payload: DockDiffPayload) => void

let diffListener: DiffListener | null = null

export function onDockDiffPreviewRequest(cb: DiffListener): () => void {
  diffListener = cb
  return () => {
    if (diffListener === cb) diffListener = null
  }
}

export function requestDockDiffPreview(payload: DockDiffPayload): void {
  diffListener?.(payload)
}

// markdown 预览信道：claude 提交计划（ExitPlanMode）→ 右侧栏渲染整份计划。
// 与 diff 分开而不是复用：载荷不同（正文 vs 补丁），渲染器也不同（ChatMarkdown vs DiffView）。
export type DockMarkdownPayload = { title: string; text: string }
type MarkdownListener = (payload: DockMarkdownPayload) => void

let markdownListener: MarkdownListener | null = null

export function onDockMarkdownPreviewRequest(cb: MarkdownListener): () => void {
  markdownListener = cb
  return () => {
    if (markdownListener === cb) markdownListener = null
  }
}

export function requestDockMarkdownPreview(payload: DockMarkdownPayload): void {
  markdownListener?.(payload)
}

export type DockSubagent = { conversationId: string; agentId: string; entryId?: string }
let subagentListener: ((target: DockSubagent) => void) | null = null

export function onDockSubagentRequest(listener: (target: DockSubagent) => void): () => void {
  subagentListener = listener
  return () => { if (subagentListener === listener) subagentListener = null }
}

export function requestDockSubagent(target: DockSubagent): void {
  subagentListener?.(target)
}

// 旁路提问信道：划词浮条「旁路提问 ⌘E/Ctrl+E」或快捷键 → 打开右侧栏「旁路提问」并附带选中引用。
export type DockSideAskPayload = {
  quote?: string
  sourceMessageId?: string
  /** 没有选区时经快捷键呼出：若旁路提问已是当前打开页签则聚焦输入或收起。 */
  toggleIfActive?: boolean
}
type SideAskListener = (payload: DockSideAskPayload) => void

let sideAskListener: SideAskListener | null = null

export function onDockSideAskRequest(cb: SideAskListener): () => void {
  sideAskListener = cb
  return () => {
    if (sideAskListener === cb) sideAskListener = null
  }
}

export function requestDockSideAsk(payload: DockSideAskPayload = {}): void {
  sideAskListener?.(payload)
}
