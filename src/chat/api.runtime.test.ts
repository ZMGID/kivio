// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { chatApi, normalizeAgentRuntime } from './api'
import type { AgentRuntimeConfig } from './types'

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))

afterEach(() => {
  vi.unstubAllGlobals()
  vi.mocked(invoke).mockReset()
  window.localStorage.removeItem('kivio-chat-dev-conversations')
})

const legacy: AgentRuntimeConfig = {
  kind: 'external',
  external_agent_id: 'dsh',
  external_model: 'picked-model',
  external_reasoning: 'high',
  external_service_tier: 'priority',
  external_sandbox: 'workspace-write',
  external_agent_preset: 'standard',
}

const cleared = {
  externalAgentId: null,
  externalModel: null,
  externalReasoning: null,
  externalServiceTier: null,
  externalSandbox: null,
  externalAgentPreset: null,
}

const writes: { name: string; runtime: AgentRuntimeConfig; payload: AgentRuntimeConfig }[] = [
  {
    name: 'legacy fields', runtime: legacy,
    payload: {
      kind: 'external',
      externalAgentId: 'dsh',
      externalModel: 'picked-model',
      externalReasoning: 'high',
      externalServiceTier: 'priority',
      externalSandbox: 'workspace-write',
      externalAgentPreset: 'standard',
    },
  },
  {
    name: 'camel values, including explicit null and empty strings',
    runtime: { ...legacy, externalAgentId: 'codex', externalModel: null, externalReasoning: '',
      externalServiceTier: undefined, externalSandbox: '', externalAgentPreset: null },
    payload: { kind: 'external', externalAgentId: 'codex', externalModel: null, externalReasoning: '',
      externalServiceTier: 'priority', externalSandbox: '', externalAgentPreset: null },
  },
  {
    name: 'missing fields', runtime: { kind: 'external' }, payload: { kind: 'external', ...cleared },
  },
  {
    name: 'a reset to the built-in runtime with stale external aliases',
    runtime: { ...legacy, kind: 'builtin' }, payload: { kind: 'builtin', ...cleared },
  },
]

it.each(writes)('sends $name through the desktop runtime command', async ({ runtime, payload }) => {
  vi.stubGlobal('__TAURI_INTERNALS__', {})
  vi.mocked(invoke).mockResolvedValue({ success: true, conversation: { id: 'c1' } })
  await chatApi.setAgentRuntime('c1', runtime)
  expect(invoke).toHaveBeenCalledWith('chat_set_agent_runtime', { conversationId: 'c1', agentRuntime: payload })
})

it('preserves the legacy read fallback and the default model for stored conversations', () => {
  expect(normalizeAgentRuntime({ agent_runtime: { ...legacy, externalModel: null } }).externalModel).toBe('picked-model')
  expect(normalizeAgentRuntime({ agentRuntime: { kind: 'external' } }).externalModel).toBe('default')
})

it('stores and opens legacy runtime settings in the browser preview', async () => {
  const conversation = await chatApi.createConversation('provider', 'model')
  await chatApi.setAgentRuntime(conversation.id, legacy)
  const reopened = await chatApi.getConversation(conversation.id)
  expect(reopened.agent_runtime).toEqual(legacy)
  expect(normalizeAgentRuntime(reopened)).toMatchObject({ externalAgentId: 'dsh', externalModel: 'picked-model' })
  expect(invoke).not.toHaveBeenCalled()
})
