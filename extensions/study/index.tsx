import { lazy } from 'react'
import { defineExtension } from '../sdk'
import { flushReadingLibrary } from './ui/readingLibrary'

// 延迟加载 ReadingCenter（含 pdfjs-dist）：仅打开 Study 页面时再下载，避免普通聊天启动即加载 500+ KiB。
const ReadingCenter = lazy(() => import('./ui/ReadingCenter'))

const study = defineExtension({
  Page: ReadingCenter,
  activate(api) {
    api.on('beforeDisable', async () => {
      try { await flushReadingLibrary() }
      catch (error) { return { cancel: true, reason: `Study 尚未保存，无法关闭：${error instanceof Error ? error.message : String(error)}` } }
    })
  },
})

export default study
