// 媒体站灵感卡片的预览封面（存放于 public/media-ideas/*.webp）。
// 统一使用 16:10 精选实景与艺术封面图，兼顾左侧灵感卡片缩略图与右侧画布预览。

export type IdeaArtName =
  | 'vase'
  | 'coast'
  | 'poster'
  | 'coffee'
  | 'arches'
  | 'interior'
  | 'cat'
  | 'skyline'
  | 'turntable'
  | 'waves'
  | 'road'
  | 'pour'
  | 'walk'
  | 'rainwin'

const BASE_URL = import.meta.env.BASE_URL.endsWith('/') ? import.meta.env.BASE_URL : `${import.meta.env.BASE_URL}/`

export function IdeaArt({ name }: { name: IdeaArtName }) {
  return (
    <img
      className="kv-media-idea-img"
      src={`${BASE_URL}media-ideas/${name}.webp`}
      alt=""
      aria-hidden="true"
      draggable={false}
      decoding="async"
    />
  )
}
