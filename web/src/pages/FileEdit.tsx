import { Button, Input, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Files, Repos as RepoApi } from '../api'
import { confirm } from '../components/Confirm'
import { repositoryFilePage, repositoryFileParams } from '../repoPaths'
import viewStyles from './FileEdit.module.css'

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
    <form onSubmit={save} className={viewStyles['form']}>
      <div className={viewStyles['split']}>
        <h2 className={viewStyles['subheading']}>
          {isNew ? 'New file' : 'Edit file'}: <span className={viewStyles['identifier']}>{path}</span>
        </h2>
        <Link to={repositoryFilePage(owner, name, 'blob', ref, path)} className={`btn-ghost ${viewStyles['link']}`}>Cancel</Link>
      </div>
      <div className="quiet-caption">Branch: <span className={viewStyles['identifier-2']}>{ref}</span></div>
      {!loaded ? (
        <div className="quiet-copy">Loading…</div>
      ) : (
        <Textarea
          value={content}
          onChange={(e) => setContent(e.target.value)}
          className={viewStyles['editor']}
          spellCheck={false}
        />
      )}
      <div>
        <label className="label">Commit message</label>
        <Input value={message} onChange={(e) => setMessage(e.target.value)}  placeholder={isNew ? `Add ${path}` : `Update ${path}`} />
      </div>
      {error && <div className={viewStyles['status']}>{error}</div>}
      <div className={viewStyles['split-spaced']}>
        {!isNew && <Button variant="ghost" color="neutral" size="small" type="button" onClick={remove} className={viewStyles['action']} disabled={submitting}>Delete file</Button>}
        <Button variant="solid" size="small" type="submit"  disabled={submitting}>
          {submitting ? 'Committing…' : 'Commit changes'}
        </Button>
      </div>
    </form>
  )
}
