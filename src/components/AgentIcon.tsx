import type { CSSProperties } from 'react'
import Antigravity from '@lobehub/icons/es/Antigravity/components/Color'
import './agentIcon.css'

// codex.svg 是 Codex 自己的品牌图标（渐变云朵 + >_），不是 OpenAI 标志；自带颜色，不走单色蒙版。
const ICON_EXT: Record<string, 'svg'> = {
  claude: 'svg',
  codex: 'svg',
  opencode: 'svg',
  gemini: 'svg',
  kimi: 'svg',
  pi: 'svg',
  hermes: 'svg',
  grok: 'svg',
  dsh: 'svg',
}

const MONO_ICONS = new Set(['opencode', 'hermes', 'grok'])

interface AgentIconProps {
  id: string
  size?: number
  className?: string
}

export function AgentIcon({ id, size = 20, className }: AgentIconProps) {
  const cls = ['agent-icon', className].filter(Boolean).join(' ')
  if (id === 'kivio') {
    return <img src="/logo-mark.png" alt="" className={`${cls} dark:invert`} width={size} height={size} draggable={false} />
  }
  if (id === 'antigravity') {
    return <Antigravity size={size} className={className} aria-hidden="true" />
  }
  const ext = ICON_EXT[id]
  if (ext === 'svg' && MONO_ICONS.has(id)) {
    const src = `/agent-icons/${id}.svg`
    const style: CSSProperties = {
      width: size,
      height: size,
      WebkitMaskImage: `url("${src}")`,
      maskImage: `url("${src}")`,
    }
    return (
      <span
        className={`${cls} agent-icon-mono bg-foreground`}
        style={style}
        aria-hidden="true"
      />
    )
  }
  if (ext) {
    return (
      <img
        src={`/agent-icons/${id}.${ext}`}
        alt=""
        className={cls}
        width={size}
        height={size}
        draggable={false}
      />
    )
  }
  return (
    <span
      className={`${cls} inline-flex items-center justify-center rounded-md bg-neutral-200 text-[10px] font-semibold uppercase text-neutral-600`}
      style={{ width: size, height: size }}
      aria-hidden="true"
    >
      {id.slice(0, 2)}
    </span>
  )
}
