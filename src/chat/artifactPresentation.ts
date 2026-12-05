import type { ChatToolArtifact, ToolCallRecord } from './types'
import { normalizeToolCallStatus } from './toolStatus'
import { artifactReferenceId, referencedArtifactIds } from './artifactReferences'
import { kivioMcpInvocation, kivioMcpResult, kivioMcpResultText } from './kivioMcpTool'

export interface ArtifactPresentation {
  artifactIds: string[]
  caption?: string
  /** Missing on historical records, which keep their original visible delivery. */
  mode?: 'prepare' | 'preview' | 'generated_image'
}

export function artifactId(artifact: ChatToolArtifact): string {
  return typeof artifact.id === 'string' ? artifact.id.trim() : ''
}

function isNativePresentationTool(toolCall: ToolCallRecord): boolean {
  if (toolCall.source !== 'native') return false
  const name = toolCall.tool_name || toolCall.toolName || toolCall.name || ''
  return name === 'present_artifacts'
}

export function artifactPresentationFromToolCall(
  toolCall: ToolCallRecord,
): ArtifactPresentation | null {
  if (normalizeToolCallStatus(toolCall.status) === 'completed'
    && kivioMcpInvocation(toolCall)?.name === 'kivio_generate_image') {
    const images = kivioMcpResult(toolCall)?.images
    const ids = Array.isArray(images) ? images.flatMap((image: unknown) => {
      if (!image || typeof image !== 'object' || !('id' in image) || typeof image.id !== 'string') return []
      const id = artifactReferenceId(`artifact:${image.id}`)
      return id ? [id] : []
    }) : [...referencedArtifactIds(kivioMcpResultText(toolCall) ?? '')]
    return ids.length ? { artifactIds: [...new Set(ids)], mode: 'generated_image' } : null
  }
  if (!isNativePresentationTool(toolCall)) return null
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object') return null
  const value = structured as {
    type?: unknown
    artifactIds?: unknown
    artifact_ids?: unknown
    caption?: unknown
    mode?: unknown
  }
  if (value.type !== 'artifact_presentation') return null
  const rawIds = value.artifactIds ?? value.artifact_ids
  if (!Array.isArray(rawIds)) return { artifactIds: [] }
  const artifactIds = Array.from(new Set(
    rawIds
      .filter((id): id is string => typeof id === 'string')
      .map((id) => id.trim())
      .filter(Boolean),
  ))
  const caption = typeof value.caption === 'string' ? value.caption.trim() : ''
  const mode = value.mode === 'prepare' || value.mode === 'preview' ? value.mode : undefined
  return { artifactIds, ...(caption ? { caption } : {}), ...(mode ? { mode } : {}) }
}

export interface HtmlRenderReference {
  attachmentId: string
  title: string
  height: number
}

export interface McpAppReference {
  serverId: string
  toolName: string
  resourceUri: string
  title: string
  toolResult: unknown
}

export function messageFromKivioTool(tool: ToolCallRecord): string | undefined {
  if ((tool.server_id ?? tool.serverId) !== 'Kivio-server') return
  const output = tool.structured_content ?? tool.structuredContent
  if (output && typeof output === 'object' && 'kivioMessage' in output && typeof output.kivioMessage === 'string') {
    return output.kivioMessage
  }
}

export function kivioMessageReceiptId(tool: ToolCallRecord): string | undefined {
  if (normalizeToolCallStatus(tool.status) !== 'completed' || kivioMcpInvocation(tool)?.name !== 'send_to_user') return
  const result = kivioMcpResult(tool)
  if (result?.sent === true && typeof result.message_id === 'string') return result.message_id
}

export function htmlRenderReferenceFromToolCall(toolCall: ToolCallRecord): HtmlRenderReference | null {
  if (normalizeToolCallStatus(toolCall.status) !== 'completed') return null
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object'
    || !('type' in structured) || structured.type !== 'html_render'
    || !('attachmentId' in structured) || typeof structured.attachmentId !== 'string'
    || !('title' in structured) || typeof structured.title !== 'string'
    || !('height' in structured) || typeof structured.height !== 'number' || !Number.isFinite(structured.height)) return null
  return { attachmentId: structured.attachmentId, title: structured.title.trim() || 'HTML', height: structured.height }
}

export function mcpAppReferenceFromToolCall(toolCall: ToolCallRecord): McpAppReference | null {
  if (normalizeToolCallStatus(toolCall.status) !== 'completed') return null
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (!structured || typeof structured !== 'object' || !('type' in structured) || structured.type !== 'mcp_app') {
    return null
  }
  const value = structured as Record<string, unknown>
  const serverId = typeof value.serverId === 'string' ? value.serverId.trim() : ''
  const toolName = typeof value.toolName === 'string' ? value.toolName.trim() : ''
  const resourceUri = typeof value.resourceUri === 'string' ? value.resourceUri.trim() : ''
  if (!serverId || !toolName || !resourceUri.startsWith('ui://')) return null
  const title = typeof value.title === 'string' && value.title.trim() ? value.title.trim() : toolName
  return {
    serverId,
    toolName,
    resourceUri,
    title,
    toolResult: value.toolResult,
  }
}

export function isPresentationToolCall(toolCall: ToolCallRecord): boolean {
  if (isNativePresentationTool(toolCall)) return true
  if (normalizeToolCallStatus(toolCall.status) !== 'completed') return false
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  return (!!structured && typeof structured === 'object' && 'type' in structured && structured.type === 'html_render')
    || mcpAppReferenceFromToolCall(toolCall) !== null
    || artifactPresentationFromToolCall(toolCall) !== null
}

export function isVisiblePresentation(toolCall: ToolCallRecord): boolean {
  return isPresentationToolCall(toolCall) && artifactPresentationFromToolCall(toolCall)?.mode !== 'prepare'
}
