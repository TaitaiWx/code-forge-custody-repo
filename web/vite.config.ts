import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

// vite emits to dist/, which the Go binary embeds via internal/web.
// During dev, Vite proxies /api and /<owner>/<name>.git to the local forged backend.
export default defineConfig({
  plugins: [react()],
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
