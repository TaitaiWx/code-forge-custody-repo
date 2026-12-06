import { FormEvent, useEffect, useState } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Files, Repos as RepoApi } from '../api'
import { confirm } from '../components/Confirm'
import { repositoryFilePage, repositoryFileParams } from '../repoPaths'

// Route: /<owner>/<name>/edit/<ref>/<path...>
export default function FileEdit() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  const navigate = useNavigate()
  const { ref, path } = repositoryFileParams(loc.pathname)

  const [content, setContent] = useState('')
  const [message, setMessage] = useState('')
  const [loaded, setLoaded] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const isNew = path === '' || path === 'new'

  useEffect(() => {
    if (isNew) { setLoaded(true); return }
    RepoApi.blobText(owner, name, ref, path)
      .then((c) => { setContent(c); setLoaded(true) })
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, ref, path, isNew])

  async function save(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const targetPath = isNew ? prompt('New file path:', '') || '' : path
      const r = await Files.edit(owner, name, {
        branch: ref, path: targetPath,
        content, message: message || (isNew ? `Add ${targetPath}` : `Update ${targetPath}`),
      })
      navigate(repositoryFilePage(owner, name, 'blob', r.branch, targetPath))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Save failed')
      setSubmitting(false)
    }
  }
  async function remove() {
    if (!(await confirm(`Delete ${path}?`))) return
    setSubmitting(true)
    try {
      await Files.remove(owner, name, { branch: ref, path, message: message || `Delete ${path}` })
      navigate(repositoryFilePage(owner, name, 'tree', ref, path.split('/').slice(0, -1).join('/')))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Delete failed')
      setSubmitting(false)
    }
  }

  return (
    <form onSubmit={save} className="space-y-4">
      <div className="flex items-baseline justify-between">
        <h2 className="text-lg font-semibold">
          {isNew ? 'New file' : 'Edit file'}: <span className="font-mono text-accent">{path}</span>
        </h2>
        <Link to={repositoryFilePage(owner, name, 'blob', ref, path)} className="btn-ghost text-xs">Cancel</Link>
      </div>
      <div className="text-xs text-fg-subtle">Branch: <span className="font-mono">{ref}</span></div>
      {!loaded ? (
        <div className="text-sm text-fg-subtle">Loading…</div>
      ) : (
        <textarea
          value={content}
          onChange={(e) => setContent(e.target.value)}
          className="input font-mono text-xs h-96"
          spellCheck={false}
        />
      )}
      <div>
        <label className="label">Commit message</label>
        <input value={message} onChange={(e) => setMessage(e.target.value)} className="input" placeholder={isNew ? `Add ${path}` : `Update ${path}`} />
      </div>
      {error && <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">{error}</div>}
      <div className="flex justify-between gap-2">
        {!isNew && <button type="button" onClick={remove} className="btn-ghost text-red-400" disabled={submitting}>Delete file</button>}
        <button type="submit" className="btn-primary" disabled={submitting}>
          {submitting ? 'Committing…' : 'Commit changes'}
        </button>
      </div>
    </form>
  )
}
