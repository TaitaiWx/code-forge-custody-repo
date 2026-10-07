import { useEffect, useState } from 'react'
import { Link, useLocation, useParams } from 'react-router-dom'
import { ApiError, FileOps, type BlameLine, type Commit } from '../api'
import RelativeTime from '../components/RelativeTime'

function pathFromLocation(loc: { pathname: string }, segIdx: number) {
  return loc.pathname.split('/').filter(Boolean).slice(segIdx).join('/')
}

export function FileHistoryView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  // path: /<owner>/<name>/history/<ref>/<path...>
  const segs = loc.pathname.split('/').filter(Boolean)
  const ref = segs[3] || ''
  const path = segs.slice(4).join('/')
  const [commits, setCommits] = useState<Commit[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    setCommits(null)
    setError(null)
    FileOps.history(owner, name, ref, path).then(setCommits).catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, ref, path])

  if (error) return <div className="text-sm text-red-400">{error}</div>

  return (
    <div className="space-y-3">
      <div className="text-sm font-mono">
        <Link to={`/${owner}/${name}/blob/${ref}/${path}`} className="text-fg-muted hover:text-fg">← {path}</Link>
        <span className="text-fg-subtle"> · history on {ref}</span>
      </div>
      {commits === null ? (
        <div className="text-sm text-fg-subtle">Loading…</div>
      ) : commits.length === 0 ? (
        <div className="text-sm text-fg-muted">No history.</div>
      ) : (
        <div className="panel rows">
          {commits.map((c) => (
            <Link key={c.Hash} to={`/${owner}/${name}/commits/${c.Hash}`} className="block px-4 py-3 row-hover">
              <div className="text-sm text-fg">{c.Subject}</div>
              <div className="text-xs text-fg-subtle mt-1 font-mono flex gap-3">
                <span>{c.Hash.slice(0, 7)}</span>
                <span>{c.Author}</span>
                <RelativeTime date={c.Timestamp} />
              </div>
            </Link>
          ))}
        </div>
      )}
    </div>
  )
}

export function BlameView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  const segs = loc.pathname.split('/').filter(Boolean)
  const ref = segs[3] || ''
  const path = segs.slice(4).join('/')
  const [lines, setLines] = useState<BlameLine[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    setLines(null)
    setError(null)
    FileOps.blame(owner, name, ref, path).then(setLines).catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, ref, path])

  if (error) return <div className="text-sm text-red-400">{error}</div>

  return (
    <div className="space-y-3">
      <div className="text-sm font-mono">
        <Link to={`/${owner}/${name}/blob/${ref}/${path}`} className="text-fg-muted hover:text-fg">← {path}</Link>
        <span className="text-fg-subtle"> · blame on {ref}</span>
      </div>
      {lines === null ? (
        <div className="text-sm text-fg-subtle">Loading…</div>
      ) : (
        <div className="panel overflow-auto">
          <table className="w-full text-xs font-mono">
            <tbody>
              {lines.map((l) => (
                <tr key={l.line} className="hover:bg-bg-hover">
                  <td className="px-3 py-1 text-right text-fg-subtle bg-bg-subtle/60 whitespace-nowrap select-none w-20">
                    <Link to={`/${owner}/${name}/commits/${l.hash}`} className="hover:text-accent">{l.hash.slice(0, 7)}</Link>
                  </td>
                  <td className="px-2 py-1 text-fg-subtle text-right bg-bg-subtle/60 w-32 truncate">{l.author}</td>
                  <td className="px-2 py-1 text-right text-fg-subtle bg-bg-subtle/60 select-none w-12">{l.line}</td>
                  <td className="px-3 py-1 text-fg whitespace-pre">{l.text}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  )
}
