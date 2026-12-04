import { useCallback, useState } from 'react'
import { ImageOff } from 'lucide-react'
import { ChatImageContextMenu, type ChatImageMenuAnchor } from './ChatImageContextMenu'
import { useMenuOpening } from './usePopoverMenu'
import { loadArtifactOriginalDataUrl } from './attachmentPreview'
import { useConversationTransition } from './conversationTransitionStore'
import { fileLocationAction } from './fileLocation'

/** 聊天区预览磁贴的最长边。点开查看器仍是原图。 */
export const CHAT_IMAGE_TILE_MAX_PX = 128

const IMAGE_CLASS =
  'rounded-md border border-neutral-200/90 bg-neutral-100 object-contain'

/**
 * 已知宽高比缓存。虚拟列表会卸载滚出视口的行，组件 state 随之丢失——若不缓存，滚回来
 * 又是「默认方块 → 解码后改比例」，跳动照旧。key 不用整个 src（data URL 可达数 MB，会把字节
 * 钉在内存里），只取长度 + 尾部片段，足够区分且不持有原串。
 * ponytail: 上限 512 条后清空重来，聊天区图片数远达不到，不值得写 LRU。
 */
const ratioCache = new Map<string, number>()
const RATIO_CACHE_MAX = 512

function ratioKey(src: string): string {
  return `${src.length}:${src.slice(-64)}`
}

function rememberRatio(src: string, ratio: number) {
  if (ratioCache.size >= RATIO_CACHE_MAX) ratioCache.clear()
  ratioCache.set(ratioKey(src), ratio)
}

function tileWidthPx(ratio: number): number {
  return Math.max(1, Math.round(Math.min(CHAT_IMAGE_TILE_MAX_PX, CHAT_IMAGE_TILE_MAX_PX * ratio)))
}

/**
 * 聊天区内联图片。两条渲染路径（markdown 内嵌图 / 生成图画廊）共用，除了右键菜单，
 * 关键职责是**先占位再解码**：
 *
 * 虚拟列表按行实测高度定位。图片解码前若高度为 0，解码后才撑开——这一
 * 次「事后长高」会让 virtualizer 重测已定位的行。
 *
 * 解法是让盒子尺寸只由**宽高比**决定：最长边恒 ≤240，多张才能在一行里并排。
 * 未知比例先按 1:1 占位，避免解码前撑满整行、把后面的图挤下去。
 */
export function ChatInlineImage(props: {
  src: string
  alt: string
  name?: string
  path?: string | null
  conversationId?: string | null
  onOpenViewer?: () => void
  className?: string
}) {
  // src 改变时重建图片自身的加载状态，比例从有界缓存恢复。
  return <ChatInlineImageSource key={props.src} {...props} />
}

function ChatInlineImageSource({
  src,
  alt,
  name,
  path,
  conversationId,
  onOpenViewer,
  className = '',
}: {
  src: string
  alt: string
  name?: string
  path?: string | null
  conversationId?: string | null
  onOpenViewer?: () => void
  /** 外层按钮的附加类（如 markdown 图的外边距）。 */
  className?: string
}) {
  const { loading: conversationOpening } = useConversationTransition()
  const [menuAnchor, setMenuAnchor, closeMenu] = useMenuOpening<ChatImageMenuAnchor>()
  const [ratio, setRatio] = useState<number>(() => ratioCache.get(ratioKey(src)) ?? 1)
  const [failed, setFailed] = useState(false)
  const [retry, setRetry] = useState(0)

  const handleLoad = useCallback((event: React.SyntheticEvent<HTMLImageElement>) => {
    const { naturalWidth, naturalHeight, currentSrc } = event.currentTarget
    if (!naturalWidth || !naturalHeight) return
    const next = naturalWidth / naturalHeight
    rememberRatio(src, next)
    if (currentSrc && currentSrc !== src) rememberRatio(currentSrc, next)
    setRatio(next)
    setFailed(false)
  }, [src])

  return (
    <>
      <button
        type="button"
        data-chat-inline-image=""
        className={`inline-block max-w-full min-w-0 overflow-hidden rounded-md p-0 text-left align-top ${failed ? 'cursor-pointer' : 'cursor-zoom-in'} ${className}`}
        style={{
          aspectRatio: String(ratio),
          width: tileWidthPx(ratio),
          maxWidth: '100%',
        }}
        onClick={failed ? () => { setFailed(false); setRetry((value) => value + 1) } : onOpenViewer}
        onContextMenu={(event) => {
          event.preventDefault()
          // 必须掐断冒泡：滚动容器上还挂着消息级右键菜单（MessageList.handleContextMenu），
          // 图片在消息内 ⇒ 它也会命中并开一个「复制整条消息」菜单，且 portal 挂得更晚、
          // 盖在图片菜单上面 —— 表现就是右键图片弹出来的是消息菜单。
          event.stopPropagation()
          setMenuAnchor({ left: event.clientX, top: event.clientY })
        }}
        aria-label={failed ? '重试加载图片' : '预览图片'}
      >
        <img
          key={retry}
          src={src}
          alt={alt}
          onLoad={handleLoad}
          onError={() => setFailed(true)}
          loading={src.startsWith('data:') ? undefined : conversationOpening ? 'eager' : 'lazy'}
          className={`h-full w-full min-w-0 max-w-full ${IMAGE_CLASS} ${failed ? 'hidden' : ''}`}
        />
        {failed ? <span className="flex h-full w-full items-center justify-center text-neutral-500"><ImageOff size={18} aria-hidden="true" /></span> : null}
      </button>
      {menuAnchor ? (
        <ChatImageContextMenu
          key={menuAnchor.openSequence}
          anchor={menuAnchor}
          src={src}
          loadFullSrc={path && src.startsWith('data:') ? () => loadArtifactOriginalDataUrl({ path }, conversationId) : undefined}
          name={name}
          onRevealLocation={fileLocationAction(path, conversationId)}
          onOpenViewer={onOpenViewer}
          onClose={closeMenu}
        />
      ) : null}
    </>
  )
}
