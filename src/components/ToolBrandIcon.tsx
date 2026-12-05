import type { ComponentType } from 'react'
// Import exact leaf Mono files (never the brand barrel) to stay React-18-clean and avoid antd.
import AwsMono from '@lobehub/icons/es/Aws/components/Mono'
import AzureMono from '@lobehub/icons/es/Azure/components/Mono'
import ClaudeMono from '@lobehub/icons/es/Claude/components/Mono'
import CloudflareMono from '@lobehub/icons/es/Cloudflare/components/Mono'
import FigmaMono from '@lobehub/icons/es/Figma/components/Mono'
import GithubMono from '@lobehub/icons/es/Github/components/Mono'
import GoogleMono from '@lobehub/icons/es/Google/components/Mono'
import HuggingFaceMono from '@lobehub/icons/es/HuggingFace/components/Mono'
import NotionMono from '@lobehub/icons/es/Notion/components/Mono'
import ObsidianMono from '@lobehub/icons/es/Obsidian/components/Mono'
import OpenAIMono from '@lobehub/icons/es/OpenAI/components/Mono'
import PerplexityMono from '@lobehub/icons/es/Perplexity/components/Mono'
import SnowflakeMono from '@lobehub/icons/es/Snowflake/components/Mono'
import VercelMono from '@lobehub/icons/es/Vercel/components/Mono'
import ZapierMono from '@lobehub/icons/es/Zapier/components/Mono'

export type ToolBrandId =
  // 14 Kivio built-in search providers backed by real assets in public/search-icons/
  | 'bocha'
  | 'brave'
  | 'deepseek'
  | 'exa'
  | 'grok'
  | 'kimi'
  | 'ollama'
  | 'searxng'
  | 'serper'
  | 'sofya'
  | 'specstream'
  | 'tavily'
  | 'tinyfish'
  | 'zhipu'
  // Built-in search provider without a raster asset in public/search-icons/
  | 'keenable'
  // Native CLI & third-party MCP platform brands
  | 'x'
  | 'google'
  | 'github'
  | 'notion'
  | 'figma'
  | 'linear'
  | 'slack'
  | 'chrome'
  | 'perplexity'
  | 'openai'
  | 'claude'
  | 'vercel'
  | 'cloudflare'
  | 'huggingface'
  | 'aws'
  | 'azure'
  | 'obsidian'
  | 'snowflake'
  | 'zapier'

/** 与 WebSearchPanel.tsx 复用同一套 public/search-icons 真实官方图标资产。 */
const SEARCH_ICON_ASSETS: Partial<Record<ToolBrandId, string>> = {
  bocha: '/search-icons/bocha.png',
  brave: '/search-icons/brave.svg',
  deepseek: '/search-icons/deepseek.svg',
  exa: '/search-icons/exa.png',
  grok: '/search-icons/grok.png',
  kimi: '/search-icons/kimi.svg',
  ollama: '/search-icons/ollama.png',
  searxng: '/search-icons/searxng.svg',
  serper: '/search-icons/serper.png',
  sofya: '/search-icons/sofya.svg',
  specstream: '/search-icons/specstream.svg',
  tavily: '/search-icons/tavily.png',
  tinyfish: '/search-icons/tinyfish.png',
  zhipu: '/search-icons/zhipu.png',
}

interface BrandSvgProps {
  size?: number
  className?: string
}

function XMark({ size = 14, className }: BrandSvgProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" stroke="none" aria-hidden="true" data-tool-icon="x-brand" className={className}>
      <path d="M18.244 2.25h3.308l-7.227 8.26 8.502 11.24H16.17l-5.214-6.817L4.99 21.75H1.68l7.73-8.835L1.254 2.25H8.08l4.713 6.231zm-1.161 17.52h1.833L7.084 4.126H5.117z" />
    </svg>
  )
}

function LinearMark({ size = 14, className }: BrandSvgProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" stroke="none" aria-hidden="true" data-tool-icon="linear-brand" className={className}>
      <path d="M2.26 13.73a9.97 9.97 0 0 0 8.01 8.01L2.26 13.73zm-.23-3.17L13.44 22a10.02 10.02 0 0 1-2.55-.18L2.21 13.11a10.02 10.02 0 0 1-.18-2.55zm1.19-2.8L16.24 20.8a10.05 10.05 0 0 1-1.7.87L2.35 9.46c.22-.6.51-1.17.87-1.7zm1.96-2.29 13.35 13.35c-.4.4-.83.76-1.3 1.07L4.11 6.77c.31-.47.67-.9 1.07-1.3zm2.6-1.73A10 10 0 0 1 20.26 16.22L7.78 3.74z" />
    </svg>
  )
}

function SlackMark({ size = 14, className }: BrandSvgProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="currentColor" stroke="none" aria-hidden="true" data-tool-icon="slack-brand" className={className}>
      <path d="M6.19 14.59a2.1 2.1 0 1 1-2.1-2.1h2.1zm1.06 0a2.1 2.1 0 1 1 4.2 0v5.25a2.1 2.1 0 1 1-4.2 0zM9.41 6.19a2.1 2.1 0 1 1 2.1-2.1v2.1zm0 1.06a2.1 2.1 0 1 1 0 4.2H4.16a2.1 2.1 0 1 1 0-4.2zm8.4 2.16a2.1 2.1 0 1 1 2.1 2.1h-2.1zm-1.06 0a2.1 2.1 0 1 1-4.2 0V4.16a2.1 2.1 0 1 1 4.2 0zm-2.16 8.4a2.1 2.1 0 1 1-2.1 2.1v-2.1zm0-1.06a2.1 2.1 0 1 1 0-4.2h5.25a2.1 2.1 0 1 1 0 4.2z" />
    </svg>
  )
}

function ChromeMark({ size = 14, className }: BrandSvgProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" data-tool-icon="chrome-brand" className={className}>
      <circle cx="12" cy="12" r="9.5" />
      <circle cx="12" cy="12" r="3.8" />
      <path d="M12 8.2h8.7" />
      <path d="M8.7 13.9 4.35 6.36" />
      <path d="M15.3 13.9 10.95 21.44" />
    </svg>
  )
}

function KeenableMark({ size = 14, className }: BrandSvgProps) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.1" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" data-tool-icon="keenable-brand" className={className}>
      <rect x="3.25" y="3.25" width="17.5" height="17.5" rx="4.5" />
      <path d="M9 7.75V16.25" />
      <path d="M15.25 7.75L9.5 12L15.5 16.25" />
    </svg>
  )
}

type LobeMonoIcon = ComponentType<{ size?: number; className?: string; 'aria-hidden'?: boolean; 'data-tool-icon'?: string }>

const LOBE_BRAND_ICONS: Partial<Record<ToolBrandId, LobeMonoIcon>> = {
  aws: AwsMono as LobeMonoIcon,
  azure: AzureMono as LobeMonoIcon,
  google: GoogleMono as LobeMonoIcon,
  github: GithubMono as LobeMonoIcon,
  notion: NotionMono as LobeMonoIcon,
  figma: FigmaMono as LobeMonoIcon,
  obsidian: ObsidianMono as LobeMonoIcon,
  perplexity: PerplexityMono as LobeMonoIcon,
  openai: OpenAIMono as LobeMonoIcon,
  claude: ClaudeMono as LobeMonoIcon,
  snowflake: SnowflakeMono as LobeMonoIcon,
  vercel: VercelMono as LobeMonoIcon,
  cloudflare: CloudflareMono as LobeMonoIcon,
  huggingface: HuggingFaceMono as LobeMonoIcon,
  zapier: ZapierMono as LobeMonoIcon,
}

export function ToolBrandIcon({ brand, size = 14, className }: { brand: ToolBrandId; size?: number; className?: string }) {
  const asset = SEARCH_ICON_ASSETS[brand]
  if (asset) {
    return (
      <img
        src={asset}
        alt=""
        aria-hidden="true"
        width={size}
        height={size}
        draggable={false}
        data-tool-icon={`${brand}-brand`}
        className={['shrink-0 rounded-[3px] object-contain', className].filter(Boolean).join(' ')}
        style={{ width: size, height: size }}
      />
    )
  }
  if (brand === 'x') return <XMark size={size} className={className} />
  if (brand === 'linear') return <LinearMark size={size} className={className} />
  if (brand === 'slack') return <SlackMark size={size} className={className} />
  if (brand === 'chrome') return <ChromeMark size={size} className={className} />
  if (brand === 'keenable') return <KeenableMark size={size} className={className} />
  const Icon = LOBE_BRAND_ICONS[brand]
  if (!Icon) return null
  return <Icon size={size} className={className} aria-hidden={true} data-tool-icon={`${brand}-brand`} />
}
