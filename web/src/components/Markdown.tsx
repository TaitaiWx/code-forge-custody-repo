import { useEffect, useState, type ComponentPropsWithoutRef } from 'react'
import ReactMarkdown, { type ExtraProps } from 'react-markdown'
import remarkGfm from 'remark-gfm'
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
import md from 'highlight.js/lib/languages/markdown'
import sql from 'highlight.js/lib/languages/sql'
import rust from 'highlight.js/lib/languages/rust'
import java from 'highlight.js/lib/languages/java'
import dockerfile from 'highlight.js/lib/languages/dockerfile'
import { useTheme } from '../theme'

let registered = false
function registerLangs() {
  if (registered) return
  hljs.registerLanguage('javascript', javascript); hljs.registerLanguage('js', javascript)
  hljs.registerLanguage('typescript', typescript); hljs.registerLanguage('ts', typescript); hljs.registerLanguage('tsx', typescript); hljs.registerLanguage('jsx', javascript)
  hljs.registerLanguage('go', go)
  hljs.registerLanguage('python', python); hljs.registerLanguage('py', python)
  hljs.registerLanguage('bash', bash); hljs.registerLanguage('sh', bash); hljs.registerLanguage('shell', bash); hljs.registerLanguage('zsh', bash)
  hljs.registerLanguage('json', json)
  hljs.registerLanguage('yaml', yaml); hljs.registerLanguage('yml', yaml)
  hljs.registerLanguage('xml', xml); hljs.registerLanguage('html', xml)
  hljs.registerLanguage('css', css)
  hljs.registerLanguage('markdown', md)
  hljs.registerLanguage('sql', sql)
  hljs.registerLanguage('rust', rust); hljs.registerLanguage('rs', rust)
  hljs.registerLanguage('java', java)
  hljs.registerLanguage('dockerfile', dockerfile)
  registered = true
}

function HighlightedCode({ language, source }: { language: string; source: string }) {
  registerLangs()
  const [html, setHtml] = useState<string>('')
  useEffect(() => {
    if (!language || !hljs.getLanguage(language)) {
      setHtml(escapeHTML(source))
      return
    }
    try {
      setHtml(hljs.highlight(source, { language, ignoreIllegals: true }).value)
    } catch {
      setHtml(escapeHTML(source))
    }
  }, [source, language])
  return <code className={`language-${language || 'plaintext'} hljs`} dangerouslySetInnerHTML={{ __html: html }} />
}

function escapeHTML(s: string) {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;')
}

// react-markdown v9 no longer passes `inline`; kept optional so the existing
// branch type-checks without changing rendering.
type MarkdownCodeProps = ComponentPropsWithoutRef<'code'> & ExtraProps & { inline?: boolean }

export default function Markdown({ children }: { children: string }) {
  const { theme } = useTheme()
  // Tailwind typography is opt-in; we keep our manual element styling so the
  // wrapper just toggles invert for dark mode (where prose-invert flips text colors).
  const proseClass = theme === 'dark' ? 'prose-sm prose-invert max-w-none' : 'prose-sm max-w-none'
  return (
    <div className={proseClass}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        components={{
          h1: ({ node, ...props }) => (
            <h1 className="text-2xl font-semibold tracking-tight mt-6 mb-3 pb-2" {...props} />
          ),
          h2: ({ node, ...props }) => (
            <h2 className="text-xl font-semibold tracking-tight mt-5 mb-2 pb-1" {...props} />
          ),
          h3: ({ node, ...props }) => (
            <h3 className="text-lg font-semibold mt-4 mb-2" {...props} />
          ),
          h4: ({ node, ...props }) => <h4 className="text-base font-semibold mt-3 mb-1" {...props} />,
          p: ({ node, ...props }) => <p className="my-2 text-fg leading-relaxed" {...props} />,
          a: ({ node, ...props }) => (
            <a className="text-accent underline-offset-2 hover:underline" target={(props.href || '').startsWith('http') ? '_blank' : undefined} rel="noopener" {...props} />
          ),
          ul: ({ node, ...props }) => <ul className="my-2 ml-6 list-disc text-fg" {...props} />,
          ol: ({ node, ...props }) => <ol className="my-2 ml-6 list-decimal text-fg" {...props} />,
          li: ({ node, ...props }) => <li className="my-1" {...props} />,
          blockquote: ({ node, ...props }) => (
            <blockquote className="my-3 px-4 py-2 rounded-md bg-bg-subtle ring-1 ring-line text-fg-muted" {...props} />
          ),
          code: ({ node, inline, className, children, ...props }: MarkdownCodeProps) => {
            // Inline `code`
            if (inline) {
              return (
                <code className="px-1.5 py-0.5 rounded bg-bg-hover text-[0.92em] font-mono" {...props}>
                  {children}
                </code>
              )
            }
            // Fenced ```lang ... ```
            const m = /language-([\w+-]+)/.exec(className || '')
            const lang = (m && m[1]) || ''
            const source = String(children).replace(/\n$/, '')
            return <HighlightedCode language={lang} source={source} />
          },
          pre: ({ node, ...props }) => (
            <pre className="my-3 p-3 rounded-md bg-bg-subtle border border-line overflow-x-auto text-xs" {...props} />
          ),
          table: ({ node, ...props }) => (
            <div className="overflow-x-auto my-3">
              <table className="min-w-full border-collapse text-sm" {...props} />
            </div>
          ),
          th: ({ node, ...props }) => (
            <th className="border border-line bg-bg-subtle px-3 py-1.5 text-left font-medium" {...props} />
          ),
          td: ({ node, ...props }) => <td className="border border-line px-3 py-1.5" {...props} />,
          hr: ({ node, ...props }) => <hr className="my-4 h-px border-0 bg-line" {...props} />,
          img: ({ node, ...props }) => <img className="max-w-full rounded" {...props} />,
        }}
      >
        {children}
      </ReactMarkdown>
    </div>
  )
}
