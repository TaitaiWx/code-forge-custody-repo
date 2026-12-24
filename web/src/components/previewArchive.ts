import DOMPurify from 'dompurify'
import { createTarDecoder } from 'modern-tar'
import type { Artifact } from '../api'

const limit = 16 * 1024 * 1024
const policy = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"

export async function openArchive(artifact: Artifact, signal: AbortSignal) {
  if (artifact.size <= 0 || artifact.size > limit) throw new Error()
  const response = await fetch('/api/ci/artifacts/download/' + artifact.id, { signal, redirect: 'error' })
  if (!response.ok || !response.body || Number(response.headers.get('Content-Length')) !== artifact.size) throw new Error()
  let budget = limit
  const stream = response.body.pipeThrough(new DecompressionStream('gzip')).pipeThrough(
    new TransformStream<Uint8Array, Uint8Array>({ transform(chunk, controller) {
      budget -= chunk.byteLength
      if (budget < 0) throw new Error()
      controller.enqueue(chunk)
    } }),
  ).pipeThrough(createTarDecoder({ strict: true })).getReader()
  const files = new Map<string, string>()
  try {
    for (;;) {
      const next = await stream.read()
      if (next.done) break
      const { header, body } = next.value
      if (header.type === 'directory') { await body.cancel(); continue }
      const path = header.name.replace(/^\.\//, '')
      if (files.size >= 512 || header.type !== 'file' || header.size > 2 * 1024 * 1024 ||
          !/\.(html|css)$/.test(path) || path.split('/').some(p => !p || p.startsWith('.') || p.includes('\\')) || files.has(path)) throw new Error()
      files.set(path, await new Response(body).text())
    }
  } finally {
    await stream.cancel()
  }
  if (!files.has('index.html')) throw new Error()
  return files
}

export function renderPage(files: Map<string, string>, page: string) {
  const template = document.createElement('template')
  const source = files.get(page) ?? ''
  template.innerHTML = source
  const css = new Set<string>()
  for (const link of template.content.querySelectorAll('link[rel="stylesheet"]')) {
    const path = link.getAttribute('href')?.replace(/^\.?\//, '')
    if (path?.endsWith('.css') && files.has(path)) css.add(path)
  }
  const html = DOMPurify.sanitize(source, {
    WHOLE_DOCUMENT: true, USE_PROFILES: { html: true, svg: true },
    FORBID_TAGS: ['form', 'meta', 'base', 'link', 'template', 'animate', 'set'],
    FORBID_ATTR: ['href', 'xlink:href', 'src', 'srcset', 'action', 'formaction', 'autofocus', 'ping'],
  })
  const styles = Array.from(css, path => files.get(path)).join('\n').replaceAll('<', '\\3c ')
  return '<!doctype html><meta http-equiv="Content-Security-Policy" content="' + policy + '"><style>' + styles + '</style>' + html
}
