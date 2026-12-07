import { fireEvent, render, screen, within } from '@testing-library/react'
import { beforeEach, expect, it } from 'vitest'
import { ToolCallBlock } from './ToolCallBlock'
import { mergeSubagentProgress } from './streamApply'
import { mergeToolRecord } from './conversationRuns'
import type { ToolCallRecord } from './types'

beforeEach(() => {
  HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
  HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
})
const receiptDialog = () => within(screen.getByRole('dialog'))

it('shows a resumed Claude subagent through its new result without converting ordinary messages', () => {
  const call: ToolCallRecord = {
    id: 'send', source: 'external_cli', name: 'SendMessage', status: 'running',
    arguments: { to: 'child', message: 'Review the second change' },
  }
  const { rerender } = render(<ToolCallBlock toolCall={call} />)
  expect(screen.queryByRole('button', { name: /Running/ })).not.toBeInTheDocument()
  const resumed: ToolCallRecord = { ...call,
    structured_content: { resumedSubagent: { taskId: 'child', name: 'Reviewer' } },
  }
  rerender(<ToolCallBlock toolCall={resumed} />)
  fireEvent.click(screen.getByRole('button', { name: 'Reviewer Running' }))
  expect(receiptDialog().getByText('Review the second change')).toBeVisible()
  const completed = mergeSubagentProgress(resumed, {
    parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: 'send',
    taskId: 'child', name: 'Reviewer', depth: 1, status: 'completed', preview: 'The "resumedAgentId" field is correct',
  })
  rerender(<ToolCallBlock toolCall={completed} />)
  expect(screen.getByRole('button', { name: 'Reviewer Completed' })).toBeVisible()
  expect(receiptDialog().getByText('The "resumedAgentId" field is correct')).toBeVisible()
})

it('explains missing historical results without claiming the child is running or completed', () => {
  render(<ToolCallBlock toolCall={{
    id: 'old', source: 'external_cli', name: 'Agent', status: 'success',
    arguments: { description: 'Old worker', prompt: 'Inspect source' },
    result_preview: 'Async agent launched successfully. agentId: old-child',
  }} />)
  fireEvent.click(screen.getByRole('button', { name: 'Old worker Unknown status' }))
  expect(receiptDialog().getByText('此记录只有派发回执，子代理的最终状态未知。')).toBeVisible()
  expect(receiptDialog().queryByText(/Running|Completed|Async agent launched/)).not.toBeInTheDocument()
  expect(screen.queryByRole('button', { name: 'Old worker completed' })).not.toBeInTheDocument()
})

it('keeps dispatch placeholders out of the timeline before and after admission', () => {
  const toolCall: ToolCallRecord = {
    id: 'task', source: 'native', name: 'task', status: 'running',
    arguments: JSON.stringify({ context: '共享约束', tasks: [
      { name: '审查前端', agent: 'reviewer', task: '检查卡片', solutionSpace: '只读仓库' },
      { task: '检查协议', solutionSpace: '修改测试' },
    ] }),
  }
  const { rerender } = render(<ToolCallBlock toolCall={toolCall} />)
  expect(screen.queryByRole('button')).not.toBeInTheDocument()
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  rerender(<ToolCallBlock toolCall={{ ...toolCall, status: 'success',
    structured_content: { agents: [{ agentId: 'reviewer', name: '审查前端' }] } }} />)
  expect(screen.queryByRole('button')).not.toBeInTheDocument()
})

it('keeps both agents live after asynchronous task admission and displays their results', () => {
  const task: ToolCallRecord = {
    id: 'call', source: 'native', name: 'task', status: 'success',
    arguments: { context: 'Shared', tasks: [
      { name: 'Alpha', task: 'Inspect A', solutionSpace: 'A' },
      { name: 'Beta', task: 'Inspect B', solutionSpace: 'B' },
    ] },
    result_preview: 'Two agents scheduled',
    structured_content: { agents: [
      { agentId: 'alpha', jobId: 'job-alpha', agent: 'reviewer', name: 'Alpha' },
      { agentId: 'beta', jobId: 'job-beta', agent: 'reviewer', name: 'Beta' },
    ] },
  }
  const event = { parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: 'call', depth: 1 }
  const first = mergeSubagentProgress(task, { ...event, taskId: 'alpha', name: 'Alpha', status: 'running', steps: ['read A'], preview: 'Checking A' })
  const second = mergeSubagentProgress(first, { ...event, taskId: 'beta', name: 'Beta', status: 'running', steps: ['read B'], preview: 'Checking B' })
  expect(second.status).toBe('success')
  expect(second.result_preview).toBe('Two agents scheduled')
  const { rerender } = render(<ToolCallBlock toolCall={second} />)
  expect(screen.getByRole('button', { name: 'Alpha started working' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'Beta started working' })).toBeVisible()
  fireEvent.click(screen.getByRole('button', { name: 'Alpha started working' }))
  expect(screen.getByText('read A')).toBeVisible()
  expect(screen.getByText('Checking A')).toBeVisible()
  expect(screen.getByText('read B')).toBeVisible()
  expect(screen.getByText('Checking B')).toBeVisible()
  expect(screen.getByText('任务: job-alpha')).toBeVisible()
  expect(screen.getByText('任务: job-beta')).toBeVisible()

  const completed = mergeSubagentProgress(second, { ...event, taskId: 'alpha', name: 'Alpha', status: 'completed', preview: 'Alpha result' })
  rerender(<ToolCallBlock toolCall={completed} />)
  expect(screen.getByRole('button', { name: 'Beta started working' })).toBeVisible()
  expect(receiptDialog().getByText('Completed')).toBeVisible()
  expect(screen.getByText('Alpha result')).toBeVisible()
  expect(screen.getByText('Checking B')).toBeVisible()
})

it('keeps progress visible if it arrives before the task receipt', () => {
  const pending: ToolCallRecord = { id: 'call', source: 'native', name: 'task', status: 'running' }
  const progress = mergeSubagentProgress(pending, {
    parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: 'call',
    taskId: 'worker', name: 'Worker', depth: 1, status: 'running', preview: 'Inspecting',
  })
  const { rerender } = render(<ToolCallBlock toolCall={progress} />)
  expect(screen.getByRole('button', { name: 'Worker started working' })).toBeVisible()
  fireEvent.click(screen.getByRole('button', { name: 'Worker started working' }))
  expect(receiptDialog().getByText('Worker')).toBeVisible()
  expect(screen.getByText('Inspecting')).toBeVisible()
  const admitted = mergeToolRecord(progress, { ...pending, status: 'success', result_preview: 'Spawned',
    structured_content: { agents: [{ agentId: 'worker', jobId: 'job-worker', name: 'Worker' }] } })
  rerender(<ToolCallBlock toolCall={admitted} />)
  expect(screen.getByText('Inspecting')).toBeVisible()
  expect(screen.getByText('任务: job-worker')).toBeVisible()
})

it('keeps queued children out of the timeline until they start', () => {
  const call: ToolCallRecord = { id: 'call', source: 'native', name: 'native__task', status: 'success' }
  const progress = mergeSubagentProgress(call, {
    parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: 'call',
    taskId: 'queued', name: 'Queued worker', depth: 1, status: 'pending',
  })
  render(<ToolCallBlock toolCall={progress} />)
  expect(screen.queryByRole('button')).not.toBeInTheDocument()
  expect(screen.queryByText(/Queued worker|等待运行/)).not.toBeInTheDocument()
})

it('distinguishes failed and aborted children from successful scheduling', () => {
  render(<ToolCallBlock toolCall={{ id: 'task', source: 'native', name: 'task', status: 'success',
    structured_content: { agents: [{ agentId: 'a', name: 'First' }, { agentId: 'b', name: 'Second' }],
      subagentProgressByTask: {
        a: { status: 'failed', preview: 'Child error' },
        b: { status: 'aborted', preview: 'Cancelled work' },
      } },
  }} />)
  expect(screen.getByRole('button', { name: 'First failed' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'Second was interrupted' })).toBeVisible()
  fireEvent.click(screen.getByRole('button', { name: 'First failed' }))
  expect(receiptDialog().getByText('Failed')).toBeVisible()
  expect(receiptDialog().getByText('Cancelled')).toBeVisible()
  expect(receiptDialog().getByText('Child error')).toBeVisible()
  expect(receiptDialog().getByText('Cancelled work')).toBeVisible()
})

it('restores mixed inline and background results after reload without regressing on late events', () => {
  const persisted: ToolCallRecord = {
    id: 'call', source: 'native', name: 'task', status: 'success',
    arguments: { tasks: [{ task: 'Inline work' }, { task: 'Background work' }, { task: 'Cancelled work' }] },
    structured_content: {
      agents: [
        { agentId: 'inline', name: 'Inline' },
        { agentId: 'background', name: 'Background', jobId: 'job-background' },
        { agentId: 'cancelled', name: 'Stopped worker', jobId: 'job-cancelled' },
      ],
      subagentProgressByTask: {
        inline: { taskId: 'inline', name: 'Inline', status: 'completed', preview: 'Inline final output' },
        background: { taskId: 'background', name: 'Background', status: 'failed', preview: 'Background failure' },
        cancelled: { taskId: 'cancelled', name: 'Stopped worker', status: 'aborted', preview: 'Cancelled by caller' },
      },
    },
  }
  const reloaded = JSON.parse(JSON.stringify(persisted)) as ToolCallRecord
  const { rerender } = render(<ToolCallBlock toolCall={reloaded} />)
  expect(screen.getByRole('button', { name: 'Inline completed' })).toBeVisible()
  const disclosure = screen.getByRole('button', { name: 'Inline completed' })
  expect(disclosure).toHaveAttribute('aria-haspopup', 'dialog')
  fireEvent.click(disclosure)
  expect(screen.getByRole('dialog')).toBeVisible()
  expect(disclosure).not.toHaveAttribute('aria-expanded')
  expect(receiptDialog().getByText('Completed')).toBeVisible()
  expect(receiptDialog().getByText('Failed')).toBeVisible()
  expect(receiptDialog().getByText('Cancelled')).toBeVisible()
  expect(screen.getByText('Inline final output')).toBeVisible()
  expect(receiptDialog().getByText('Background failure')).toBeVisible()
  expect(receiptDialog().getByText('Cancelled by caller')).toBeVisible()
  expect(screen.getByText('任务: job-background')).toBeVisible()
  expect(screen.getByText('任务: job-cancelled')).toBeVisible()

  const stale = mergeSubagentProgress(reloaded, {
    parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: 'call',
    taskId: 'inline', name: 'Inline', depth: 1, status: 'running', preview: 'Stale output',
  })
  rerender(<ToolCallBlock toolCall={stale} />)
  expect(screen.getByRole('button', { name: 'Inline completed' })).toBeVisible()
  expect(screen.getByText('Inline final output')).toBeVisible()
  expect(screen.queryByText('Stale output')).toBeNull()
  expect(receiptDialog().getByText('Background failure')).toBeVisible()
})

it('merges receipt snapshots per child while retaining newer live progress and terminal results', () => {
  const call: ToolCallRecord = { id: 'call', source: 'native', name: 'task', status: 'running' }
  const event = { parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: 'call', depth: 1 }
  const first = mergeSubagentProgress(call, { ...event, taskId: 'a', name: 'A', status: 'completed', preview: 'A final' })
  const both = mergeSubagentProgress(first, { ...event, taskId: 'b', name: 'B', status: 'running', preview: 'B working' })
  const receipt = mergeToolRecord(both, {
    ...call, status: 'success',
    structured_content: {
      agents: [{ agentId: 'a', name: 'A' }, { agentId: 'b', name: 'B', jobId: 'job-b' }],
      subagentProgressByTask: {
        a: { status: 'pending', preview: 'A stale' },
        b: { status: 'pending', preview: 'B stale' },
      },
    },
  })
  const { rerender } = render(<ToolCallBlock toolCall={receipt} />)
  expect(screen.getByRole('button', { name: 'B started working' })).toBeVisible()
  fireEvent.click(screen.getByRole('button', { name: 'A completed' }))
  expect(receiptDialog().getByText('Completed')).toBeVisible()
  expect(screen.getByText('A final')).toBeVisible()
  expect(screen.getByText('B working')).toBeVisible()
  expect(screen.queryByText('A stale')).toBeNull()
  expect(screen.queryByText('B stale')).toBeNull()

  const finalReceipt = mergeToolRecord(receipt, {
    ...call, status: 'success',
    structured_content: {
      agents: [{ agentId: 'a', name: 'A' }, { agentId: 'b', name: 'B', jobId: 'job-b' }],
      subagentProgressByTask: {
        a: { status: 'completed', preview: 'A stale terminal snapshot' },
        b: { status: 'completed', preview: 'B final' },
      },
    },
  })
  rerender(<ToolCallBlock toolCall={finalReceipt} />)
  expect(screen.getByRole('button', { name: 'A completed' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'B completed' })).toBeVisible()
  expect(screen.getByText('A final')).toBeVisible()
  expect(screen.queryByText('A stale terminal snapshot')).toBeNull()
  expect(screen.getByText('B final')).toBeVisible()
})

it('hides a batch rejected before any subagent started', () => {
  const { container } = render(<ToolCallBlock toolCall={{ id: 'task', source: 'native', name: 'task', status: 'error', arguments: { tasks: [{ name: '调查', task: 'Read package.json', solutionSpace: 'Read only' }] }, error: 'Task rejected' }} />)
  expect(screen.queryByRole('button', { name: /调查/ })).toBeNull()
  expect(screen.queryByText('Task rejected')).toBeNull()
  expect(container.querySelector('.kv-agent-events')).toBeNull()
})

it('shows individual failures without duplicating them or exposing the raw task receipt', () => {
  const structured = {
    agents: [{ agentId: 'inline', name: 'Inline' }, { agentId: 'background', name: 'Background' }],
    subagentProgressByTask: { inline: { status: 'failed' }, background: { status: 'running' } },
  }
  const tool: ToolCallRecord = {
    id: 'mixed', source: 'native', name: 'task', status: 'error',
    error: '<task-result>Worker failed</task-result> Spawned 1 background agent.',
    structured_content: structured,
  }
  const { rerender } = render(<ToolCallBlock toolCall={tool} />)
  expect(screen.getByRole('button', { name: 'Inline failed' })).toBeVisible()
  expect(screen.getByRole('button', { name: 'Background started working' })).toBeVisible()
  expect(screen.queryByText(/<task-result>/)).not.toBeInTheDocument()

  rerender(<ToolCallBlock toolCall={{ ...tool, structured_content: {
    ...structured, timelineAgentIds: ['inline', 'background'],
  } }} />)
  expect(screen.queryByRole('button')).not.toBeInTheDocument()
  expect(screen.queryByText(/<task-result>/)).not.toBeInTheDocument()
})

it('shows a recovered interruption alongside the existing started timeline', () => {
  const stored: ToolCallRecord = { id: 'call', source: 'native', name: 'task', status: 'success',
    structured_content: {
      timelineAgentIds: ['interrupted', 'finished'],
      agents: [{ agentId: 'interrupted', name: 'Interrupted' }, { agentId: 'finished', name: 'Finished' }],
      subagentProgressByTask: {
        interrupted: { status: 'aborted', interruptedByRestart: true, preview: 'Partial result' },
        finished: { status: 'completed', preview: 'Final result' },
      },
    },
  }
  render(<ToolCallBlock toolCall={stored} />)
  expect(screen.getByRole('button', { name: 'Interrupted was interrupted' })).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Finished completed' })).not.toBeInTheDocument()
})

it('renders mixed inline results once while keeping rich asynchronous progress and current context separate', () => {
  render(<ToolCallBlock toolCall={{ id: 'mixed', source: 'native', name: 'task', status: 'success', structured_content: {
    agents: [{ agentId: 'inline', name: 'Inline', jobId: 'job-inline' }, { agentId: 'async', name: 'Background', jobId: 'job-async' }],
    results: [{ id: 'job-inline', agentId: 'inline', status: 'completed', result: 'Complete inline result' }],
    subagentProgressByTask: { inline: { status: 'completed', preview: 'Duplicate preview' }, async: { status: 'running', model: 'provider/model', requests: 3, toolCount: 7, tokens: 10000, contextTokens: 2000, contextWindow: 32000, durationMs: 1500, stage: 'Inspecting source', currentToolIntent: 'Read registry' } },
  } }} />)
  expect(screen.getByRole('button', { name: 'Background started working' })).toBeVisible()
  fireEvent.click(screen.getByRole('button', { name: 'Inline completed' }))
  expect(screen.getAllByText('Complete inline result')).toHaveLength(1)
  expect(screen.queryByText('Duplicate preview')).not.toBeInTheDocument()
  expect(screen.getByText(/10,000 累计 token · 上下文 2,000 \/ 32,000/)).toBeVisible()
  expect(receiptDialog().getByText('Read registry')).toBeVisible()
})

it('keeps every agent visible and in dispatch order as statuses change', () => {
  const agents = Array.from({ length: 6 }, (_, index) => ({ agentId: `a${index}`, name: `Agent ${index}` }))
  const final = Object.fromEntries(agents.map((agent, index) => [agent.agentId, { status: index === 5 ? 'failed' : 'completed', preview: `Output ${index}`, durationMs: index * 100 }]))
  const view = render(<ToolCallBlock toolCall={{ id: 'task', source: 'native', name: 'task', status: 'success', structured_content: { agents, subagentProgressByTask: final } }} />)
  expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual([
    'Agent 0 completed', 'Agent 1 completed', 'Agent 2 completed', 'Agent 3 completed', 'Agent 4 completed', 'Agent 5 failed',
  ])
  view.rerender(<ToolCallBlock toolCall={{ id: 'task', source: 'native', name: 'task', status: 'success', structured_content: { agents, subagentProgressByTask: Object.fromEntries(agents.map(agent => [agent.agentId, { status: 'running' }])) } }} />)
  expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual(agents.map(agent => `${agent.name} started working`))
})

it('isolates generations and admitted child runs while retaining richer metrics through receipt merges', () => {
  const tool: ToolCallRecord = { id: 'task', source: 'native', name: 'task', status: 'success' }
  const event = { parentConversationId: 'root', parentRunId: 'parent', parentToolCallId: 'task', taskId: 'worker', name: 'Worker', depth: 1, generation: 1, childRunId: 'first' }
  const first = mergeSubagentProgress(tool, { ...event, status: 'completed', preview: 'First output', progress: { requests: 2, contextTokens: 100 } })
  const next = mergeSubagentProgress(first, { ...event, generation: 2, childRunId: 'second', status: 'running', preview: 'Current output', progress: { requests: 1, contextTokens: 50 } })
  expect(mergeSubagentProgress(next, { ...event, status: 'completed', preview: 'Late old output' })).toBe(next)
  expect(mergeSubagentProgress(next, { ...event, generation: 2, childRunId: 'other', status: 'running', preview: 'Wrong run' })).toBe(next)
  const receipt = mergeToolRecord(next, { ...tool, structured_content: { agents: [{ agentId: 'worker', name: 'Worker' }], subagentProgressByTask: { worker: { generation: 1, status: 'completed', preview: 'Old receipt' } } } })
  render(<ToolCallBlock toolCall={receipt} />)
  fireEvent.click(screen.getByRole('button', { name: 'Worker started working' }))
  expect(screen.getByText('Current output')).toBeVisible()
  expect(screen.getByText(/1 请求 · 上下文 50/)).toBeVisible()
  expect(screen.queryByText('First output')).not.toBeInTheDocument()
  expect(screen.queryByText('Old receipt')).not.toBeInTheDocument()
})
