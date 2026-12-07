import { fireEvent, render, screen, within } from '@testing-library/react'
import { beforeEach, expect, it } from 'vitest'
import { ExternalSubagentRuntimeContext } from './externalSubagentMember'
import { MessageBubble } from './MessageBubble'
import { lifecycleSubagentProvider } from './segments'
import { ToolCallBlock } from './ToolCallBlock'
import type { ToolCallRecord } from './types'

function call(name: string, args: ToolCallRecord['arguments']): ToolCallRecord {
  return { id: 'dispatch', name, arguments: args, source: 'external_cli', status: 'running' }
}

function acp(title: string, kind: string, payload: Record<string, unknown> = {}) {
  return call(title, { sessionUpdate: 'tool_call', title, kind, ...payload })
}

beforeEach(() => {
  localStorage.setItem('kivio-lang', 'zh')
  HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
  HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
})

it.each([
  ['gemini', acp("Running subagent 'gemini-review' with inputs: { task: Check tests }", 'think'), 'gemini-review', 'Check tests'],
  ['kimi', acp('Review the suite', 'other', { rawInput: { description: 'Review the suite', prompt: 'Read test helpers' } }), 'Review the suite', 'Read test helpers'],
  ['pi', call('subagent', { agent: 'scout', task: 'Find the project entry' }), 'scout', 'Find the project entry'],
  ['hermes', acp('delegate_task: Find the project entry', 'execute', { content: [{ type: 'content', content: { type: 'text', text: 'Delegating task:\nFind the project entry and describe it' } }] }), 'Find the project entry', 'Find the project entry and describe it'],
  ['dsh', call('subagent_fork', { description: 'Verify sources', message: 'Read the project structure' }), 'Verify sources', 'Read the project structure'],
  ['antigravity', acp('Run invoke_subagent?', 'other', { rawInput: { Subagents: [{ Role: 'Researcher', Prompt: 'Read the README' }] } }), 'Researcher', 'Read the README'],
  ['antigravity', acp('Run invoke_subagent', 'other', { name: 'invoke_subagent', rawInput: { TypeName: 'research', Role: 'Root Docs Auditor', Prompt: 'Audit core docs', Model: 'flash', Workspace: 'branch' } }), 'Root Docs Auditor', 'Audit core docs'],
  ['antigravity', acp('Run swarm', 'other', { name: 'swarm', rawInput: { action: 'add', name: 'reviewer-1', brief: 'Inspect protocol contracts', tasks: ['Check schemas'] } }), 'reviewer-1', 'Inspect protocol contracts'],
] as const)('shows reported %s activity and results through the shared subagent UI', (provider, toolCall, name, task) => {
  function view(record: ToolCallRecord) {
    return <ExternalSubagentRuntimeContext.Provider value={provider}>
      <ToolCallBlock toolCall={record} />
    </ExternalSubagentRuntimeContext.Provider>
  }
  const { rerender } = render(view(toolCall))
  const row = screen.getByRole('button', { name: `${name} Running` })
  expect(within(row).getByTitle(provider)).toBeVisible()
  fireEvent.click(row)
  const details = within(screen.getByRole('dialog', { name }))
  expect(details.getByText(new RegExp(task))).toBeVisible()
  rerender(view({ ...toolCall, status: 'success', result_preview: 'Found the important paths' }))
  expect(screen.getByRole('button', { name: `${name} Completed` })).toBe(row)
  expect(details.getByText('Found the important paths')).toBeVisible()
})

it('groups consecutive Gemini dispatches in the chat timeline', () => {
  const review = acp("Running subagent 'reviewer'", 'think')
  const scout: ToolCallRecord = { ...acp("Running subagent 'scout'", 'think'), id: 'scout', status: 'success' }
  render(<ExternalSubagentRuntimeContext.Provider value="gemini">
    <MessageBubble message={{ id: 'answer', role: 'assistant', content: '', timestamp: 1,
      tool_calls: [review, scout], segments: [
        { id: 'first', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: review.id },
        { id: 'second', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: scout.id },
      ],
    }} />
  </ExternalSubagentRuntimeContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: /^Worked/ }))
  fireEvent.click(screen.getByRole('button', { name: '2 个子代理' }))
  expect(screen.getByRole('button', { name: 'reviewer Running' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'scout Completed' })).toBeVisible()
})

it.each([
  ['gemini', acp('Thinking through the implementation', 'think')],
  ['kimi', acp('Search files', 'search', { rawInput: { description: 'Search docs', prompt: 'Find the entry' } })],
  ['hermes', acp('delegate_task: list', 'execute')],
  ['hermes', acp('delegate_task: stop some-task', 'execute')],
  ['antigravity', acp('Running start_subagent', 'other', { _meta: { is_mcp_tool_call: true } })],
  ['antigravity', acp('Run swarm', 'other', { name: 'swarm', rawInput: { action: 'status' } })],
  ['pi', call('bash', { command: 'echo subagent' })],
] as const)('keeps ordinary %s tools out of the subagent UI', (provider, toolCall) => {
  expect(lifecycleSubagentProvider(toolCall, provider)).toBeNull()
})

it('groups parallel Antigravity invoke_subagent dispatches, settles completed/imported records, and marks stopped turns cancelled', () => {
  const root = {
    ...acp('Run invoke_subagent', 'other', {
      name: 'invoke_subagent',
      rawInput: { TypeName: 'research', Role: 'Root Docs Auditor', Prompt: 'Check README and CONTEXT.md', Model: 'flash' },
    }),
    id: 'agy-root',
    status: 'success' as const,
    result_preview: 'Run invoke_subagent',
  }
  const importedArch: ToolCallRecord = {
    id: 'agy-arch',
    name: 'Run invoke_subagent',
    source: 'external_cli',
    status: 'success',
    arguments: JSON.stringify({ TypeName: 'research', Role: 'Architecture Docs Auditor', Prompt: 'Check docs/ARCHITECTURE.md', Model: 'inherit' }),
    structured_content: { sessionUpdate: 'tool_call', kind: 'other', name: 'invoke_subagent', title: 'Run invoke_subagent' },
  }
  const subdir = {
    ...acp('Run invoke_subagent', 'other', {
      name: 'invoke_subagent',
      rawInput: { TypeName: 'browser', Role: 'Website Docs Checker', Prompt: 'Inspect website/docs', Workspace: 'share' },
    }),
    id: 'agy-web',
    status: 'running' as const,
  }
  const { rerender } = render(<ExternalSubagentRuntimeContext.Provider value="antigravity">
    <MessageBubble message={{
      id: 'agy-msg', role: 'assistant', content: '全部文档已审查完毕。', timestamp: 1, stream_outcome: 'completed',
      tool_calls: [root, importedArch, subdir],
      segments: [
        { id: 's1', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: root.id },
        { id: 's2', kind: 'tool', phase: 'tool_loop', order: 1, tool_call_id: importedArch.id },
        { id: 's3', kind: 'tool', phase: 'tool_loop', order: 2, tool_call_id: subdir.id },
      ],
    }} />
  </ExternalSubagentRuntimeContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: /^Worked/ }))
  fireEvent.click(screen.getByRole('button', { name: '3 个子代理' }))
  expect(screen.getByRole('button', { name: 'Root Docs Auditor Completed' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'Architecture Docs Auditor Completed' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'Website Docs Checker Running' })).toBeVisible()

  fireEvent.click(screen.getByRole('button', { name: 'Root Docs Auditor Completed' }))
  const dialog = within(screen.getByRole('dialog', { name: 'Root Docs Auditor' }))
  expect(dialog.getByText('research · flash')).toBeVisible()
  expect(dialog.getByText('Check README and CONTEXT.md')).toBeVisible()
  expect(dialog.queryByText('Run invoke_subagent')).not.toBeInTheDocument()

  rerender(<ExternalSubagentRuntimeContext.Provider value="antigravity">
    <MessageBubble message={{
      id: 'agy-msg', role: 'assistant', content: '', timestamp: 1, stream_outcome: 'cancelled',
      tool_calls: [subdir],
      segments: [{ id: 's3', kind: 'tool', phase: 'tool_loop', order: 0, tool_call_id: subdir.id }],
    }} />
  </ExternalSubagentRuntimeContext.Provider>)
  expect(screen.getByRole('button', { name: 'Website Docs Checker Cancelled' })).toBeVisible()
})

it.each([
  ['kimi', acp('Agent', 'other', { rawInput: { prompt: 'Read tests', description: 'Inspect tests', run_in_background: true } }), 'Started child task'],
  ['antigravity', acp('Running start_subagent', 'other'), 'Started child task'],
  ['antigravity', acp('Running invoke_subagent', 'other'), 'tool'],
] as const)('shows an unknown outcome for a %s launch receipt', (provider, toolCall, result_preview) => {
  render(<ExternalSubagentRuntimeContext.Provider value={provider}>
    <ToolCallBlock toolCall={{ ...toolCall, status: 'success', result_preview }} />
  </ExternalSubagentRuntimeContext.Provider>)
  expect(screen.getByRole('button', { name: /Unknown status/ })).toBeVisible()
  expect(screen.queryByRole('button', { name: /Completed/ })).not.toBeInTheDocument()
})

it('handles Kimi foreground [summary] unwrap, optional description, object resume_agent_ids, and imported ACP records', () => {
  const kimiForeground = acp('Launching coder agent: Check parser', 'other', {
    rawInput: { subagent_type: 'coder', prompt: 'Inspect parser edge cases' },
  })
  expect(lifecycleSubagentProvider(kimiForeground, 'kimi')).toBe('kimi')

  const kimiSwarmResume = acp('Launching agent swarm', 'other', {
    rawInput: {
      prompt_template: 'Follow up on {item}',
      resume_agent_ids: { parser: 'agent_1', lexer: 'agent_2' },
    },
  })
  expect(lifecycleSubagentProvider(kimiSwarmResume, 'kimi')).toBe('kimi')

  const importedKimi: ToolCallRecord = {
    id: 'kimi-imported',
    name: 'Launching coder agent: Check parser',
    source: 'external_cli',
    status: 'success',
    arguments: JSON.stringify({ subagent_type: 'coder', prompt: 'Inspect parser edge cases' }),
    structured_content: { sessionUpdate: 'tool_call', kind: 'other', title: 'Launching coder agent: Check parser' },
    result_preview: 'agent_id: a1234567\nactual_subagent_type: coder\nstatus: completed\nstop_reason: end_turn\n\n[summary]\nKIMI_CLEAN_SUMMARY\n\nresume_hint: Call Agent(resume="a1234567", prompt="...") if needed.',
  }
  expect(lifecycleSubagentProvider(importedKimi, 'kimi')).toBe('kimi')

  render(<ExternalSubagentRuntimeContext.Provider value="kimi">
    <ToolCallBlock toolCall={importedKimi} />
  </ExternalSubagentRuntimeContext.Provider>)
  const row = screen.getByRole('button', { name: 'Check parser Completed' })
  fireEvent.click(row)
  const dialog = within(screen.getByRole('dialog', { name: 'Check parser' }))
  expect(dialog.getByText('KIMI_CLEAN_SUMMARY')).toBeVisible()
  expect(dialog.queryByText(/resume_hint:|actual_subagent_type:/)).not.toBeInTheDocument()
})

it('extracts Pi subagent details.results and DSH provider/model metadata', () => {
  const piSingle: ToolCallRecord = {
    id: 'pi-sub-1',
    name: 'subagent',
    source: 'external_cli',
    status: 'success',
    arguments: {
      agent: 'scout',
      task: 'Locate router',
      details: {
        mode: 'single',
        results: [{ agent: 'scout', task: 'Locate router', model: 'anthropic/claude-haiku-4-5', exitCode: 0, output: 'PI_DETAIL_RESULT' }],
      },
    },
  }
  const { unmount } = render(<ExternalSubagentRuntimeContext.Provider value="pi">
    <ToolCallBlock toolCall={piSingle} />
  </ExternalSubagentRuntimeContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: 'scout Completed' }))
  const piDialog = within(screen.getByRole('dialog', { name: 'scout' }))
  expect(piDialog.getByText('anthropic/claude-haiku-4-5')).toBeVisible()
  expect(piDialog.getByText('PI_DETAIL_RESULT')).toBeVisible()
  unmount()

  const dshCall: ToolCallRecord = {
    id: 'dsh-sub-1',
    name: 'subagent',
    source: 'external_cli',
    status: 'success',
    arguments: {
      description: 'Audit security',
      prompt: 'Check auth middleware',
      provider: 'anthropic',
      model: 'claude-sonnet-4-6',
      agent_preset: 'standard',
    },
    result_preview: 'DSH_AUTH_OK',
  }
  render(<ExternalSubagentRuntimeContext.Provider value="dsh">
    <ToolCallBlock toolCall={dshCall} />
  </ExternalSubagentRuntimeContext.Provider>)
  fireEvent.click(screen.getByRole('button', { name: 'Audit security Completed' }))
  const dshDialog = within(screen.getByRole('dialog', { name: 'Audit security' }))
  expect(dshDialog.getByText('standard · anthropic/claude-sonnet-4-6')).toBeVisible()
  expect(dshDialog.getByText('DSH_AUTH_OK')).toBeVisible()
})
