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
        // Keep React and the component library in the same cacheable chunk.
        manualChunks: (id) => id.includes('/node_modules/') ? 'vendor' : undefined,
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
