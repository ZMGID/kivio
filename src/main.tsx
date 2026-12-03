import React from 'react'
import ReactDOM from 'react-dom/client'
import App from './App.tsx'
import './styles/app.css'
import './browserDefaults'
import { isTauriRuntime } from './api/tauri'
import { startBackendSettingsSync } from './api/settingsCache'
import { startModelDatabaseSync } from './data/modelDatabaseSync'

/** 划词/输入翻译与 Lens 浮窗不读取 3.1 MB 模型数据库，免去首屏阻塞同步。 */
function isLightweightWindowHash(): boolean {
  const hash = window.location.hash || ''
  return hash === '#translator' || hash.startsWith('#translator?')
    || hash === '#lens' || hash.startsWith('#lens?')
}

if (isTauriRuntime()) {
  const backendSettingsSync = startBackendSettingsSync().catch((error) => {
    console.error('[settingsCache] could not subscribe to backend updates', error)
    return () => {}
  })
  if (import.meta.hot) import.meta.hot.dispose(() => { void backendSettingsSync.then((stop) => stop()) })
}

// React 应用入口文件
// 使用 createRoot 将 App 组件挂载到 DOM 的 #root 元素上
function mountApp() {
  ReactDOM.createRoot(document.getElementById('root')!).render(
    <React.StrictMode>
      <App />
    </React.StrictMode>,
  )
}

if (isTauriRuntime()) {
  if (isLightweightWindowHash()) {
    mountApp()
  } else {
    void startModelDatabaseSync().then((stop) => {
      if (import.meta.hot) import.meta.hot.dispose(stop)
      mountApp()
    }).catch((error) => {
      console.error('[startup] could not load local data', error)
      // Do not silently show bundled metadata while the backend uses a newer catalog.
      const root = document.getElementById('root')!
      root.textContent = '本地数据加载失败，请重新打开窗口。 / Local data failed to load. Reopen this window.'
    })
  }
} else {
  // 浏览器预览没有后端目录，挂载前加载打包内的那份；加载失败也照常挂载（模型信息显示为未知）。
  void import('./data/bundledModelDatabase')
    .then((module) => module.loadBundledModelDatabase())
    .catch((error) => console.error('[startup] could not load bundled model database', error))
    .then(mountApp)
}
