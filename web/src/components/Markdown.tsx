import { createContext, useContext, useEffect, useState, type ComponentPropsWithoutRef } from 'react'
import ReactMarkdown, { type ExtraProps, type Options } from 'react-markdown'
import remarkGfm from 'remark-gfm'
import hljs from 'highlight.js/lib/core'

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
import viewStyles from './Markdown.module.css'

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

const InPre = createContext(false)

function MarkdownCode({ node, className, children, ...props }: ComponentPropsWithoutRef<'code'> & ExtraProps) {
  const inPre = useContext(InPre)
  if (!inPre) {
    return (
      <code className={viewStyles['markdown-code-code']} {...props}>
        {children}
      </code>
    )
  }
  const m = /language-([\w+-]+)/.exec(className || '')
  const lang = (m && m[1]) || ''
  const source = String(children).replace(/\n$/, '')
  return <HighlightedCode language={lang} source={source} />
}

function isOutline(node: ExtraProps['node']) {
  return node?.children.every(item => {
    if (item.type === 'text') return !item.value.trim()
    if (item.type !== 'element' || item.tagName !== 'li') return false
    const link = item.children.find(child => child.type === 'element')
    return link?.type === 'element' && link.tagName === 'a' && String(link.properties.href).startsWith('#') &&
      item.children.every(child => child === link || (child.type === 'text' && !child.value.trim()) ||
        (child.type === 'element' && child.tagName === 'ul'))
  })
}

type MarkdownProps = Pick<Options, 'rehypePlugins' | 'urlTransform' | 'components'> & { children: string }

export default function Markdown({ children, components, ...options }: MarkdownProps) {
  const proseClass = viewStyles['prose-class']
  return (
    <div className={proseClass}>
      <ReactMarkdown
        remarkPlugins={[remarkGfm]}
        {...options}
        components={{
          h1: ({ node, ...props }) => (
            <h1 className={viewStyles['heading']} {...props} />
          ),
          h2: ({ node, ...props }) => (
            <h2 className={viewStyles['subheading']} {...props} />
          ),
          h3: ({ node, ...props }) => (
            <h3 className={viewStyles['group-heading']} {...props} />
          ),
          h4: ({ node, ...props }) => <h4 className={viewStyles['h4']} {...props} />,
          p: ({ node, ...props }) => <p className={viewStyles['copy']} {...props} />,
          a: ({ node, ...props }) => (
            <a className={viewStyles['link']} target={/^(?:https?:)?\/\//i.test(props.href ?? '') ? '_blank' : undefined} rel="noopener noreferrer" {...props} />
          ),
          ul: ({ node, ...props }) => (
            <ul className={isOutline(node) ? `${viewStyles.list} ${viewStyles.outline}` : viewStyles.list} {...props} />
          ),
          ol: ({ node, ...props }) => <ol className={viewStyles['ordered-list']} {...props} />,
          li: ({ node, ...props }) => <li className={viewStyles['item']} {...props} />,
          blockquote: ({ node, ...props }) => (
            <blockquote className={viewStyles['blockquote']} {...props} />
          ),
          code: MarkdownCode,
          pre: ({ node, ...props }) => (
            <InPre.Provider value={true}>
              <pre className={viewStyles['code']} {...props} />
            </InPre.Provider>
          ),
          table: ({ node, ...props }) => (
            <div className={viewStyles['viewport']}>
              <table className={viewStyles['table']} {...props} />
            </div>
          ),
          th: ({ node, ...props }) => (
            <th className={viewStyles['column-heading']} {...props} />
          ),
          td: ({ node, ...props }) => <td className={viewStyles['cell']} {...props} />,
          hr: ({ node, ...props }) => <hr className={viewStyles['hr']} {...props} />,
          img: ({ node, ...props }) => <img className={viewStyles.image} referrerPolicy="no-referrer" {...props} />,
          ...components,
        }}
      >
        {children}
      </ReactMarkdown>
    </div>
  )
}
