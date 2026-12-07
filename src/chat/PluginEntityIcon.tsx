import { useState } from 'react'
import { FileIcon } from '../components/FileIcon'
import { ToolBrandIcon } from '../components/ToolBrandIcon'
import { DefaultPluginIcon, McpIcon } from '../settings/public/icons'
import type { ComposerPluginItem } from './composerPluginsStore'
import { matchBrandToken } from './segments'

function semanticFileSample(name: string, slug?: string | null): string | null {
  const key = `${name} ${slug ?? ''}`.toLowerCase()
  if (/\btypescript[-_ ]lsp\b/.test(key)) return 'index.ts'
  if (/\brust[-_ ]analyzer\b/.test(key)) return 'lib.rs'
  if (/\bpython[-_ ]lsp\b|\bpyright\b/.test(key)) return 'main.py'
  if (/\bpdf\b/.test(key)) return 'doc.pdf'
  if (/\bspreadsheets?\b|\bexcel\b|\bxlsx\b/.test(key)) return 'sheet.xlsx'
  if (/\bpresentations?\b|\bslides?\b|\bpptx\b/.test(key)) return 'deck.pptx'
  if (/\bdocuments?\b|\bofficecli\b|\bdocx\b/.test(key)) return 'doc.docx'
  return null
}

function isDesktopAutomationPlugin(name: string, slug?: string | null): boolean {
  const key = `${name} ${slug ?? ''}`.toLowerCase()
  return /\bcua[-_ ]?driver\b|\bcomputer[-_ ]?use\b|\bcomputer[-_ ]?history\b/.test(key)
}

export function PluginEntityIcon({
  plugin,
  size = 16,
  className = '',
}: {
  plugin: Pick<ComposerPluginItem, 'name' | 'slug' | 'kind' | 'iconUrl' | 'iconDarkUrl'>
  size?: number
  className?: string
}) {
  const [failedSrc, setFailedSrc] = useState<string | null>(null)
  const lightSrc = plugin.iconUrl?.trim() || null
  const darkSrc = plugin.iconDarkUrl?.trim() || lightSrc

  if (lightSrc && lightSrc !== failedSrc) {
    return (
      <span
        aria-hidden="true"
        className={`inline-flex shrink-0 select-none items-center justify-center overflow-hidden rounded-[4px] ${className}`}
        style={{ width: `${size}px`, height: `${size}px` }}
      >
        <img
          src={lightSrc}
          alt=""
          draggable={false}
          referrerPolicy="no-referrer"
          className={darkSrc && darkSrc !== lightSrc ? 'h-full w-full object-contain dark:hidden' : 'h-full w-full object-contain'}
          onError={() => setFailedSrc(lightSrc)}
        />
        {darkSrc && darkSrc !== lightSrc && (
          <img
            src={darkSrc}
            alt=""
            draggable={false}
            referrerPolicy="no-referrer"
            className="hidden h-full w-full object-contain dark:block"
            onError={() => setFailedSrc(lightSrc)}
          />
        )}
      </span>
    )
  }

  const brand = matchBrandToken(plugin.name) ?? (plugin.slug ? matchBrandToken(plugin.slug) : null)
  if (brand) {
    return <ToolBrandIcon brand={brand} size={size} className={`inline-block shrink-0 ${className}`} />
  }

  const fileSample = semanticFileSample(plugin.name, plugin.slug)
  if (fileSample) {
    return <FileIcon name={fileSample} size={size} className={className} />
  }

  if (isDesktopAutomationPlugin(plugin.name, plugin.slug)) {
    return (
      <svg
        aria-hidden="true"
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.85}
        strokeLinecap="round"
        strokeLinejoin="round"
        className={`inline-block shrink-0 ${className}`}
      >
        <rect x="2.5" y="3.5" width="19" height="13" rx="2" />
        <path d="M8 20.5h8" />
        <path d="M12 16.5v4" />
      </svg>
    )
  }

  if (plugin.kind === 'mcp') {
    return <McpIcon size={size} strokeWidth={1.85} className={`inline-block shrink-0 ${className}`} />
  }
  return <DefaultPluginIcon size={size} strokeWidth={1.85} className={`inline-block shrink-0 ${className}`} />
}
