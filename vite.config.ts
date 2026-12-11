/// <reference types="vitest" />
import eventSchema from './src/generated/chatProtocol.schema.json'
import syncSchema from './src/generated/chatSync.schema.json'
import Ajv2020 from 'ajv/dist/2020'
import standaloneCode from 'ajv/dist/standalone'
import { _ } from 'ajv/dist/compile/codegen'
import { defineConfig, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'
import { readFileSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'

/** Compile generated schemas in Node; the WebView CSP forbids runtime code generation. */
function chatProtocolValidators(): Plugin {
  const moduleId = 'virtual:chat-protocol-validators'
  const resolvedId = `\0${moduleId}`
  return {
    name: 'chat-protocol-validators',
    resolveId(id) { if (id === moduleId) return resolvedId },
    load(id) {
      if (id !== resolvedId) return
      const ajv = new Ajv2020({
        allErrors: false,
        strict: false,
        code: {
          source: true,
          esm: true,
          formats: _`({double: {type: 'number', validate: Number.isFinite}})`,
        },
        formats: {
          float: true, uint8: true, uint32: true, uint64: true, int64: true,
          double: { type: 'number', validate: Number.isFinite },
        },
      })
      ajv.addSchema(eventSchema, 'event')
      ajv.addSchema(syncSchema, 'sync')
      return standaloneCode(ajv, { validateEvent: 'event', validateSync: 'sync' })
    },
  }
}

/** Serve and bundle PDF.js resources locally; filenames must retain their CMap names. */
function pdfResources(): Plugin {
  const dirs = new Set(['cmaps', 'standard_fonts', 'wasm'])
  let rootDir: string | null = null
  const getRoot = () => {
    rootDir ??= dirname(createRequire(import.meta.url).resolve('pdfjs-dist/package.json'))
    return rootDir
  }
  const cache = new Map<string, Buffer | null>()
  const readAsset = (key: string): Buffer | null => {
    if (cache.has(key)) return cache.get(key) ?? null
    const slash = key.indexOf('/')
    if (slash <= 0 || key.includes('..') || key.includes('\\')) return null
    const dir = key.slice(0, slash)
    const file = key.slice(slash + 1)
    if (!dirs.has(dir) || !file || file.includes('/')) return null
    try {
      const data = readFileSync(join(getRoot(), dir, file))
      cache.set(key, data)
      return data
    } catch {
      cache.set(key, null)
      return null
    }
  }
  return {
    name: 'pdfjs-local-resources',
    configureServer(server) {
      server.middlewares.use('/pdfjs', (request, response, next) => {
        const key = new URL(request.url ?? '/', 'http://localhost').pathname.slice(1)
        const data = readAsset(key)
        if (!data) { next(); return }
        response.setHeader('Content-Type', key.endsWith('.wasm') ? 'application/wasm' : 'application/octet-stream')
        response.end(data)
      })
    },
    generateBundle() {
      const root = getRoot()
      for (const directory of dirs) {
        for (const name of readdirSync(join(root, directory))) {
          // 现代桌面 WebView（WKWebView / WebView2）完整支持 WASM，无需打包 441 KiB 的纯 JS 回退版。
          if (directory === 'wasm' && name === 'openjpeg_nowasm_fallback.js') continue
          const source = readFileSync(join(root, directory, name))
          this.emitFile({ type: 'asset', fileName: `pdfjs/${directory}/${name}`, source })
        }
      }
    },
  }
}

/** Fail the build on static chunk import cycles; a cycle can run a chunk before its imports exist and blank the window. */
function chunkCycleGuard(): Plugin {
  return {
    name: 'chunk-cycle-guard',
    apply: 'build',
    generateBundle(_options, bundle) {
      const done = new Set<string>()
      const visit = (fileName: string, path: string[]) => {
        if (done.has(fileName)) return
        const start = path.indexOf(fileName)
        if (start !== -1) this.error(`Chunk import cycle: ${[...path.slice(start), fileName].join(' -> ')}`)
        const chunk = bundle[fileName]
        if (chunk?.type !== 'chunk') return
        for (const imported of chunk.imports) visit(imported, [...path, fileName])
        done.add(fileName)
      }
      for (const fileName of Object.keys(bundle)) visit(fileName, [])
    },
  }
}

/** Prevent WKWebView from pinning dev-only Vite prebundled deps in disk cache across rebuilds. */
function noImmutableDevDepsCache(): Plugin {
  return {
    name: 'no-immutable-dev-deps-cache',
    apply: 'serve',
    configureServer(server) {
      server.middlewares.use((request, response, next) => {
        if (request.url?.includes('/node_modules/.vite/deps/')) {
          const origSetHeader = response.setHeader.bind(response)
          response.setHeader = ((name: string, value: number | string | readonly string[]) => {
            if (name.toLowerCase() === 'cache-control') {
              return origSetHeader(name, 'no-store')
            }
            return origSetHeader(name, value)
          }) as typeof response.setHeader
        }
        next()
      })
    },
  }
}

// https://vitejs.dev/config/
export default defineConfig({
  base: './',
  plugins: [chatProtocolValidators(), pdfResources(), noImmutableDevDepsCache(), react(), chunkCycleGuard()],
  build: {
    target: 'esnext',
  },
  server: {
    // 参考源码会触发持续重载；构建产物和临时日志被占用时，监听会因 EBUSY 崩溃。
    watch: { ignored: ['**/task-GPUI/**', '**/target/**', '**/.scratch/**'] },
  },
  test: {
    // 路由底色回归需要真实 CSS；其余样式仍按默认跳过。
    css: { include: [/chat-01-main\.css/] },
    environment: 'node',
    environmentMatchGlobs: [
      ['src/**/*.test.tsx', 'jsdom'],
      ['extensions/**/*.test.tsx', 'jsdom'],
    ],
    include: ['src/**/*.{test,spec}.{ts,tsx}', 'extensions/**/*.{test,spec}.{ts,tsx}'],
    setupFiles: ['./src/test/setup.ts'],
  },
})
