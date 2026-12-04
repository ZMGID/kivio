import type { ReactNode } from 'react'
import { Play, Plus, Trash2 } from 'lucide-react'
import { Button, IconButton } from '../../components/Button'
import { FieldBlock, Input, KeyBadge, Select, TextArea, Toggle } from '../../settings/public/controls'
import { useLang, useT } from '../../components/i18n'
import { catalogEntry } from './nodeCatalog'
import { AgentInspector } from './AgentInspector'
import {
  AGENT_SLOTS,
  agentSlotLabel,
  isAgentSlotRequired,
  isSlotEdge,
  slotAllowsMany,
  slotForNodeType,
} from './agentModel'
import {
  MAX_SWITCH_CASES,
  type AgentSlot,
  type Automation,
  type ClipboardOp,
  type CommandData,
  type FileOp,
  type FlowNode,
  type IfOp,
  type SetField,
  type SwitchCase,
} from '../../api/automationContracts'
import { isAttachmentType } from './nodeSemantics'

function InspectorSection({ title, children }: { title: string, children: ReactNode }) {
  return (
    <section className="kv-automation-inspector-section">
      <h3>{title}</h3>
      {children}
    </section>
  )
}

export function NodeInspector({
  node,
  graph,
  onChange,
  onSelectNode,
  onAddAgentSlot,
  onExecuteStep,
  running,
  lastOutput,
}: {
  node: FlowNode
  graph?: Automation
  onChange: (next: FlowNode) => void
  onSelectNode?: (nodeId: string) => void
  onAddAgentSlot?: (agentId: string, slot: AgentSlot) => void
  onExecuteStep?: () => void
  running?: boolean
  lastOutput?: string
}) {
  const t = useT()
  const english = useLang() === 'en'
  const say = (zh: string, en: string) => (english ? en : zh)
  const entry = catalogEntry(node.type)
  const patchData = (data: FlowNode['data']) => onChange({ ...node, data })
  const slot = slotForNodeType(node.type)
  const usesTemplates = node.type === 'action.notify'
    || node.type === 'action.http'
    || node.type === 'action.set'
    || node.type === 'action.clipboard'
    || node.type === 'action.file'
    || node.type === 'action.command'
    || node.type === 'logic.if'
    || node.type === 'logic.switch'
  const hasParams = node.type === 'trigger.schedule'
    || node.type === 'trigger.hotkey'
    || node.type === 'action.notify'
    || node.type === 'action.http'
    || node.type === 'logic.if'
    || node.type === 'logic.switch'
    || node.type === 'action.set'
    || node.type === 'logic.delay'
    || node.type === 'action.clipboard'
    || node.type === 'action.file'
    || node.type === 'action.command'
  const setFields: SetField[] = node.data.set?.fields?.length
    ? node.data.set.fields
    : [{ key: '', value: '' }]
  const patchSetFields = (fields: SetField[]) => patchData({ ...node.data, set: { fields } })
  const command: CommandData = {
    command: node.data.command?.command ?? '',
    cwd: node.data.command?.cwd ?? '',
    timeoutSeconds: node.data.command?.timeoutSeconds ?? 30,
    continueOnFail: node.data.command?.continueOnFail ?? false,
  }
  const patchCommand = (next: Partial<CommandData>) =>
    patchData({ ...node.data, command: { ...command, ...next } })
  const switchCases: SwitchCase[] = node.data.switch?.cases?.length
    ? node.data.switch.cases
    : [{ id: '1', op: 'equals', value: '' }]
  const patchSwitchCases = (cases: SwitchCase[]) =>
    patchData({ ...node.data, switch: { cases } })
  const ifOpOptions = [
    { value: 'contains', label: t.chatAutomationIfContains },
    { value: 'equals', label: t.chatAutomationIfEquals },
    { value: 'notEmpty', label: t.chatAutomationIfNotEmpty },
  ]
  const hotkeyKeys = (node.data.hotkey?.accelerator ?? '')
    .split('+')
    .map((key) => key.trim())
    .filter(Boolean)

  return (
    <div className="kv-automation-inspector">
      {entry ? (
        <p className="kv-automation-inspector-lead">{entry.hint(t)}</p>
      ) : null}

      <InspectorSection title={t.chatAutomationNodeName}>
        <Input
          value={node.data.label}
          placeholder={entry?.label(t) ?? ''}
          onChange={(label) => patchData({ ...node.data, label })}
        />
      </InspectorSection>

      {node.type === 'action.agent' ? (
        <InspectorSection title={say('能力插槽', 'Agent slots')}>
          <p className="kv-automation-inspector-note">{t.chatAutomationAgentSlotsHint}</p>
          {graph ? (
            <div className="kv-automation-agent-slot-list">
              {AGENT_SLOTS.map((slotId) => {
                const connectedEdges = graph.edges.filter(
                  (edge) => edge.target === node.id && isSlotEdge(edge) && edge.targetHandle === slotId,
                )
                const connectedNodes = connectedEdges
                  .map((edge) => graph.nodes.find((item) => item.id === edge.source))
                  .filter((item): item is FlowNode => Boolean(item))
                const required = isAgentSlotRequired(slotId)
                const canAddMore = connectedNodes.length === 0 || slotAllowsMany(slotId)
                return (
                  <div key={slotId} className="kv-automation-agent-slot-row">
                    <div className="kv-automation-agent-slot-info">
                      <span
                        className={`kv-automation-agent-slot-dot ${connectedNodes.length ? 'is-filled' : required ? 'is-missing' : ''}`.trim()}
                        aria-hidden
                      />
                      <span className="truncate font-medium">
                        {agentSlotLabel(slotId, t)}
                        {required ? <span className="kv-automation-slot-req">*</span> : null}
                      </span>
                      {connectedNodes.length > 0 ? (
                        <span className="kv-automation-node-pill">{connectedNodes.length}</span>
                      ) : null}
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      {connectedNodes[0] && onSelectNode ? (
                        <Button size="sm" variant="ghost" onClick={() => onSelectNode(connectedNodes[0].id)}>
                          {say('配置', 'Edit')}
                        </Button>
                      ) : null}
                      {canAddMore && onAddAgentSlot ? (
                        <IconButton
                          size="xs"
                          variant="ghost"
                          label={`${say('添加', 'Add')} ${agentSlotLabel(slotId, t)}`}
                          onClick={() => onAddAgentSlot(node.id, slotId)}
                        >
                          <Plus size={12} />
                        </IconButton>
                      ) : null}
                    </div>
                  </div>
                )
              })}
            </div>
          ) : null}
        </InspectorSection>
      ) : null}

      {slot ? (
        <AgentInspector
          node={node}
          graph={graph}
          onChange={onChange}
          slot={slot}
        />
      ) : null}

      {hasParams ? (
        <InspectorSection title={t.chatAutomationSectionParams}>
          {node.type === 'trigger.schedule' ? (
            <>
              <FieldBlock label={t.chatAutomationScheduleKind}>
                <Select
                  value={node.data.schedule?.kind ?? 'daily'}
                  onChange={(kindValue) =>
                    patchData({
                      ...node.data,
                      schedule: {
                        kind: kindValue as 'daily' | 'weekdays' | 'interval',
                        hour: node.data.schedule?.hour ?? 9,
                        minute: node.data.schedule?.minute ?? 0,
                        intervalMinutes: node.data.schedule?.intervalMinutes ?? 60,
                      },
                    })
                  }
                  options={[
                    { value: 'daily', label: t.chatAutomationScheduleDaily },
                    { value: 'weekdays', label: t.chatAutomationScheduleWeekdays },
                    { value: 'interval', label: t.chatAutomationScheduleInterval },
                  ]}
                />
              </FieldBlock>
              {node.data.schedule?.kind === 'interval' ? (
                <FieldBlock label={t.chatAutomationScheduleEvery}>
                  <Input
                    type="number"
                    min={1}
                    max={1440}
                    value={String(node.data.schedule.intervalMinutes)}
                    onChange={(value) =>
                      patchData({
                        ...node.data,
                        schedule: {
                          ...node.data.schedule!,
                          intervalMinutes: Math.min(1440, Math.max(1, Number(value) || 60)),
                        },
                      })
                    }
                  />
                </FieldBlock>
              ) : (
                <FieldBlock label={t.chatAutomationScheduleTime}>
                  <div className="kv-automation-time">
                    <Input
                      type="number"
                      min={0}
                      max={23}
                      aria-label={say('小时', 'Hour')}
                      value={String(node.data.schedule?.hour ?? 9)}
                      onChange={(value) =>
                        patchData({
                          ...node.data,
                          schedule: {
                            kind: node.data.schedule?.kind ?? 'daily',
                            hour: Math.min(23, Math.max(0, Number(value) || 0)),
                            minute: node.data.schedule?.minute ?? 0,
                            intervalMinutes: node.data.schedule?.intervalMinutes ?? 60,
                          },
                        })
                      }
                    />
                    <span className="kv-automation-time-sep">:</span>
                    <Input
                      type="number"
                      min={0}
                      max={59}
                      aria-label={say('分钟', 'Minute')}
                      value={String(node.data.schedule?.minute ?? 0)}
                      onChange={(value) =>
                        patchData({
                          ...node.data,
                          schedule: {
                            kind: node.data.schedule?.kind ?? 'daily',
                            hour: node.data.schedule?.hour ?? 9,
                            minute: Math.min(59, Math.max(0, Number(value) || 0)),
                            intervalMinutes: node.data.schedule?.intervalMinutes ?? 60,
                          },
                        })
                      }
                    />
                  </div>
                </FieldBlock>
              )}
            </>
          ) : null}

          {node.type === 'trigger.hotkey' ? (
            <FieldBlock label={t.chatAutomationHotkey}>
              <Input
                mono
                value={node.data.hotkey?.accelerator ?? ''}
                placeholder="Control+Shift+A"
                onChange={(accelerator) =>
                  patchData({ ...node.data, hotkey: { accelerator } })
                }
              />
              {hotkeyKeys.length > 0 ? (
                <div className="kv-automation-hotkey-preview" aria-hidden>
                  {hotkeyKeys.map((key, index) => (
                    <KeyBadge key={`${key}-${index}`}>{key}</KeyBadge>
                  ))}
                </div>
              ) : null}
            </FieldBlock>
          ) : null}

          {node.type === 'action.notify' ? (
            <FieldBlock label={t.chatAutomationNotifyBody}>
              <TextArea
                rows={4}
                value={node.data.notify?.body ?? ''}
                placeholder={t.chatAutomationNotifyPlaceholder}
                onChange={(body) => patchData({ ...node.data, notify: { body } })}
              />
            </FieldBlock>
          ) : null}

          {node.type === 'action.http' ? (
            <>
              <FieldBlock label={t.chatAutomationHttpMethod}>
                <Select
                  value={node.data.http?.method ?? 'GET'}
                  onChange={(method) =>
                    patchData({
                      ...node.data,
                      http: {
                        method: method as 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE',
                        url: node.data.http?.url ?? '',
                        headers: node.data.http?.headers ?? '',
                        body: node.data.http?.body ?? '',
                      },
                    })
                  }
                  options={['GET', 'POST', 'PUT', 'PATCH', 'DELETE'].map((value) => ({ value, label: value }))}
                />
              </FieldBlock>
              <FieldBlock label={t.chatAutomationHttpUrl}>
                <Input
                  mono
                  value={node.data.http?.url ?? ''}
                  placeholder="https://example.com/hook"
                  onChange={(url) =>
                    patchData({
                      ...node.data,
                      http: {
                        method: node.data.http?.method ?? 'GET',
                        url,
                        headers: node.data.http?.headers ?? '',
                        body: node.data.http?.body ?? '',
                      },
                    })
                  }
                />
              </FieldBlock>
              <FieldBlock label={t.chatAutomationHttpHeaders}>
                <TextArea
                  mono
                  rows={3}
                  value={node.data.http?.headers ?? ''}
                  placeholder={'Authorization: Bearer …\nAccept: application/json'}
                  onChange={(headers) =>
                    patchData({
                      ...node.data,
                      http: {
                        method: node.data.http?.method ?? 'GET',
                        url: node.data.http?.url ?? '',
                        headers,
                        body: node.data.http?.body ?? '',
                      },
                    })
                  }
                />
              </FieldBlock>
              {(node.data.http?.method ?? 'GET') !== 'GET' ? (
                <FieldBlock label={t.chatAutomationHttpBody}>
                  <TextArea
                    mono
                    rows={4}
                    value={node.data.http?.body ?? ''}
                    placeholder='{"text":"{{output}}"}'
                    onChange={(body) =>
                      patchData({
                        ...node.data,
                        http: {
                          method: node.data.http?.method ?? 'POST',
                          url: node.data.http?.url ?? '',
                          headers: node.data.http?.headers ?? '',
                          body,
                        },
                      })
                    }
                  />
                </FieldBlock>
              ) : null}
            </>
          ) : null}

          {node.type === 'logic.if' ? (
            <>
              <FieldBlock label={t.chatAutomationIfOp}>
                <Select
                  value={node.data.if?.op ?? 'contains'}
                  onChange={(op) =>
                    patchData({
                      ...node.data,
                      if: { op: op as IfOp, value: node.data.if?.value ?? '' },
                    })
                  }
                  options={ifOpOptions}
                />
              </FieldBlock>
              {(node.data.if?.op ?? 'contains') !== 'notEmpty' ? (
                <FieldBlock label={t.chatAutomationIfValue}>
                  <Input
                    value={node.data.if?.value ?? ''}
                    onChange={(value) =>
                      patchData({
                        ...node.data,
                        if: { op: node.data.if?.op ?? 'contains', value },
                      })
                    }
                  />
                </FieldBlock>
              ) : null}
            </>
          ) : null}

          {node.type === 'logic.switch' ? (
            <FieldBlock label={t.chatAutomationSwitchCases}>
              <div className="flex flex-col gap-2.5">
                {switchCases.map((item, index) => (
                  <div key={item.id} className="kv-automation-subcard">
                    <div className="kv-automation-subcard-head">
                      <span className="kv-automation-inspector-kicker">{t.chatAutomationSwitchCase} {item.id}</span>
                      {switchCases.length > 1 ? (
                        <IconButton
                          size="xs"
                          variant="danger"
                          label={t.chatDelete}
                          onClick={() => patchSwitchCases(switchCases.filter((_, i) => i !== index))}
                        >
                          <Trash2 size={12} />
                        </IconButton>
                      ) : null}
                    </div>
                    <Select
                      value={item.op}
                      onChange={(op) =>
                        patchSwitchCases(switchCases.map((row, i) =>
                          i === index ? { ...row, op: op as IfOp } : row,
                        ))
                      }
                      options={ifOpOptions}
                    />
                    {item.op !== 'notEmpty' ? (
                      <Input
                        value={item.value}
                        placeholder={t.chatAutomationIfValue}
                        onChange={(value) =>
                          patchSwitchCases(switchCases.map((row, i) =>
                            i === index ? { ...row, value } : row,
                          ))
                        }
                      />
                    ) : null}
                  </div>
                ))}
                {switchCases.length < MAX_SWITCH_CASES ? (
                  <Button
                    size="sm"
                    fullWidth
                    onClick={() => {
                      const used = new Set(switchCases.map((row) => row.id))
                      let n = 1
                      while (used.has(String(n))) n += 1
                      patchSwitchCases([...switchCases, { id: String(n), op: 'equals', value: '' }])
                    }}
                  >
                    <Plus size={13} />
                    {t.chatAutomationSwitchAddCase}
                  </Button>
                ) : null}
                <p className="kv-automation-inspector-note">{t.chatAutomationSwitchDefaultHint}</p>
              </div>
            </FieldBlock>
          ) : null}

          {node.type === 'action.set' ? (
            <FieldBlock label={t.chatAutomationSetFields}>
              <div className="flex flex-col gap-2.5">
                {setFields.map((field, index) => (
                  <div key={index} className="kv-automation-subcard">
                    <div className="kv-automation-subcard-head">
                      <span className="kv-automation-inspector-kicker">#{index + 1}</span>
                      {setFields.length > 1 ? (
                        <IconButton
                          size="xs"
                          variant="danger"
                          label={t.chatDelete}
                          onClick={() => patchSetFields(setFields.filter((_, i) => i !== index))}
                        >
                          <Trash2 size={12} />
                        </IconButton>
                      ) : null}
                    </div>
                    <Input
                      mono
                      value={field.key}
                      placeholder={t.chatAutomationSetKey}
                      onChange={(key) =>
                        patchSetFields(setFields.map((item, i) =>
                          i === index ? { ...item, key } : item,
                        ))
                      }
                    />
                    <Input
                      value={field.value}
                      placeholder={t.chatAutomationSetValue}
                      onChange={(value) =>
                        patchSetFields(setFields.map((item, i) =>
                          i === index ? { ...item, value } : item,
                        ))
                      }
                    />
                  </div>
                ))}
                <Button size="sm" fullWidth onClick={() => patchSetFields([...setFields, { key: '', value: '' }])}>
                  <Plus size={13} />
                  {t.chatAutomationSetAdd}
                </Button>
              </div>
            </FieldBlock>
          ) : null}

          {node.type === 'logic.delay' ? (
            <FieldBlock label={t.chatAutomationDelaySeconds}>
              <Input
                type="number"
                min={1}
                max={600}
                value={String(node.data.delay?.seconds ?? 5)}
                onChange={(value) =>
                  patchData({
                    ...node.data,
                    delay: {
                      seconds: Math.min(600, Math.max(1, Number(value) || 1)),
                    },
                  })
                }
              />
            </FieldBlock>
          ) : null}

          {node.type === 'action.clipboard' ? (
            <>
              <FieldBlock label={t.chatAutomationClipboardOp}>
                <Select
                  value={node.data.clipboard?.op ?? 'copy'}
                  onChange={(op) =>
                    patchData({
                      ...node.data,
                      clipboard: {
                        op: op as ClipboardOp,
                        text: node.data.clipboard?.text ?? '',
                      },
                    })
                  }
                  options={[
                    { value: 'copy', label: t.chatAutomationClipboardCopy },
                    { value: 'read', label: t.chatAutomationClipboardRead },
                  ]}
                />
              </FieldBlock>
              {(node.data.clipboard?.op ?? 'copy') === 'copy' ? (
                <FieldBlock label={t.chatAutomationClipboardText}>
                  <TextArea
                    rows={4}
                    value={node.data.clipboard?.text ?? ''}
                    onChange={(text) =>
                      patchData({
                        ...node.data,
                        clipboard: {
                          op: node.data.clipboard?.op ?? 'copy',
                          text,
                        },
                      })
                    }
                  />
                </FieldBlock>
              ) : null}
            </>
          ) : null}

          {node.type === 'action.file' ? (
            <>
              <FieldBlock label={t.chatAutomationFileOp}>
                <Select
                  value={node.data.file?.op ?? 'write'}
                  onChange={(op) =>
                    patchData({
                      ...node.data,
                      file: {
                        op: op as FileOp,
                        path: node.data.file?.path ?? '',
                        content: node.data.file?.content ?? '',
                      },
                    })
                  }
                  options={[
                    { value: 'read', label: t.chatAutomationFileRead },
                    { value: 'write', label: t.chatAutomationFileWrite },
                  ]}
                />
              </FieldBlock>
              <FieldBlock label={t.chatAutomationFilePath}>
                <Input
                  mono
                  value={node.data.file?.path ?? ''}
                  onChange={(path) =>
                    patchData({
                      ...node.data,
                      file: {
                        op: node.data.file?.op ?? 'write',
                        path,
                        content: node.data.file?.content ?? '',
                      },
                    })
                  }
                />
              </FieldBlock>
              {(node.data.file?.op ?? 'write') === 'write' ? (
                <FieldBlock label={t.chatAutomationFileContent}>
                  <TextArea
                    rows={4}
                    value={node.data.file?.content ?? ''}
                    onChange={(content) =>
                      patchData({
                        ...node.data,
                        file: {
                          op: node.data.file?.op ?? 'write',
                          path: node.data.file?.path ?? '',
                          content,
                        },
                      })
                    }
                  />
                </FieldBlock>
              ) : null}
            </>
          ) : null}

          {node.type === 'action.command' ? (
            <>
              <p className="kv-automation-inspector-note">{t.chatAutomationCommandRunHint}</p>
              <FieldBlock label={t.chatAutomationCommand}>
                <TextArea
                  mono
                  rows={5}
                  placeholder={t.chatAutomationCommandPlaceholder}
                  value={command.command}
                  onChange={(value) => patchCommand({ command: value })}
                />
              </FieldBlock>
              <FieldBlock label={t.chatAutomationCommandCwd}>
                <Input
                  mono
                  placeholder={t.chatAutomationCommandCwdPlaceholder}
                  value={command.cwd ?? ''}
                  onChange={(cwd) => patchCommand({ cwd })}
                />
              </FieldBlock>
              <FieldBlock label={t.chatAutomationCommandTimeout}>
                <Input
                  type="number"
                  min={1}
                  max={300}
                  value={String(command.timeoutSeconds ?? 30)}
                  onChange={(value) =>
                    patchCommand({
                      timeoutSeconds: Math.min(300, Math.max(1, Number(value) || 30)),
                    })
                  }
                />
              </FieldBlock>
              <div className="kv-automation-inspector-toggle">
                <span>{t.chatAutomationCommandContinueOnFail}</span>
                <Toggle
                  checked={command.continueOnFail ?? false}
                  onChange={(continueOnFail) => patchCommand({ continueOnFail })}
                  ariaLabel={t.chatAutomationCommandContinueOnFail}
                />
              </div>
            </>
          ) : null}

          {usesTemplates ? (
            <p className="kv-automation-inspector-note">{t.chatAutomationVarsHint}</p>
          ) : null}
        </InspectorSection>
      ) : null}

      <InspectorSection title={t.chatAutomationSectionRun}>
        <div className="kv-automation-inspector-toggle">
          <span>{node.data.disabled ? t.chatAutomationNodeSkipped : t.chatAutomationNodeActive}</span>
          <Toggle
            checked={!node.data.disabled}
            onChange={(enabled) => patchData({ ...node.data, disabled: !enabled })}
            ariaLabel={t.chatAutomationNodeActive}
          />
        </div>
        {onExecuteStep && !isAttachmentType(node.type) ? (
          <Button size="sm" fullWidth onClick={onExecuteStep} disabled={running}>
            <Play size={13} />
            {t.chatAutomationExecuteStep}
          </Button>
        ) : null}
        {lastOutput ? (
          <div className="kv-automation-output">
            <div className="kv-automation-inspector-kicker">{t.chatAutomationLastOutput}</div>
            <pre className="custom-scrollbar">{lastOutput}</pre>
          </div>
        ) : null}
      </InspectorSection>

      {node.type === 'trigger.schedule' || node.type === 'trigger.hotkey' ? (
        <p className="kv-automation-inspector-foot">
          {t.chatAutomationEnableHint}
          {' '}
          {t.chatAutomationTrayOnly}
        </p>
      ) : null}
    </div>
  )
}
