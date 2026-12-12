import { useEffect, useRef, useState } from 'react'
import { peerLinksApi, type PeerInvitationInfo, type PeerLinkSummary } from '../api/peerHandoffContracts'
import { peerSettingsApi as peers } from '../api/tauri'
import { Button } from '../components/Button'
import { notifyError } from '../components/appNoticeStore'
import { SettingRow, SettingsGroup } from './components'
import { Input, Select, TextArea } from './public/controls'

type Snapshot = Awaited<ReturnType<typeof peers.list>> & { outgoing?: PeerLinkSummary[] }
type Invitation = Awaited<ReturnType<typeof peers.invite>>

export function LinkedEnvironments({ zh }: { zh: boolean }) {
  const [open, setOpen] = useState(false)
  const [snapshot, setSnapshot] = useState<Snapshot>({ incoming: [], requests: [] })
  const [targets, setTargets] = useState<{ id: string; name: string }[]>([])
  const [thread, setThread] = useState('')
  const [repeatableTask, setRepeatableTask] = useState('')
  const [issued, setIssued] = useState<Invitation | null>(null)
  const [invitation, setInvitation] = useState('')
  const [port, setPort] = useState('')
  const [busy, setBusy] = useState(false)
  const [requestId, setRequestId] = useState('')
  const [status, setStatus] = useState('')
  const [pollFailed, setPollFailed] = useState(false)
  const [peerUrl, setPeerUrl] = useState('')
  const [peerCode, setPeerCode] = useState('')
  const [peerAccess, setPeerAccess] = useState('full_access')
  const [peerInviteAccess, setPeerInviteAccess] = useState('full_access')
  const [peerInviteIssued, setPeerInviteIssued] = useState<PeerInvitationInfo | null>(null)
  const managementSession = useRef(0)

  useEffect(() => {
    if (!open) return
    const session = managementSession.current
    void peers.targets().then(result => {
      if (session === managementSession.current) setTargets(result.targets)
    }).catch(error => {
      if (session === managementSession.current) notifyError(String(error))
    })
    return () => { managementSession.current += 1 }
  }, [open])

  useEffect(() => {
    if (!open || busy) return
    let active = true
    let timer: ReturnType<typeof setTimeout>
    async function refresh() {
      try {
        const next = await peers.list()
        if (active) {
          setSnapshot(next)
          setPollFailed(false)
          setIssued(current => current && next.incoming.some(link => link.id === current.id && !link.paired) ? current : null)
        }
      } catch {
        if (active) setPollFailed(true)
      } finally {
        if (active) timer = setTimeout(refresh, 3000)
      }
    }
    void refresh()
    return () => { active = false; clearTimeout(timer) }
  }, [open, busy])

  async function run<T>(operation: () => Promise<T>, onSuccess?: (result: T) => void) {
    const session = managementSession.current
    setBusy(true)
    setStatus('')
    try {
      const result = await operation()
      if (session === managementSession.current) onSuccess?.(result)
    } catch (error) {
      if (session === managementSession.current) notifyError(String(error))
    } finally {
      setBusy(false)
    }
  }

  const requested = snapshot.requests.find(item => item.id === requestId)
  const targetLabels: Record<string, string> = {
    agent: zh ? '代理' : 'Agent', model: zh ? '模型' : 'Model',
    provider_id: zh ? '提供商' : 'Provider', project_id: zh ? '项目 ID' : 'Project ID',
    project: zh ? '项目' : 'Project', cwd: zh ? '工作目录' : 'Working directory',
    sandbox: zh ? '权限模式' : 'Permission mode',
  }
  return <SettingsGroup title={zh ? '已连接的环境' : 'Linked environments'}>
    <SettingRow label={zh ? '跨设备任务' : 'Tasks between devices'} description={zh
      ? '通过已认证的本机端口转发连接另一台 Kivio，由接收方授权任务。'
      : 'Connect through your own authenticated local port forward. The receiving user authorizes incoming tasks.'}>
      <Button onClick={() => {
        setOpen(!open); setInvitation(''); setIssued(null); setRequestId(''); setStatus(''); setPollFailed(false)
      }}>
        {open ? (zh ? '收起' : 'Close') : (zh ? '管理连接' : 'Manage links')}
      </Button>
    </SettingRow>
    {open && <>
      {pollFailed && <p role="status" className="kv-row-desc">{zh ? '暂时无法刷新连接，正在重试。' : 'Could not refresh links. Retrying…'}</p>}
      <SettingRow label={zh ? '允许接收任务的对话' : 'Conversation for incoming tasks'} stack
        description={zh ? '对方可查询本机项目和代理目录。任务默认继承此对话的工作区与运行时，指定目标的任务会单独请求批准。邀请五分钟有效，连接一小时有效。' : 'The sender can read project and agent catalogs. Tasks inherit this workspace and runtime by default. Explicit targets require review. Invitations last five minutes and links last one hour.'}>
        <div className="flex flex-wrap gap-2">
          <Select ariaLabel={zh ? '目标对话' : 'Target conversation'} value={thread} onChange={setThread}
            options={[{ value: '', label: zh ? '选择对话' : 'Choose a conversation' }, ...targets.map(t => ({ value: t.id, label: t.name }))]} />
        </div>
        <TextArea aria-label={zh ? '预先授权的任务' : 'Preapproved task'} value={repeatableTask} onChange={setRepeatableTask}
          placeholder={zh ? '可选：填写允许对方重复运行的完整任务。其他任务逐次审阅。' : 'Optional exact task the sender can run repeatedly. Other tasks require review.'} />
        <div>
          <Button disabled={!thread || busy} onClick={() => void run(() => peers.invite(thread, repeatableTask.trim() ? repeatableTask : null), setIssued)}>
            {zh ? '生成邀请' : 'Create invitation'}
          </Button>
        </div>
      </SettingRow>
      {issued && <SettingRow label={zh ? '私人邀请' : 'Private invitation'} stack description={zh
        ? `将源设备上的回环端口通过已认证的隧道转发到本机 127.0.0.1:${issued.port}。仅在源设备的连接设置中粘贴邀请。`
        : `Forward a loopback port on the source device through an authenticated tunnel to 127.0.0.1:${issued.port} here. Paste the invitation in connection settings on the source device.`}>
        <Input readOnly type="password" value={issued.invitation} aria-label={zh ? '私人邀请' : 'Private invitation'} onChange={() => {}} onFocus={event => event.target.select()} autoComplete="off" />
        <Button disabled={busy} onClick={() => void run(() => navigator.clipboard.writeText(issued.invitation),
          () => setStatus(zh ? '邀请已复制' : 'Invitation copied'))}>
          {zh ? '复制邀请' : 'Copy invitation'}
        </Button>
      </SettingRow>}
      {snapshot.requests.map(request => <SettingRow key={request.id} label={request.hint || (zh ? '连接请求' : 'Connection request')}
        description={(zh ? '发起对话 ' : 'From conversation ') + (targets.find(t => t.id === request.thread)?.name || request.thread)}>
        <Button disabled={busy} onClick={() => { setRequestId(request.id); setInvitation(''); setPort('') }}>{zh ? '填写邀请' : 'Enter invitation'}</Button>
        <Button disabled={busy} onClick={() => void run(() => peers.dismiss(request.id))}>{zh ? '拒绝' : 'Decline'}</Button>
      </SettingRow>)}
      {requested && <SettingRow label={zh ? '连接到目标设备' : 'Connect to target'} stack description={zh
        ? '输入目标设备生成的邀请。若使用不同的本机转发端口，请同时填写端口号。'
        : 'Enter the invitation from the target device. Fill in the forwarded local port if it differs from the target port.'}>
        <Input aria-label={zh ? '目标邀请' : 'Target invitation'} type="password" autoComplete="off" value={invitation} onChange={setInvitation} />
        <Input aria-label={zh ? '本机转发端口' : 'Local forwarded port'} placeholder={zh ? '本机转发端口（选填）' : 'Local forwarded port (optional)'} type="number" min={1} max={65535} value={port} onChange={setPort} />
        <Button disabled={busy || !invitation.trim() || Boolean(port && (!Number.isInteger(Number(port)) || +port < 1 || +port > 65535))}
          onClick={() => void run(() => peers.connect(requested.id, invitation, port ? Number(port) : null), result => {
            setInvitation(''); setRequestId('')
            setStatus(result.notified ? (zh ? '已连接并通知发起对话' : 'Connected and notified the requesting conversation')
              : (zh ? '已连接。发起对话可查询环境列表。' : 'Connected. The requesting conversation can list its environments.'))
          })}>{zh ? '批准连接' : 'Approve connection'}</Button>
      </SettingRow>}
      {snapshot.incoming.map(link => <div key={link.id}>
        <SettingRow label={link.name} description={link.paired ? (zh ? '已连接，可提交任务' : 'Connected and may submit tasks') : (zh ? '等待配对' : 'Waiting for pairing')}>
          <Button disabled={busy} onClick={() => void run(() => peers.revoke(link.id), () => {
            if (issued?.id === link.id) setIssued(null)
          })}>
            {zh ? '撤销' : 'Revoke'}
          </Button>
        </SettingRow>
        {link.repeatable_task && <SettingRow label={zh ? '预先授权的任务' : 'Preapproved task'} stack><pre className="custom-scrollbar max-h-64 overflow-auto whitespace-pre-wrap break-words">{link.repeatable_task}</pre></SettingRow>}
        {link.tasks.map(task => <SettingRow key={task.id} label={task.title || (zh ? '待审阅任务' : 'Task for review')} stack
          description={zh ? '批准后按所示目标运行，发起方可读取结果或取消任务。' : 'Approval runs this task on the requested target and allows the sender to read its result or cancel it.'}>
          <pre className="custom-scrollbar max-h-64 overflow-auto whitespace-pre-wrap break-words">{task.text}</pre>
          {(task.route || task.execution) && <dl>
            {Object.entries({ ...task.route, ...task.execution }).filter(([, value]) => value != null).map(([key, value]) =>
              <div key={key}><dt>{targetLabels[key] ?? key}</dt><dd>{value}</dd></div>)}
          </dl>}
          {task.output_schema && <div>
            <p>{zh ? '要求返回的 JSON 结构' : 'Requested JSON result schema'}</p>
            <pre className="custom-scrollbar max-h-64 overflow-auto whitespace-pre-wrap break-words">{JSON.stringify(task.output_schema, null, 2)}</pre>
          </div>}
          <div className="flex gap-2">
            <Button disabled={busy} onClick={() => void run(() => peers.decide(link.id, task.id, true))}>{zh ? '批准运行' : 'Approve and run'}</Button>
            <Button disabled={busy} onClick={() => void run(() => peers.decide(link.id, task.id, false))}>{zh ? '拒绝任务' : 'Decline task'}</Button>
          </div>
        </SettingRow>)}
      </div>)}
      {(snapshot.outgoing ?? []).map(link => (
        <SettingRow
          key={link.environmentId}
          label={`${link.label} (${link.status})`}
          description={`${link.urls.join(' · ')} · ${link.access}`}
        >
          <Button
            size="sm"
            variant="danger"
            disabled={busy}
            onClick={() => void run(() => peerLinksApi.unlink(link.environmentId), () => {
              setSnapshot(cur => ({
                ...cur,
                outgoing: (cur.outgoing ?? []).filter(item => item.environmentId !== link.environmentId),
              }))
            })}
          >
            {zh ? '断开链接' : 'Unlink'}
          </Button>
        </SettingRow>
      ))}
      <SettingRow
        stack
        label={zh ? '生成本机持久 Peer 配对码（5 分钟有效）' : 'Generate persistent Peer pairing code (5m TTL)'}
        description={
          zh
            ? '生成供另一台 Kivio 主机建立 30 天跨机链接的一次性配对码与本机可达地址。'
            : 'Mint a 5-minute pairing code and reachable URLs so another Kivio host can establish a 30-day peer link.'
        }
      >
        <div className="flex flex-wrap items-center gap-2">
          <Select
            ariaLabel={zh ? '授予权限上限' : 'Granted access ceiling'}
            value={peerInviteAccess}
            onChange={setPeerInviteAccess}
            options={[
              { value: 'full_access', label: zh ? '完全访问 (Full Access)' : 'Full access' },
              { value: 'workspace_write', label: zh ? '工作区读写' : 'Workspace write' },
              { value: 'approval_required', label: zh ? '需审阅' : 'Approval required' },
              { value: 'read_only', label: zh ? '只读' : 'Read-only' },
            ]}
            disabled={busy}
          />
          <Button
            disabled={busy}
            onClick={() =>
              void run(
                () => peerLinksApi.invite({ access: peerInviteAccess }),
                result => {
                  setPeerInviteIssued(result)
                  setStatus(zh ? '已生成 Peer 配对码' : 'Peer pairing code generated')
                },
              )
            }
          >
            {zh ? '生成 Peer 配对码' : 'Generate peer code'}
          </Button>
        </div>
        {peerInviteIssued?.invitation && (
          <div className="space-y-2 pt-1">
            <div className="flex flex-wrap items-center gap-2">
              <Input
                className="w-56 max-w-full"
                mono
                readOnly
                aria-label={zh ? '生成的 Peer 配对码' : 'Generated peer pairing code'}
                value={peerInviteIssued.invitation}
                onChange={() => {}}
                onFocus={event => event.target.select()}
              />
              <Button
                size="sm"
                disabled={busy}
                onClick={() =>
                  void run(
                    () => navigator.clipboard.writeText(peerInviteIssued.invitation),
                    () => setStatus(zh ? 'Peer 配对码已复制' : 'Peer pairing code copied'),
                  )
                }
              >
                {zh ? '复制配对码' : 'Copy code'}
              </Button>
            </div>
            {peerInviteIssued.urls && peerInviteIssued.urls.length > 0 && (
              <p className="text-xs text-[var(--text-muted)]">
                {zh ? '本机可达 URL：' : 'Reachable URLs: '}
                {peerInviteIssued.urls.join(' · ')}
              </p>
            )}
          </div>
        )}
      </SettingRow>
      <SettingRow
        stack
        label={zh ? '添加持久跨机 Peer 链接（30 天滑动有效期）' : 'Add persistent Peer Link (30-day sliding TTL)'}
        description={
          zh
            ? '支持 HTTPS、Kivio Link /t/<envId> 隧道或 Tailscale 地址；支持跨机委派、实时观流与连代码热迁移。'
            : 'Supports HTTPS, Kivio Link /t/<envId> tunnels, or Tailscale addresses for delegation, live SSE relay, and Git bundle handoff.'
        }
      >
        <div className="flex flex-wrap items-center gap-2">
          <Input
            className="w-60 max-w-full"
            mono
            aria-label={zh ? '目标主机 URL' : 'Peer host URL'}
            placeholder="https://..."
            value={peerUrl}
            onChange={setPeerUrl}
            disabled={busy}
          />
          <Input
            className="w-40 max-w-full"
            type="password"
            autoComplete="off"
            aria-label={zh ? 'Peer 配对码' : 'Peer pairing code'}
            placeholder={zh ? '配对码' : 'Pairing code'}
            value={peerCode}
            onChange={setPeerCode}
            disabled={busy}
          />
          <Select
            ariaLabel={zh ? '权限上限' : 'Access ceiling'}
            value={peerAccess}
            onChange={setPeerAccess}
            options={[
              { value: 'full_access', label: zh ? '完全访问 (Full Access)' : 'Full access' },
              { value: 'workspace_write', label: zh ? '工作区读写' : 'Workspace write' },
              { value: 'approval_required', label: zh ? '需审阅' : 'Approval required' },
              { value: 'read_only', label: zh ? '只读' : 'Read-only' },
            ]}
            disabled={busy}
          />
          <Button
            disabled={busy || !peerUrl.trim() || !peerCode.trim()}
            onClick={() =>
              void run(
                () =>
                  peerLinksApi.link({
                    url: peerUrl.trim(),
                    pairingCode: peerCode.trim(),
                    access: peerAccess,
                  }),
                result => {
                  setPeerUrl('')
                  setPeerCode('')
                  setSnapshot(cur => ({
                    ...cur,
                    outgoing: [
                      ...(cur.outgoing ?? []).filter(
                        item => item.environmentId !== result.link.environmentId,
                      ),
                      result.link,
                    ],
                  }))
                  setStatus(zh ? '持久 Peer 链接已建立' : 'Persistent peer link established')
                },
              )
            }
          >
            {zh ? '建立持久链接' : 'Link peer'}
          </Button>
        </div>
      </SettingRow>
      {status && <p role="status" className="kv-row-desc">{status}</p>}
    </>}
  </SettingsGroup>
}
