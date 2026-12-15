import { memo, useEffect } from 'react'
import { defaultUrlTransform, type Options } from 'react-markdown'
import rehypeRaw from 'rehype-raw'
import rehypeSanitize, { defaultSchema } from 'rehype-sanitize'
import rehypeSlug from 'rehype-slug'
import { parseSrcset, stringifySrcset } from 'srcset'
import { Repos } from '../api'
import { decodeRepositorySegment, repositoryFilePage } from '../repoPaths'
import { useTheme } from '../theme'
import Markdown from './Markdown'

const prefix = defaultSchema.clobberPrefix ?? 'user-content-'
const plugins: Options['rehypePlugins'] = [
  rehypeRaw,
  rehypeSlug,
  [rehypeSanitize, { ...defaultSchema, strip: ['script', 'style', 'iframe', 'object', 'template'] }],
]

type Props = { owner: string; name: string; revision: string; path: string; children: string }

function PictureSource({ media, srcSet }: { media?: string; srcSet: string }) {
  const { theme } = useTheme()
  const scheme = media?.match(/^\s*\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)\s*$/i)
  if (scheme && scheme[1].toLowerCase() !== theme) return null
  return <source media={scheme ? undefined : media} srcSet={srcSet} />
}

export default memo(function RepositoryMarkdown({ owner, name, revision, path, children }: Props) {
  const base = new URL('/' + path.split('/').map(encodeURIComponent).join('/'), window.location.origin)
  function resolve(value: string, key: string) {
    const url = defaultUrlTransform(value.trim())
    if (!url) return undefined
    if (key === 'href' && url.startsWith('#')) return '#' + prefix + url.slice(1)
    if (/^(?:[a-z][a-z\d+.-]*:|\/\/)/i.test(url)) {
      return key === 'href' || /^(?:https?:)?\/\//i.test(url) ? url : undefined
    }
    if (!URL.canParse(url, base)) return undefined
    const target = new URL(url, base)
    const parts = target.pathname.slice(1).split('/').map(decodeRepositorySegment)
    if (parts.some(part => part.includes('/') || part.includes('\\'))) return undefined
    const file = parts.join('/')
    const destination = key === 'src'
      ? Repos.blobURL(owner, name, revision, file)
      : repositoryFilePage(owner, name, target.pathname.endsWith('/') ? 'tree' : 'blob', revision, file)
    return destination + target.search + target.hash
  }

  useEffect(() => {
    const fragment = decodeRepositorySegment(window.location.hash.slice(1))
    if (!fragment) return
    const id = fragment.startsWith(prefix) ? fragment : prefix + fragment
    document.getElementById(id)?.scrollIntoView()
  }, [path, children])

  return (
    <Markdown rehypePlugins={plugins} urlTransform={resolve} components={{
      source: ({ media, srcSet }) => {
        if (!srcSet) return null
        const images = parseSrcset(srcSet).flatMap(candidate => {
          const url = resolve(candidate.url, 'src')
          return url ? [{ ...candidate, url }] : []
        })
        return images.length ? <PictureSource media={media} srcSet={stringifySrcset(images)} /> : null
      },
    }}>{children}</Markdown>
  )
})
