import { useEffect, useState } from 'react'
import hljs from 'highlight.js/lib/core'
import 'highlight.js/styles/github-dark.css'

import javascript from 'highlight.js/lib/languages/javascript'
import typescript from 'highlight.js/lib/languages/typescript'
import go from 'highlight.js/lib/languages/go'
import python from 'highlight.js/lib/languages/python'
import bash from 'highlight.js/lib/languages/bash'
import json from 'highlight.js/lib/languages/json'
import yaml from 'highlight.js/lib/languages/yaml'
import xml from 'highlight.js/lib/languages/xml'
import css from 'highlight.js/lib/languages/css'
import markdown from 'highlight.js/lib/languages/markdown'
import sql from 'highlight.js/lib/languages/sql'
import rust from 'highlight.js/lib/languages/rust'
import java from 'highlight.js/lib/languages/java'
import dockerfile from 'highlight.js/lib/languages/dockerfile'

let registered = false
function registerLangs() {
  if (registered) return
  hljs.registerLanguage('javascript', javascript)
  hljs.registerLanguage('js', javascript)
  hljs.registerLanguage('typescript', typescript)
  hljs.registerLanguage('ts', typescript)
  hljs.registerLanguage('tsx', typescript)
  hljs.registerLanguage('jsx', javascript)
  hljs.registerLanguage('go', go)
  hljs.registerLanguage('python', python)
  hljs.registerLanguage('py', python)
  hljs.registerLanguage('bash', bash)
  hljs.registerLanguage('sh', bash)
  hljs.registerLanguage('shell', bash)
  hljs.registerLanguage('zsh', bash)
  hljs.registerLanguage('json', json)
  hljs.registerLanguage('yaml', yaml)
  hljs.registerLanguage('yml', yaml)
  hljs.registerLanguage('xml', xml)
  hljs.registerLanguage('html', xml)
  hljs.registerLanguage('css', css)
  hljs.registerLanguage('markdown', markdown)
  hljs.registerLanguage('md', markdown)
  hljs.registerLanguage('sql', sql)
  hljs.registerLanguage('rust', rust)
  hljs.registerLanguage('rs', rust)
  hljs.registerLanguage('java', java)
  hljs.registerLanguage('dockerfile', dockerfile)
  registered = true
}

const extToLang: Record<string, string> = {
  ts: 'typescript', tsx: 'typescript', js: 'javascript', jsx: 'javascript',
  mjs: 'javascript', cjs: 'javascript',
  go: 'go', py: 'python', sh: 'bash', zsh: 'bash', bash: 'bash',
  json: 'json', yaml: 'yaml', yml: 'yaml', toml: 'plaintext',
  html: 'xml', xml: 'xml', svg: 'xml',
  css: 'css', scss: 'css',
  md: 'markdown', markdown: 'markdown', mdx: 'markdown',
  sql: 'sql', rs: 'rust', java: 'java',
  dockerfile: 'dockerfile',
  c: 'plaintext', cpp: 'plaintext', h: 'plaintext', hpp: 'plaintext',
  rb: 'plaintext', php: 'plaintext',
}

function langForPath(path: string): string {
  const base = path.split('/').pop() || ''
  if (base.toLowerCase() === 'dockerfile') return 'dockerfile'
  if (base.toLowerCase().startsWith('makefile')) return 'plaintext'
  const ext = base.split('.').pop()?.toLowerCase() || ''
  return extToLang[ext] || 'plaintext'
}

export default function Code({ source, path, className = '' }: { source: string; path?: string; className?: string }) {
  registerLangs()
  const lang = path ? langForPath(path) : 'plaintext'
  const [html, setHtml] = useState<string>('')
  useEffect(() => {
    if (lang === 'plaintext' || !hljs.getLanguage(lang)) {
      setHtml(escape(source))
      return
    }
    try {
      const result = hljs.highlight(source, { language: lang, ignoreIllegals: true })
      setHtml(result.value)
    } catch {
      setHtml(escape(source))
    }
  }, [source, lang])
  const lines = source.split('\n').length
  return (
    <div className={'flex bg-bg-subtle rounded-md border border-line overflow-hidden ' + className}>
      <div className="select-none text-fg-subtle text-right text-xs font-mono py-3 pl-3 pr-2 bg-bg-panel min-w-[3em]">
        {Array.from({ length: lines }, (_, i) => (
          <div key={i} className="leading-relaxed">
            {i + 1}
          </div>
        ))}
      </div>
      <pre className="flex-1 overflow-auto py-3 px-4 text-xs leading-relaxed">
        <code className={`language-${lang}`} dangerouslySetInnerHTML={{ __html: html }} />
      </pre>
    </div>
  )
}

function escape(s: string) {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}
