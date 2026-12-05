import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Sparkles } from 'lucide-react'
import { api, isTauriRuntime, type ChatToolDefinition, type ModelProvider } from '../../api/tauri'
import { getSettingsCached } from '../../api/settingsCache'
import { FieldBlock, Select, TextArea } from '../../settings/public/controls'
import { isProviderEnabled, type SelectOption } from '../../settings/public/providers'
import { useLang, useT } from '../../components/i18n'
import { chatApi, type DetectedExternalAgent } from '../api'
import { AgentIcon } from '../../components/AgentIcon'
import { BotAvatar } from '../bots/BotAvatar'
import { useBotsSnapshot } from '../bots/botsStore'
import { isSlotEdge, normalizeAgent, toAgentData, withRuntimeKind, type NormalizedAgent } from './agentModel'
import { isAutomationOptInTool, pruneAlwaysOnToolIds } from './agentTools'
import type { AgentSlot, Automation, FlowNode } from '../../api/automationContracts'

function Section({
  id,
  title,
  required,
  focused,
  children,
}: {
  id: AgentSlot
  title: string
  required?: boolean
  focused: boolean
  children: ReactNode
}) {
  const ref = useRef<HTMLElement>(null)
  useEffect(() => {
    if (focused) ref.current?.scrollIntoView({ block: 'nearest' })
  }, [focused])
  return (
    <section
      ref={ref}
      id={`kv-agent-slot-${id}`}
      className={`kv-automation-inspector-section${focused ? ' is-focused' : ''}`}
    >
      <h3>
        {title}
        {required ? <span className="kv-automation-slot-req">*</span> : null}
      </h3>
      {children}
    </section>
  )
}

function modelOptions(providers: ModelProvider[]): SelectOption[] {
  const options: SelectOption[] = []
  for (const provider of providers.filter(isProviderEnabled)) {
    const models = provider.enabledModels.length > 0 ? provider.enabledModels : provider.availableModels
    for (const model of models) {
      options.push({
        value: `${provider.id}:${model}`,
        label: model,
        title: `${provider.name} / ${model}`,
      })
    }
  }
  return options
}

function withOrphanOption(options: SelectOption[], value: string): SelectOption[] {
  if (!value || options.some((option) => option.value === value)) return options
  const orphan = { value, label: value }
  if (options[0]?.value === '') return [options[0], orphan, ...options.slice(1)]
  return [orphan, ...options]
}

export function AgentInspector({
  node,
  graph,
  onChange,
  slot,
}: {
  node: FlowNode
  graph?: Automation
  onChange: (next: FlowNode) => void
  slot: AgentSlot
}) {
  const t = useT()
  const zh = useLang() === 'zh'
  const botsState = useBotsSnapshot()
  const bots = botsState.bots
  const agent = normalizeAgent(node.data.agent)
  const effectiveRuntime = useMemo(() => {
    if (slot === 'runtime' || !graph) return agent
    const ownerEdge = graph.edges.find((edge) => edge.source === node.id && isSlotEdge(edge))
    if (!ownerEdge) return agent
    const ownerId = ownerEdge.target
    const runtimeEdge = graph.edges.find(
      (edge) => edge.target === ownerId && isSlotEdge(edge) && edge.targetHandle === 'runtime',
    )
    const runtimeNode = runtimeEdge
      ? graph.nodes.find((item) => item.id === runtimeEdge.source)
      : graph.nodes.find((item) => item.id === ownerId)
    if (!runtimeNode || runtimeNode.data.disabled) return normalizeAgent(undefined)
    return normalizeAgent(runtimeNode.data.agent)
  }, [agent, graph, node.id, slot])
  const selectedBot = useMemo(
    () => (agent.botId ? bots.find((b) => b.id === agent.botId) ?? null : null),
    [agent.botId, bots],
  )
  const effectiveBot = useMemo(
    () => (effectiveRuntime.botId ? bots.find((b) => b.id === effectiveRuntime.botId) ?? null : null),
    [bots, effectiveRuntime.botId],
  )
  const effectiveUsesExternalCli = useMemo(() => {
    if (effectiveRuntime.runtimeKind === 'external') return true
    if (effectiveRuntime.runtimeKind === 'bot' && effectiveBot) {
      return !effectiveBot.runtime.followDefault && effectiveBot.runtime.agentRuntime.kind === 'external'
    }
    return false
  }, [effectiveBot, effectiveRuntime.runtimeKind])
  const patch = (next: NormalizedAgent, label?: string) =>
    onChange({
      ...node,
      data: {
        ...node.data,
        ...(label ? { label } : {}),
        agent: toAgentData(next),
      },
    })
  const [providers, setProviders] = useState<ModelProvider[]>([])
  const [cliAgents, setCliAgents] = useState<DetectedExternalAgent[]>([])
  const [cliModels, setCliModels] = useState<Array<{ id: string, label: string }>>([])
  const [cliCurrentModel, setCliCurrentModel] = useState<string | null>(null)
  const [tools, setTools] = useState<ChatToolDefinition[]>([])
  const [skills, setSkills] = useState<Array<{ id: string, name: string, description?: string }>>([])

  useEffect(() => {
    let cancelled = false
    void getSettingsCached()
      .then((settings) => {
        if (!cancelled) setProviders(settings.providers || [])
      })
      .catch(() => {})
    if (!isTauriRuntime()) return () => { cancelled = true }
    void chatApi.detectExternalAgents(false).then((list) => {
      if (!cancelled) setCliAgents(list.filter((agent) => agent.available && !agent.disabled))
    }).catch(() => {})
    void api.chatMcpListTools().then((result) => {
      if (!cancelled) setTools(result.tools ?? [])
    }).catch(() => {})
    void api.chatSkillsList().then((result) => {
      if (!cancelled) {
        setSkills((result.skills ?? []).map((skill) => ({
          id: skill.id,
          name: skill.name,
          description: skill.description,
        })))
      }
    }).catch(() => {})
    return () => { cancelled = true }
  }, [])

  useEffect(() => {
    if (agent.runtimeKind !== 'external' || !agent.externalAgentId || !isTauriRuntime()) {
      setCliModels([])
      setCliCurrentModel(null)
      return
    }
    let cancelled = false
    const applyModels = (result: Awaited<ReturnType<typeof chatApi.detectExternalAgentModels>>) => {
      if (cancelled) return
      setCliModels(result.models ?? [])
      setCliCurrentModel(result.currentModel ?? null)
    }
    setCliModels([])
    setCliCurrentModel(null)
    void chatApi.detectExternalAgentModels(agent.externalAgentId, undefined, false, applyModels).then(applyModels).catch(() => {})
    return () => { cancelled = true }
  }, [agent.runtimeKind, agent.externalAgentId])

  const kivioModelValue = agent.providerId && agent.model
    ? `${agent.providerId}:${agent.model}`
    : ''
  const kivioModels = useMemo(
    () => withOrphanOption(
      [{ value: '', label: t.chatAutomationAgentModelDefault }, ...modelOptions(providers)],
      kivioModelValue,
    ),
    [providers, kivioModelValue, t.chatAutomationAgentModelDefault],
  )
  const cliModelOptions = useMemo(
    () => withOrphanOption(
      cliModels.map((model) => ({ value: model.id, label: model.label || model.id })),
      agent.externalModel ?? '',
    ),
    [agent.externalModel, cliModels],
  )

  const toolIdsKey = agent.toolIds.join('\0')
  useEffect(() => {
    if (slot !== 'tool' || tools.length === 0) return
    const current = toolIdsKey ? toolIdsKey.split('\0') : []
    const next = pruneAlwaysOnToolIds(current, tools)
    if (next.length === current.length && next.every((id, i) => id === current[i])) return
    patch({ ...agent, toolIds: next })
  // Only rewrite when the stored whitelist or catalog changes.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [slot, tools, toolIdsKey])

  const visibleTools = useMemo(
    () => tools.filter(isAutomationOptInTool),
    [tools],
  )
  const toggleTool = (id: string) => {
    const next = agent.toolIds.includes(id)
      ? agent.toolIds.filter((item) => item !== id)
      : [...agent.toolIds, id]
    patch({ ...agent, toolIds: next })
  }
  const toggleSkill = (id: string) => {
    const next = agent.skillIds.includes(id)
      ? agent.skillIds.filter((item) => item !== id)
      : [...agent.skillIds, id]
    patch({ ...agent, skillIds: next })
  }

  return (
    <>
      {slot === 'runtime' ? (
      <Section
        id="runtime"
        title={t.chatAutomationAgentSlotRuntime}
        required
        focused={false}
      >
        <div className="kv-automation-runtime-grid" role="radiogroup">
          <button
            type="button"
            role="radio"
            aria-checked={agent.runtimeKind === 'builtin'}
            className={`kv-automation-runtime-chip${agent.runtimeKind === 'builtin' ? ' is-active' : ''}`}
            onClick={() => patch(withRuntimeKind(agent, 'builtin'), t.chatAutomationKivioAgent)}
          >
            {t.chatAutomationKivioAgent}
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={agent.runtimeKind === 'chat'}
            className={`kv-automation-runtime-chip${agent.runtimeKind === 'chat' ? ' is-active' : ''}`}
            onClick={() => patch(withRuntimeKind(agent, 'chat'), t.chatAutomationKivioChat)}
          >
            {t.chatAutomationKivioChat}
          </button>
          {cliAgents.map((cli) => (
            <button
              key={cli.id}
              type="button"
              role="radio"
              aria-checked={agent.runtimeKind === 'external' && agent.externalAgentId === cli.id}
              className={`kv-automation-runtime-chip${agent.runtimeKind === 'external' && agent.externalAgentId === cli.id ? ' is-active' : ''}`}
              onClick={() => patch(
                withRuntimeKind(agent, 'external', {
                  externalAgentId: cli.id,
                  externalModel: null,
                }),
                cli.name,
              )}
            >
              <AgentIcon id={cli.id} size={14} />
              {cli.name}
            </button>
          ))}
          {bots.map((bot) => {
            const active = agent.runtimeKind === 'bot' && agent.botId === bot.id
            return (
              <button
                key={bot.id}
                type="button"
                role="radio"
                aria-checked={active}
                className={`kv-automation-runtime-chip${active ? ' is-active' : ''}`}
                onClick={() => patch(withRuntimeKind(agent, 'bot', { botId: bot.id }), bot.name)}
              >
                <BotAvatar avatar={bot.avatar} color={bot.color} size={15} />
                <span className="truncate">{bot.name}</span>
              </button>
            )
          })}
        </div>
        {agent.runtimeKind === 'bot' ? (
          <p className="kv-automation-inspector-note">
            {selectedBot
              ? (zh
                  ? `以数字员工「${selectedBot.name}」的身份在其家目录无头运行，自动沿用它当前的大脑配置、SOUL.md、MEMORY.md 与事项看板工具。`
                  : `Runs headlessly in "${selectedBot.name}"'s home folder using its configured brain, SOUL.md, MEMORY.md, and Items tools.`)
              : (zh
                  ? '所选数字员工不存在或已被删除，请重新选择一位数字员工。'
                  : 'Selected Bot no longer exists. Please choose an available Bot.')}
          </p>
        ) : agent.runtimeKind !== 'external' ? (
          <FieldBlock label={t.chatAutomationAgentModel}>
            <Select
              value={kivioModelValue}
              onChange={(value) => {
                if (!value) {
                  patch(withRuntimeKind({ ...agent, providerId: null, model: null }, agent.runtimeKind))
                  return
                }
                const idx = value.indexOf(':')
                patch(withRuntimeKind({
                  ...agent,
                  providerId: value.slice(0, idx),
                  model: value.slice(idx + 1),
                }, agent.runtimeKind))
              }}
              options={kivioModels}
            />
          </FieldBlock>
        ) : (
          <FieldBlock label={t.chatAutomationAgentModel}>
            <Select
              value={agent.externalModel || cliCurrentModel || ''}
              placeholder={t.chatSelectModel}
              onChange={(value) => patch(withRuntimeKind(
                { ...agent, externalModel: value || null },
                'external',
              ))}
              options={cliModelOptions}
            />
          </FieldBlock>
        )}
      </Section>
      ) : null}

      {slot === 'context' ? (
      <Section
        id="context"
        title={t.chatAutomationAgentSlotContext}
        required
        focused={false}
      >
        <TextArea
          rows={7}
          value={agent.prompt}
          placeholder={t.chatAutomationNodePromptPlaceholder}
          onChange={(prompt) => patch({ ...agent, prompt })}
        />
        <div className="kv-automation-quick-vars">
          <button
            type="button"
            className="kv-automation-quick-var"
            onClick={() => {
              const cur = agent.prompt
              if (cur.endsWith('{{output}}')) return
              const next = cur
                ? `${cur}${cur.endsWith('\n') || cur.endsWith(' ') ? '' : '\n\n'}{{output}}`
                : '{{output}}'
              patch({ ...agent, prompt: next })
            }}
          >
            <Sparkles size={11} strokeWidth={2} aria-hidden />
            <span>{zh ? '+ 插入 {{output}}（上一步结果）' : '+ {{output}} (previous step)'}</span>
          </button>
        </div>
        <p className="kv-automation-inspector-note">{t.chatAutomationVarsHint}</p>
      </Section>
      ) : null}

      {slot === 'tool' ? (
      <Section
        id="tool"
        title={t.chatAutomationAgentSlotTool}
        focused={false}
      >
        <p className="kv-automation-inspector-note">
          {effectiveRuntime.runtimeKind === 'bot'
            ? (zh
                ? '数字员工的事项看板（bot_items）、记忆遗忘（bot_memory_forget）与跨员工协同（bot_send）工具默认已挂载。'
                : 'Bot Items, memory forget, and peer messaging tools are mounted automatically.')
            : null}
          {effectiveRuntime.runtimeKind === 'bot' ? ' ' : null}
          {effectiveUsesExternalCli
            ? t.chatAutomationAgentToolsCliHint
            : t.chatAutomationAgentToolsHint}
        </p>
        {!effectiveUsesExternalCli ? (
          <div className="kv-automation-check-list custom-scrollbar">
            {visibleTools.length === 0 ? (
              <p className="kv-automation-inspector-note">{t.chatAutomationAgentToolsEmpty}</p>
            ) : visibleTools.map((tool) => {
              const id = tool.id || tool.name
              return (
                <label key={id} className="kv-automation-check">
                  <input
                    type="checkbox"
                    className="kv-checkbox"
                    checked={agent.toolIds.includes(id)}
                    onChange={() => toggleTool(id)}
                  />
                  <span>
                    <span className="kv-automation-check-title">{tool.name}</span>
                    {tool.serverName ? (
                      <span className="kv-automation-check-hint">{tool.serverName}</span>
                    ) : null}
                  </span>
                </label>
              )
            })}
          </div>
        ) : null}
      </Section>
      ) : null}

      {slot === 'skill' ? (
      <Section
        id="skill"
        title={t.chatAutomationAgentSlotSkill}
        focused={false}
      >
        <p className="kv-automation-inspector-note">{t.chatAutomationAgentSkillsHint}</p>
        <div className="kv-automation-check-list custom-scrollbar">
          {skills.length === 0 ? (
            <p className="kv-automation-inspector-note">{t.chatAutomationAgentSkillsEmpty}</p>
          ) : skills.map((skill) => (
            <label key={skill.id} className="kv-automation-check">
              <input
                type="checkbox"
                className="kv-checkbox"
                checked={agent.skillIds.includes(skill.id)}
                onChange={() => toggleSkill(skill.id)}
              />
              <span>
                <span className="kv-automation-check-title">{skill.name}</span>
                {skill.description ? (
                  <span className="kv-automation-check-hint">{skill.description}</span>
                ) : null}
              </span>
            </label>
          ))}
        </div>
      </Section>
      ) : null}
    </>
  )
}
