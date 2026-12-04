import { concreteCliModelId } from '../../api/cliModelId'
import type { I18n } from '../../components/i18n'
import type {
  AgentData,
  AgentRuntimeKind,
  AgentSlot,
  AutomationNodeType,
  FlowEdge,
  FlowNode,
} from '../../api/automationContracts'

export const AGENT_SLOTS: readonly AgentSlot[] = ['runtime', 'context', 'tool', 'skill']

export interface NormalizedAgent {
  prompt: string
  runtimeKind: AgentRuntimeKind
  botId: string | null
  externalAgentId: string | null
  externalModel: string | null
  providerId: string | null
  model: string | null
  toolIds: string[]
  skillIds: string[]
}

const RUNTIME_KINDS: AgentRuntimeKind[] = ['builtin', 'chat', 'external', 'bot']

function text(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function idList(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  const seen = new Set<string>()
  const ids: string[] = []
  for (const item of value) {
    if (typeof item !== 'string') continue
    const id = item.trim()
    if (!id || seen.has(id)) continue
    seen.add(id)
    ids.push(id)
  }
  return ids
}

export function normalizeAgent(data?: AgentData | null): NormalizedAgent {
  const runtimeKind = RUNTIME_KINDS.includes(data?.runtimeKind as AgentRuntimeKind)
    ? data!.runtimeKind!
    : 'builtin'
  const legacySkill = data?.skillId?.trim() || null
  const skillIds = idList(data?.skillIds)
  if (legacySkill && !skillIds.includes(legacySkill)) skillIds.unshift(legacySkill)
  return {
    prompt: text(data?.prompt),
    runtimeKind,
    botId: data?.botId?.trim() || null,
    externalAgentId: data?.externalAgentId?.trim() || null,
    externalModel: concreteCliModelId(data?.externalModel),
    providerId: data?.providerId?.trim() || null,
    model: data?.model?.trim() || null,
    toolIds: idList(data?.toolIds),
    skillIds,
  }
}

export function toAgentData(agent: NormalizedAgent): AgentData {
  const external = agent.runtimeKind === 'external'
  const bot = agent.runtimeKind === 'bot'
  return {
    prompt: agent.prompt,
    skillId: agent.skillIds[0] ?? null,
    runtimeKind: agent.runtimeKind,
    botId: bot ? agent.botId : null,
    externalAgentId: external ? agent.externalAgentId : null,
    externalModel: external ? agent.externalModel : null,
    providerId: external || bot ? null : agent.providerId,
    model: external || bot ? null : agent.model,
    toolIds: agent.toolIds,
    skillIds: agent.skillIds,
  }
}

/** Model id that belongs to the current runtime. The other family is ignored so a leftover Kivio model cannot show up on a CLI node (or vice versa). */
export function agentSelectedModel(agent: NormalizedAgent): string {
  if (agent.runtimeKind === 'bot') return ''
  if (agent.runtimeKind === 'external') return agent.externalModel?.trim() || ''
  return agent.model?.trim() || ''
}

export function withRuntimeKind(
  agent: NormalizedAgent,
  runtimeKind: AgentRuntimeKind,
  extra: Partial<NormalizedAgent> = {},
): NormalizedAgent {
  if (runtimeKind === 'bot') {
    return {
      ...agent,
      ...extra,
      runtimeKind,
      providerId: null,
      model: null,
      externalAgentId: null,
      externalModel: null,
    }
  }
  if (runtimeKind === 'external') {
    return {
      ...agent,
      ...extra,
      runtimeKind,
      botId: null,
      providerId: null,
      model: null,
    }
  }
  return {
    ...agent,
    ...extra,
    runtimeKind,
    botId: null,
    externalAgentId: null,
    externalModel: null,
  }
}

export function isAgentSlotRequired(slot: AgentSlot): boolean {
  return slot === 'runtime' || slot === 'context'
}

export function agentSlotLabel(slot: AgentSlot, t: I18n): string {
  switch (slot) {
    case 'runtime':
      return t.chatAutomationAgentSlotRuntime
    case 'context':
      return t.chatAutomationAgentSlotContext
    case 'tool':
      return t.chatAutomationAgentSlotTool
    case 'skill':
      return t.chatAutomationAgentSlotSkill
  }
}

export function agentRuntimeSummary(agent: NormalizedAgent, t: I18n): string {
  if (agent.runtimeKind === 'bot') return agent.botId || 'Bot'
  if (agent.runtimeKind === 'chat') return t.chatAutomationKivioChat
  if (agent.runtimeKind === 'external') {
    return agent.externalAgentId || t.chatAutomationExternalCli
  }
  return t.chatAutomationKivioAgent
}

export function nodeTypeForSlot(slot: AgentSlot): AutomationNodeType {
  switch (slot) {
    case 'runtime':
      return 'agent.runtime'
    case 'context':
      return 'agent.context'
    case 'tool':
      return 'agent.tool'
    case 'skill':
      return 'agent.skill'
  }
}

export function slotForNodeType(type: string): AgentSlot | null {
  switch (type) {
    case 'agent.runtime':
      return 'runtime'
    case 'agent.context':
      return 'context'
    case 'agent.tool':
      return 'tool'
    case 'agent.skill':
      return 'skill'
    default:
      return null
  }
}

export function isSlotEdge(edge: { targetHandle?: string | null }): boolean {
  return AGENT_SLOTS.includes(edge.targetHandle as AgentSlot)
}

export function slotAllowsMany(slot: AgentSlot): boolean {
  return slot === 'tool' || slot === 'skill'
}

export function resolveSlotConnection(fromType: string, targetHandle?: string | null): AgentSlot | null {
  const slot = slotForNodeType(fromType)
  if (!slot) return null
  if (targetHandle && AGENT_SLOTS.includes(targetHandle as AgentSlot) && targetHandle !== slot) {
    return null
  }
  return slot
}

export const FLOW_AGENT_WIDTH = 280

export function slotAttachPosition(
  agent: { x: number, y: number },
  slot: AgentSlot,
  index = 0,
): { x: number, y: number } {
  const col = Math.max(0, AGENT_SLOTS.indexOf(slot))
  return {
    x: agent.x + FLOW_AGENT_WIDTH / 2 + (col - 1.5) * 216 - 36,
    y: agent.y + 240 + index * 216,
  }
}

export function connectSlotEdge(source: string, target: string, slot: AgentSlot): FlowEdge {
  return {
    id: `e-${source}-${target}-${slot}`,
    source,
    target,
    sourceHandle: 'slot',
    targetHandle: slot,
  }
}

function hasInlineAgentConfig(agent: NormalizedAgent): boolean {
  return Boolean(
    agent.prompt.trim()
    || agent.toolIds.length
    || agent.skillIds.length
    || agent.runtimeKind !== 'builtin'
    || agent.botId
    || agent.externalAgentId
    || agent.providerId
    || agent.model,
  )
}

/** One-time split: old Agent nodes stored everything inline. Plug those fields into slot nodes. */
export function explodeInlineAgents(
  nodes: FlowNode[],
  edges: FlowEdge[],
): { nodes: FlowNode[], edges: FlowEdge[], changed: boolean } {
  let nextNodes = nodes
  let nextEdges = edges
  let changed = false
  for (const node of nodes) {
    if (node.type !== 'action.agent') continue
    if (nextEdges.some((edge) => edge.target === node.id && isSlotEdge(edge))) continue
    const agent = normalizeAgent(node.data.agent)
    if (!hasInlineAgentConfig(agent)) continue
    changed = true
    const spawned: FlowNode[] = []
    const spawnedEdges: FlowEdge[] = []
    const spawn = (slot: AgentSlot, data: AgentData, label: string) => {
      const child: FlowNode = {
        id: crypto.randomUUID(),
        type: nodeTypeForSlot(slot),
        position: slotAttachPosition(node.position, slot),
        data: { label, agent: data },
      }
      spawned.push(child)
      spawnedEdges.push(connectSlotEdge(child.id, node.id, slot))
    }
    const runtimeLabel = agent.runtimeKind === 'bot'
      ? (agent.botId || 'Bot')
      : agent.runtimeKind === 'chat'
        ? 'Kivio Chat'
        : agent.runtimeKind === 'external'
          ? (agent.externalAgentId || 'CLI')
          : 'Kivio Agent'
    spawn('runtime', toAgentData({
      prompt: '',
      runtimeKind: agent.runtimeKind,
      botId: agent.botId,
      externalAgentId: agent.externalAgentId,
      externalModel: agent.externalModel,
      providerId: agent.providerId,
      model: agent.model,
      toolIds: [],
      skillIds: [],
    }), runtimeLabel)
    if (agent.prompt.trim()) {
      spawn('context', { prompt: agent.prompt }, 'Context')
    }
    if (agent.toolIds.length) {
      spawn('tool', { prompt: '', toolIds: agent.toolIds }, 'Tool')
    }
    if (agent.skillIds.length) {
      spawn('skill', { prompt: '', skillIds: agent.skillIds, skillId: agent.skillIds[0] }, 'Skill')
    }
    nextNodes = nextNodes.map((item) =>
      item.id === node.id
        ? { ...item, data: { ...item.data, agent: { prompt: '' } } }
        : item,
    )
    nextNodes = [...nextNodes, ...spawned]
    nextEdges = [...nextEdges, ...spawnedEdges]
  }
  return { nodes: nextNodes, edges: nextEdges, changed }
}
