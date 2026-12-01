import { useMemo } from 'react'
import { externalSubagentMember } from './externalSubagentMember'
import { lifecycleSubagentProvider } from './segments'
import type { SharedSubagentMember } from './SharedSubagentGroup'
import { messageToolCalls } from './streamApply'
import { useStreamSelector } from './streamingStore'
import type { ChatMessage, ToolCallRecord } from './types'

// These providers already register actionable background tasks in the sidebar.
const backgroundTaskProviders = new Set(['codex', 'claude', 'dsh'])

export function useExternalSubagentMembers(conversationId: string | null,
  messages: readonly ChatMessage[] | undefined, externalAgentId: string | undefined, zh: boolean) {
  const liveCalls = useStreamSelector(snapshot => snapshot.toolCalls)
  const stored = useMemo(() => {
    const members = new Map<string, SharedSubagentMember>()
    if (conversationId) {
      for (const message of messages ?? []) {
        const stopped = (message.stream_outcome ?? message.streamOutcome) === 'cancelled'
        for (const call of messageToolCalls(message)) {
          const normalized = stopped && (call.status === 'running' || call.status === 'pending')
            && lifecycleSubagentProvider(call, externalAgentId) === 'antigravity'
            ? { ...call, status: 'cancelled' as const } : call
          const member = sidebarMember(normalized, externalAgentId, zh)
          if (member?.id) members.set(member.id, member)
        }
      }
    }
    return members
  }, [conversationId, messages, externalAgentId, zh])

  return useMemo(() => {
    const members = new Map(stored)
    for (const call of conversationId ? liveCalls : []) {
      if (call.conversationId !== conversationId) continue
      const member = sidebarMember(call, externalAgentId, zh)
      if (!member?.id) continue
      const saved = members.get(member.id)
      if (!saved || isActive(saved) || (saved.state === 'unknown' && !isActive(member))) members.set(member.id, member)
    }
    const all = [...members.values()]
    return { running: all.filter(isActive), finished: all.filter(member => !isActive(member)) }
  }, [stored, liveCalls, externalAgentId, conversationId, zh])
}

function isActive(member: SharedSubagentMember) {
  return member.state === 'running' || member.state === 'queued'
}

function sidebarMember(toolCall: ToolCallRecord, externalAgentId: string | undefined, zh: boolean) {
  const provider = lifecycleSubagentProvider(toolCall, externalAgentId)
  return provider && !backgroundTaskProviders.has(provider) ? externalSubagentMember({ toolCall, provider, zh }) : null
}
