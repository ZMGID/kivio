import { expect, it } from 'vitest'
import { splitLegacyAntigravityModel, withExternalModel } from './externalModelEffort'
import type { AgentRuntimeConfig } from './types'

const runtime: AgentRuntimeConfig = { kind: 'external', externalAgentId: 'antigravity', externalReasoning: 'high' }

it('removes stale overrides when selecting an Antigravity effort variant', () => {
  expect(withExternalModel(runtime, 'gemini-3.8-flash-low').externalReasoning).toBeNull()
  expect(withExternalModel(runtime, 'gpt-oss-120b-medium', 'high').externalReasoning).toBeNull()
  expect(withExternalModel(runtime, 'custom-xhigh', 'medium').externalReasoning).toBeNull()
  expect(withExternalModel(runtime, 'custom-max', 'low').externalReasoning).toBeNull()
})

it('splits legacy Antigravity effort-suffixed IDs only when the catalog has separated base models', () => {
  const separatedModels = [
    { id: 'gemini-4-neon' },
    { id: 'gemini-pro-orchestrator-neon' },
  ]
  const reasoningByModel = {
    'gemini-4-neon': [{ id: 'low' }, { id: 'medium' }, { id: 'high' }, { id: 'xhigh' }],
    'gemini-pro-orchestrator-neon': [],
  }
  expect(splitLegacyAntigravityModel('antigravity', 'gemini-4-neon-high', separatedModels, reasoningByModel))
    .toEqual({ model: 'gemini-4-neon', reasoning: 'high' })
  expect(splitLegacyAntigravityModel('antigravity', 'gemini-4-neon-xhigh', separatedModels, reasoningByModel))
    .toEqual({ model: 'gemini-4-neon', reasoning: 'xhigh' })
  // Retired/unlisted base model or unsupported effort stays unsplit.
  expect(splitLegacyAntigravityModel('antigravity', 'gemini-4-argon-medium', separatedModels, reasoningByModel))
    .toBeNull()
  expect(splitLegacyAntigravityModel('antigravity', 'gemini-4-neon-max', separatedModels, reasoningByModel))
    .toBeNull()
  // Legacy catalog that still lists suffixed IDs directly must not split them.
  expect(splitLegacyAntigravityModel('antigravity', 'gemini-4-neon-high', [{ id: 'gemini-4-neon-high' }], {}))
    .toBeNull()
  expect(splitLegacyAntigravityModel('codex', 'gemini-4-neon-high', separatedModels, reasoningByModel))
    .toBeNull()
})

it('distinguishes explicit clearing from retaining an unspecified effort', () => {
  expect(withExternalModel(runtime, 'claude-sonnet-4-6', null).externalReasoning).toBeNull()
  expect(withExternalModel(runtime, 'claude-sonnet-4-6').externalReasoning).toBe('high')
  expect(withExternalModel({ ...runtime, externalAgentId: 'codex' }, 'custom-low', 'high').externalReasoning).toBe('high')
})

it('retains a tier for effort changes and clears it when selecting a different model', () => {
  const rt: AgentRuntimeConfig = { kind: 'external', externalAgentId: 'codex', externalModel: 'model-a', externalServiceTier: 'priority' }
  expect(withExternalModel(rt, 'model-a', 'high').externalServiceTier).toBe('priority')
  expect(withExternalModel(rt, 'model-b').externalServiceTier).toBeNull()
  expect(withExternalModel(rt, 'model-b', undefined, 'fast').externalServiceTier).toBe('fast')
})
