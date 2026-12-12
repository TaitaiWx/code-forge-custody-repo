import { Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useLocation, useParams } from 'react-router-dom'
import { ApiError, FileOps, type BlameLine, type Commit } from '../api'
import RelativeTime from '../components/RelativeTime'
import { repositoryFilePage, repositoryFileParams, repositoryPage } from '../repoPaths'
import viewStyles from './FileViews.module.css'

export function FileHistoryView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  const { ref, path } = repositoryFileParams(loc.pathname)
  const [commits, setCommits] = useState<Commit[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    setCommits(null)
    setError(null)
    FileOps.history(owner, name, ref, path).then(setCommits).catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, ref, path])

  if (error) return <div className="validation-message">{error}</div>

  return (
    <div className={viewStyles['file-history-view-section']}>
      <div className="code-copy">
        <Link to={repositoryFilePage(owner, name, 'blob', ref, path)} className={viewStyles['file-history-view-link']}>← {path}</Link>
        <span className="secondary-copy"> · history on {ref}</span>
      </div>
      {commits === null ? (
        <div className="quiet-copy">Loading…</div>
      ) : commits.length === 0 ? (
        <div className="supporting-copy">No history.</div>
      ) : (
        <Card padding="none" className="rows">
          {commits.map((c) => (
            <Link key={c.Hash} to={`${repositoryPage(owner, name)}/commits/${c.Hash}`} className={`row-hover ${viewStyles['file-history-view-commit-link']}`}>
              <div className={viewStyles['file-history-view-detail']}>{c.Subject}</div>
              <div className={viewStyles['file-history-view-row']}>
                <span>{c.Hash.slice(0, 7)}</span>
                <span>{c.Author}</span>
                <RelativeTime date={c.Timestamp} />
              </div>
            </Link>
          ))}
        </Card>
      )}
    </div>
  )
}

export function BlameView() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  const { ref, path } = repositoryFileParams(loc.pathname)
  const [lines, setLines] = useState<BlameLine[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    setLines(null)
    setError(null)
    FileOps.blame(owner, name, ref, path).then(setLines).catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, ref, path])

  if (error) return <div className="validation-message">{error}</div>

  return (
    <div className={viewStyles['file-history-view-section']}>
      <div className="code-copy">
        <Link to={repositoryFilePage(owner, name, 'blob', ref, path)} className={viewStyles['file-history-view-link']}>← {path}</Link>
        <span className="secondary-copy"> · blame on {ref}</span>
      </div>
      {lines === null ? (
        <div className="quiet-copy">Loading…</div>
      ) : (
        <Card padding="none" className={viewStyles['blame-view-viewport']}>
          <table className={viewStyles['blame-view-table']}>
            <tbody>
              {lines.map((l) => (
                <tr key={l.line} className={viewStyles['blame-view-table-row']}>
                  <td className={viewStyles['blame-view-cell']}>
                    <Link to={`${repositoryPage(owner, name)}/commits/${l.hash}`} className={viewStyles['blame-view-link']}>{l.hash.slice(0, 7)}</Link>
                  </td>
                  <td className={viewStyles['blame-view-td']}>{l.author}</td>
                  <td className={viewStyles['blame-view-cell-right-aligned']}>{l.line}</td>
                  <td className={viewStyles['blame-view-code-cell']}>{l.text}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </Card>
      )}
    </div>
  )
}
