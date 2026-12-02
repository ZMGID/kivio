import type { Conversation } from './types'

/** 创建会话时写入的内部占位标题。界面不得展示这个字样。 */
export const PLACEHOLDER_CONVERSATION_TITLE = '新对话'

export type ConversationWithTitleRevision = Conversation & { titleRevision?: number }

/**
 * 标题在首轮发送后由后台异步写入，可能先于正在进行的回复或快照拉取到达。
 * 记录所属 revision，使旧快照落回时保留更新后的标题，同时不改 `conversation.revision` 或 messages 引用。
 */
export function patchConversationTitle<T extends Conversation>(
  conversation: T,
  title: string,
  revision?: number,
): T {
  const prevRevision = (conversation as ConversationWithTitleRevision).titleRevision
  if (revision !== undefined && prevRevision !== undefined && revision < prevRevision) {
    return conversation
  }
  const nextRevision = revision ?? prevRevision
  if (conversation.title === title && prevRevision === nextRevision) {
    return conversation
  }
  return {
    ...conversation,
    title,
    titleRevision: nextRevision,
  }
}

export function keepNewerConversationTitle<T extends Conversation>(
  incoming: T,
  previous: Conversation | null,
): T {
  const titleRevision = (previous as ConversationWithTitleRevision | null)?.titleRevision
  if (!previous || previous.id !== incoming.id || titleRevision === undefined) return incoming
  if (incoming.revision >= titleRevision) return incoming
  return patchConversationTitle(incoming, previous.title, titleRevision)
}

/** 后端写进标题的分支后缀恒为中文（存量数据也是）。 */
export const FORK_TITLE_SUFFIX = '（分支）'

function titleWithoutForkSuffix(title: string): string {
  return title.endsWith(FORK_TITLE_SUFFIX)
    ? title.slice(0, -FORK_TITLE_SUFFIX.length)
    : title
}

export function isPlaceholderTitle(title: string | null | undefined): boolean {
  const trimmed = title?.trim()
  if (!trimmed) return false
  return titleWithoutForkSuffix(trimmed).trim() === PLACEHOLDER_CONVERSATION_TITLE
}

const INLINE_IMAGE_REF_RE = /\[(?:图片|Image) #\d+\]/g

/** 与 Rust `strip_inline_image_references` 对齐：去掉输入框插入的 `[图片 #1]` / `[Image #1]` 占位。 */
export function stripInlineImageReferences(content: string): string {
  const stripped = content.replace(INLINE_IMAGE_REF_RE, '')
  if (stripped === content) return content.trim()
  return stripped.replace(/[ \t]{2,}/g, ' ').trim()
}

/** 与 Rust `title_source_for_user_message` 对齐；空内容+无附件返回空串，不回落到「新对话」。 */
export function conversationTitleSource(
  content: string,
  attachmentNames: readonly string[] = [],
): string {
  const cleaned = stripInlineImageReferences(content)
  if (cleaned) return cleaned
  const names = attachmentNames.filter(Boolean).join(', ')
  if (names) return `附件: ${names}`
  return content.trim()
}

/** 与 Rust `generate_title` 对齐：只 trim 两端，按 Unicode 标量截 30。 */
export function optimisticConversationTitle(
  content: string,
  attachmentNames: readonly string[] = [],
): string {
  const source = conversationTitleSource(content, attachmentNames)
  if (!source) return ''
  const chars = Array.from(source)
  return chars.length > 30 ? `${chars.slice(0, 30).join('')}...` : source
}

/**
 * 侧栏 / 搜索 / 弹出窗标题条用。占位「新对话」（含「（分支）」）换成第一句（或 preview）截断；
 * 真正的模型标题原样返回。
 */
export function displayConversationTitle(
  title: string | null | undefined,
  fallbackText?: string | null,
): string {
  if (!isPlaceholderTitle(title) && title?.trim()) return listTitle(title)
  return listTitle(optimisticConversationTitle(fallbackText ?? ''))
}

/** 列表里的一行标题：只取第一个非空行（模型标题偶尔带第二行，首句也可能多行），再去掉 Markdown 标记。 */
function listTitle(title: string): string {
  const firstLine = title.split(/\r?\n/).find((line) => line.trim()) ?? title
  return stripTitleMarkdown(firstLine.trim())
}

/** 模型标题或首句偶尔带 Markdown 标题/粗体标记（`## 标题`、`**标题**`），列表只显示文字。 */
function stripTitleMarkdown(title: string): string {
  const stripped = title
    .replace(/^\s*#{1,6}\s+/, '')
    .replace(/^\*\*(.+?)\*\*/, '$1')
    .trim()
  return stripped || title
}

/**
 * 标题还是「第一句用户消息」的乐观截断吗（真正的标题尚未生成/落地）？
 * 与 `optimisticConversationTitle` / Rust `generate_title` 口径一致；同时兼容清理图片占位前的存量标题。
 */
export function isProvisionalTitle(title: string, preview: string | null | undefined): boolean {
  if (!preview) return false
  const truncated = optimisticConversationTitle(preview)
  if (Boolean(truncated) && (title === truncated || title === listTitle(truncated))) return true
  const raw = preview.trim()
  if (!raw) return false
  const rawChars = Array.from(raw)
  const rawTruncated = rawChars.length > 30 ? `${rawChars.slice(0, 30).join('')}...` : raw
  return title === rawTruncated || title === listTitle(rawTruncated)
}
