import type { SlashCommandDefinition } from './slashCommands'

export type ExternalCliSlashCommandDto = {
  name: string
  slash: string
  description?: string | null
  argumentHint?: string | null
  isSkill?: boolean
}

export type ExternalCliSlashCommandsResult = {
  supportsSlashCommands: boolean
  commands: ExternalCliSlashCommandDto[]
  message?: string | null
}

export function isCodexGoalDraft(content: string): boolean {
  return /^\p{White_Space}*\/goal(?:\p{White_Space}|$)/iu.test(content)
}

export function isCodexGoalControl(content: string): boolean {
  const argument = content.match(/^\p{White_Space}*\/goal\p{White_Space}+([\s\S]+)$/iu)?.[1]?.trim()
  return Boolean(argument && argument.toLowerCase() !== 'edit')
}

function agentDisplayName(agentId: string): string {
  switch (agentId) {
    case 'claude':
      return 'Claude Code'
    case 'pi':
      return 'Pi'
    case 'opencode':
      return 'OpenCode'
    case 'codex':
      return 'Codex'
    case 'gemini':
      return 'Gemini CLI'
    case 'kimi':
      return 'Kimi CLI'
    case 'hermes':
      return 'Hermes'
    case 'grok':
      return 'Grok CLI'
    case 'dsh':
      return 'DeepSeek Harness'
    case 'antigravity':
      return 'Antigravity CLI'
    default:
      return agentId
  }
}

export function mapExternalCliSlashCommands(
  agentId: string | null | undefined,
  commands: ExternalCliSlashCommandDto[],
): SlashCommandDefinition[] {
  const id = agentId?.trim().toLowerCase()
  if (!id) return []
  const category = agentDisplayName(id)
  return commands.map((command) => {
    const commandName = command.name.trim()
    const token = command.slash.trim()
    const nativeSkill = token.startsWith('$') || token.startsWith('/$')
    const slash: SlashCommandDefinition['slash'] = nativeSkill
      ? `$${token.replace(/^\/?\$/, '')}`
      : `/${token.startsWith('/') ? token.slice(1) : commandName}`
    return {
      id: `cli:${id}:${commandName}`,
      slash,
      title: slash,
      description: command.description?.trim() || `${category} CLI command`,
      category,
      keywords: [commandName, commandName.split(':').pop() ?? commandName],
      kind: nativeSkill || command.isSkill || commandName.startsWith('skill:') ? 'skill' : 'cli',
      agentId: id,
      argumentHint: command.argumentHint?.trim() || undefined,
    }
  })
}
