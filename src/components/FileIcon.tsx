import { Folder as ClosedFolder, FolderOpen as OpenFolder } from 'lucide-react'
import { useInsertionEffect, type CSSProperties } from 'react'
import { ensureFileIconSprite, fileIconColors, fileIconResolver, fileKindVisual, folderKindVisual } from './fileIconVisual'

export function FolderIcon({ open = false, variant = 'folder', size = 16, className = '', style }: {
  open?: boolean; variant?: 'folder' | 'tree'; size?: number | string; className?: string; style?: CSSProperties
}) {
  useInsertionEffect(ensureFileIconSprite, [])
  if (variant === 'tree') {
    return <svg aria-hidden="true" focusable="false" width={size} height={size} viewBox="0 0 16 16"
      className={`${folderKindVisual().iconClass} ${className}`} style={{ ...style, transform: open ? undefined : 'rotate(-90deg)' }}>
      <use href="#file-tree-icon-chevron" />
    </svg>
  }
  const Glyph = open ? OpenFolder : ClosedFolder
  return <Glyph aria-hidden="true" focusable="false" size={size} strokeWidth={2}
    className={`${folderKindVisual().iconClass} ${className}`} style={style} />
}

export function FileIcon({ name, folder = false, size = 16, className = '' }: {
  name: string; folder?: boolean; size?: number | string; className?: string
}) {
  useInsertionEffect(ensureFileIconSprite, [])
  const visual = folder ? folderKindVisual() : fileKindVisual(name)
  if (folder) return <FolderIcon size={size} className={className} />
  const icon = fileIconResolver.resolveIcon('file-tree-icon-file', name.replace(/\\/g, '/'))
  return (
    <svg aria-hidden="true" focusable="false" width={size} height={size} viewBox="0 0 16 16"
      className={`${className} ${fileIconColors.get(icon.token ?? '') ?? visual.iconClass}`}>
      <use href={`#${icon.name}`} />
    </svg>
  )
}
