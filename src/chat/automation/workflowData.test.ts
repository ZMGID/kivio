import { describe, expect, it } from 'vitest'
import { createBlankAutomation, createFlowNode, connectNodes } from './graph'
import { dataFields, insertReference, mergeValidationIssues, upstreamNodes, workflowIssues } from './workflowData'

describe('workflow data mapping', () => {
  it('limits a context slot to its owning Agent’s upstream path', () => {
    const trigger = createFlowNode('trigger.manual', { label: 'start' }, { x: 0, y: 0 })
    const agent = createFlowNode('action.agent', { label: 'agent' }, { x: 0, y: 0 })
    const context = createFlowNode('agent.context', { label: 'prompt' }, { x: 0, y: 0 })
    const sibling = createFlowNode('action.set', { label: 'other' }, { x: 0, y: 0 })
    const graph = { ...createBlankAutomation(), nodes: [trigger, agent, context, sibling], edges: [
      connectNodes(trigger.id, agent.id), connectNodes(trigger.id, sibling.id), connectNodes(context.id, agent.id, 'slot', 'context'),
    ] }
    expect(upstreamNodes(graph, context.id).map((node) => node.id)).toEqual([trigger.id])
  })

  it('uses JSON pointers for arrays, punctuation and Unicode field names', () => {
    const fields = dataFields({ '商品/规格~': [{ name: '蓝色' }] })
    expect(fields).toContainEqual({ pointer: '/商品~1规格~0/0/name', value: '蓝色' })
  })

  it('inserts a reference into a selected list field without changing other fields', () => {
    const node = createFlowNode('action.set', { label: 'set', set: { fields: [{ key: 'a', value: 'prefix ' }, { key: 'b', value: 'keep' }] } }, { x: 0, y: 0 })
    const result = insertReference(node, 'set.fields.0.value', '{{nodes.a#/json/title}}')
    expect(result.data.set?.fields).toEqual([{ key: 'a', value: 'prefix {{nodes.a#/json/title}}' }, { key: 'b', value: 'keep' }])
    expect(node.data.set?.fields[0].value).toBe('prefix ')
  })

  it('identifies missing configuration and invalid references, but skips disabled nodes', () => {
    const node = createFlowNode('action.http', { label: 'http', http: { url: '', method: 'GET', headers: '{{nodes.missing#/text}}', body: '' } }, { x: 0, y: 0 })
    const graph = { ...createBlankAutomation(), nodes: [node] }
    expect(workflowIssues(graph).filter((issue) => issue.nodeId === node.id && issue.severity === 'error')).toHaveLength(2)
    node.data.disabled = true
    expect(workflowIssues(graph).filter((issue) => issue.nodeId === node.id)).toHaveLength(0)
  })

  it('reports an Agent without a prompt or Context', () => {
    const trigger = createFlowNode('trigger.manual', { label: 'start' }, { x: 0, y: 0 })
    const agent = createFlowNode('action.agent', { label: 'agent' }, { x: 0, y: 0 })
    const graph = {
      ...createBlankAutomation(),
      nodes: [trigger, agent],
      edges: [connectNodes(trigger.id, agent.id)],
    }
    expect(workflowIssues(graph)).toContainEqual(expect.objectContaining({
      nodeId: agent.id,
      severity: 'warning',
    }))
    agent.data.agent = { prompt: 'configured' }
    expect(workflowIssues(graph).some((issue) => issue.nodeId === agent.id)).toBe(false)
  })

  it('deduplicates redundant empty-graph server errors and orders errors before warnings', () => {
    const merged = mergeValidationIssues(
      [
        { nodeId: 'n1', severity: 'warning', message: '尚未连接输入' },
        { severity: 'error', message: '添加并启用一个触发器' },
      ],
      [
        { severity: 'error', message: '自动化中没有节点' },
        { severity: 'error', message: '至少需要一个触发器' },
        { nodeId: 'n2', severity: 'error', message: '填写请求地址' },
      ],
    )
    expect(merged).toEqual([
      { severity: 'error', message: '添加并启用一个触发器' },
      { nodeId: 'n2', severity: 'error', message: '填写请求地址' },
      { nodeId: 'n1', severity: 'warning', message: '尚未连接输入' },
    ])
  })
})
