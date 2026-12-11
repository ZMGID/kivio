import { useState } from 'react'
import { AlertTriangle, ArrowRight, Check, CheckCircle2, CircleDashed, Clock, Copy, RefreshCw, XCircle } from 'lucide-react'
import { Button } from '../components/Button'
import { copyToClipboard } from '../utils/clipboard'
import {
  connectionDiagnosisText,
  type ConnectionDiagnosis,
  type ConnectionHopResult,
} from './diagnosis'

function HopIcon({ result }: { result: ConnectionHopResult }) {
  switch (result) {
    case 'ok':
      return <CheckCircle2 size={15} className="shrink-0 text-[var(--success)]" aria-hidden="true" />
    case 'failed':
      return <XCircle size={15} className="shrink-0 text-danger" aria-hidden="true" />
    case 'unchecked':
      return <CircleDashed size={15} className="shrink-0 text-[var(--text-faint)]" aria-hidden="true" />
  }
}

export interface ConnectionDiagnosisPanelProps {
  readonly hostLabel: string
  readonly diagnosis: ConnectionDiagnosis
  readonly zh: boolean
  readonly onRetry?: () => void
}

export function ConnectionDiagnosisPanel({
  hostLabel,
  diagnosis,
  zh,
  onRetry,
}: ConnectionDiagnosisPanelProps) {
  const [copied, setCopied] = useState(false)

  const handleCopy = async () => {
    await copyToClipboard(connectionDiagnosisText(hostLabel, diagnosis))
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1800)
  }

  return (
    <div
      role="region"
      aria-label={zh ? `${hostLabel} 连接诊断` : `${hostLabel} connection diagnostics`}
      className="space-y-3 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3.5 text-xs"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <AlertTriangle size={15} className="shrink-0 text-warning" aria-hidden="true" />
          <span className="font-semibold text-[var(--text)]">{diagnosis.headline}</span>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {onRetry && (
            <Button size="sm" onClick={onRetry}>
              <RefreshCw size={13} aria-hidden="true" />
              {zh ? '立即重试' : 'Retry'}
            </Button>
          )}
          <Button size="sm" onClick={() => void handleCopy()}>
            {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
            {copied ? (zh ? '已复制诊断' : 'Copied') : (zh ? '复制诊断信息' : 'Copy diagnostics')}
          </Button>
        </div>
      </div>

      {/* Clock skew high-priority banner */}
      {diagnosis.isClockSkew && (
        <div
          role="alert"
          className="flex items-start gap-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs text-warning"
        >
          <Clock size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
          <span>
            {zh
              ? '检测到时钟偏差（clock_skew）：ES256 DPoP 签名有效，但系统时间与宿主机相差超过 5 分钟。请开启系统自动校时（NTP）后重试。'
              : 'Clock skew detected (clock_skew): ES256 DPoP signature is valid, but system time differs from the host by over 5 minutes. Enable automatic NTP time sync and retry.'}
          </span>
        </div>
      )}

      {/* Device approval verification short code banner */}
      {diagnosis.verificationCode && (
        <div
          role="status"
          className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2"
        >
          <span className="text-[var(--text-muted)]">
            {zh ? '本设备短核验码（每 4 秒自动检查批准状态）：' : 'Device verification code (auto-checking every 4s):'}
          </span>
          <code className="rounded border border-[var(--border)] bg-[var(--bg)] px-2 py-0.5 font-mono text-xs font-semibold text-[var(--text)]">
            {diagnosis.verificationCode}
          </code>
        </div>
      )}

      {/* 4-Hop visual hop chain: This device -> Kivio Link -> Host tunnel -> Kivio on host */}
      <ol
        aria-label={zh ? '连接链路四跳状态' : 'Connection hop chain'}
        className="flex flex-wrap items-center gap-1.5 rounded-lg border border-[var(--border)] bg-[var(--bg)] px-3 py-2"
      >
        {diagnosis.hops.map((hop, idx) => (
          <li key={hop.hop} className="inline-flex items-center gap-1.5">
            {idx > 0 && (
              <ArrowRight size={13} className="shrink-0 text-[var(--text-faint)]" aria-hidden="true" />
            )}
            <span
              data-hop={hop.hop}
              data-hop-result={hop.result}
              className={`inline-flex items-center gap-1.5 rounded-md px-2 py-1 font-medium ${
                hop.result === 'failed'
                  ? 'bg-danger-soft text-danger'
                  : hop.result === 'ok'
                    ? 'bg-[var(--success-soft)] text-[var(--success)]'
                    : 'bg-[var(--bg-pill)] text-[var(--text-muted)]'
              }`}
            >
              <HopIcon result={hop.result} />
              <span>{hop.label}</span>
            </span>
          </li>
        ))}
      </ol>

      {/* Actionable troubleshooting steps */}
      {diagnosis.steps.length > 0 && (
        <ul className="list-disc space-y-1 pl-4 text-[var(--text-muted)]">
          {diagnosis.steps.map((step, i) => (
            <li key={i}>{step}</li>
          ))}
        </ul>
      )}

      {/* Expandable diagnostic facts */}
      {diagnosis.facts.length > 0 && (
        <details className="text-[var(--text-muted)]">
          <summary className="cursor-pointer select-none font-medium text-[var(--text)]">
            {zh ? '技术详情' : 'Technical details'}
          </summary>
          <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 rounded-lg border border-[var(--border)] bg-[var(--bg-input-subtle)] px-3 py-2 font-mono text-[11px]">
            {diagnosis.facts.map(([label, value]) => (
              <div key={label} className="contents">
                <dt className="text-[var(--text-muted)]">{label}</dt>
                <dd className="wrap-anywhere text-[var(--text)]">{value}</dd>
              </div>
            ))}
          </dl>
        </details>
      )}
    </div>
  )
}
