import { readFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { defineConfig, transformWithEsbuild, type Plugin } from 'vite'
import react from '@vitejs/plugin-react'

const require = createRequire(import.meta.url)

function swaggerAssets(): Plugin {
  return {
    name: 'forged-swagger-assets',
    apply: 'build',
    async generateBundle() {
      const files = ['swagger-ui-bundle.js', 'swagger-ui.css', 'LICENSE', 'NOTICE', 'swagger-ui-bundle.js.LICENSE.txt']
      const assets = await Promise.all(files.map(async (name) => ({
        type: 'asset' as const,
        fileName: 'api-docs/' + name,
        source: await readFile(require.resolve('swagger-ui-dist/' + name)),
      })))
      for (const asset of assets) this.emitFile(asset)
      const initializer = new URL('./src/api-docs.ts', import.meta.url)
      const { code } = await transformWithEsbuild(await readFile(initializer, 'utf8'), initializer.pathname, { loader: 'ts' })
      this.emitFile({ type: 'asset', fileName: 'api-docs/init.js', source: code })
    },
  }
}

// Vite emits to dist/, which the release builds embed in the binary.
// During dev, Vite proxies /api and /<owner>/<name>.git to the local forged backend.
export default defineConfig({
  plugins: [react(), swaggerAssets()],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    sourcemap: false,
    chunkSizeWarningLimit: 600,
    rollupOptions: {
      output: {
        // Manual chunks: keep big libraries out of the main bundle so first
        // paint stays small. Each entry below produces a separate JS file.
        manualChunks: (id) => {
          if (!id.includes('node_modules')) return undefined
          if (id.includes('react-router')) return 'router'
          if (id.includes('react-markdown') || id.includes('hast-') ||
              id.includes('mdast-') || id.includes('micromark') ||
              id.includes('remark') || id.includes('unified') ||
              id.includes('rehype')) return 'markdown'
          if (id.includes('highlight.js')) return 'highlight'
          if (id.includes('react-dom')) return 'react-dom'
          if (id.includes('/react/')) return 'react'
          return 'vendor'
        },
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      '/api': 'http://localhost:8080',
    },
  },
})
