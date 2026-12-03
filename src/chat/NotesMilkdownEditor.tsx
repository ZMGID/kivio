import { useEffect, useRef } from 'react'
import { Crepe } from '@milkdown/crepe'
import '@milkdown/crepe/theme/common/style.css'
import '@milkdown/crepe/theme/frame.css'
import '../styles/notes-editor.css'

/**
 * Obsidian 风格的一体化写作面：Milkdown Crepe 提供 markdown 原生 live-preview
 * （输入 `# ` 直接成标题、**粗体** 内联渲染，光标行才露语法）。Crepe 是非受控编辑器，
 * defaultValue 只设一次，靠 markdownUpdated 回传变更；切笔记时用 key 重挂即可。
 * 拆成独立懒加载模块，浏览笔记列表时不加载 Milkdown / Vue / CodeMirror / KaTeX（~1.1 MiB）。
 */
export function MilkdownNoteEditor({
  initialMarkdown,
  onChange,
  flushMarkdownRef,
}: {
  initialMarkdown: string
  onChange: (markdown: string) => void
  flushMarkdownRef: { current: (() => void) | null }
}) {
  const rootRef = useRef<HTMLDivElement>(null)
  const onChangeRef = useRef(onChange)
  onChangeRef.current = onChange

  useEffect(() => {
    const el = rootRef.current
    if (!el) return
    const crepe = new Crepe({ root: el, defaultValue: initialMarkdown })
    let active = true
    let created = false
    let publishedMarkdown = initialMarkdown
    const flush = () => {
      if (!active || !created) return
      const markdown = crepe.getMarkdown()
      if (markdown === publishedMarkdown) return
      publishedMarkdown = markdown
      onChangeRef.current(markdown)
    }
    flushMarkdownRef.current = flush
    crepe.on((listener) => {
      listener.markdownUpdated((_ctx, markdown) => {
        if (!active) return
        publishedMarkdown = markdown
        onChangeRef.current(markdown)
      })
    })
    const ready = crepe.create().then(() => {
      if (!active) return
      created = true
      publishedMarkdown = crepe.getMarkdown()
    })
    return () => {
      active = false
      if (flushMarkdownRef.current === flush) flushMarkdownRef.current = null
      void ready.then(() => crepe.destroy())
    }
    // 挂载一次；切笔记由外层 key 触发重挂
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  return <div ref={rootRef} className="kv-note-editor min-h-full" />
}
