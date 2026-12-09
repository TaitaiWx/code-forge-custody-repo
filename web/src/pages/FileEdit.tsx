import { Button, FormField, Input, Textarea, TextLink } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Files, Repos as RepoApi } from '../api'
import { useT } from '../i18n'
import { confirm } from '../components/Confirm'
import { repositoryFilePage, repositoryFileParams } from '../repoPaths'
import viewStyles from './FileEdit.module.css'

// Route: /<owner>/<name>/edit/<ref>/<path...>
export default function FileEdit() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  const navigate = useNavigate()
  const t = useT()
  const { ref, path } = repositoryFileParams(loc.pathname)

  const [newPath, setNewPath] = useState('')
  const [content, setContent] = useState('')
  const [message, setMessage] = useState('')
  const [loaded, setLoaded] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const isNew = path === '' || path === 'new'
  const targetPath = isNew ? newPath.trim() : path

  useEffect(() => {
    let current = true
    setLoaded(isNew)
    setContent('')
    setMessage('')
    setNewPath('')
    setError(null)
    if (!isNew) {
      RepoApi.blobText(owner, name, ref, path)
        .then((c) => { if (current) { setContent(c); setLoaded(true) } })
        .catch((e) => { if (current) setError(e instanceof ApiError ? e.message : 'Failed') })
    }
    return () => { current = false }
  }, [owner, name, ref, path, isNew])

  async function save(e: FormEvent) {
    e.preventDefault()
    if (submitting || !loaded || !targetPath) return
    setError(null)
    setSubmitting(true)
    try {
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
          {isNew ? t('file.new') : <>Edit file · <span className={viewStyles['identifier']}>{path}</span></>}
        </h2>
        <TextLink asChild>
          <Link to={repositoryFilePage(owner, name, isNew ? 'tree' : 'blob', ref, isNew ? '' : path)}>{t('common.cancel')}</Link>
        </TextLink>
      </div>
      <div className="quiet-caption">Branch: <span className={viewStyles['identifier-2']}>{ref}</span></div>
      {isNew && (
        <FormField label={t('file.newPath')} required>
          <Input name="file-path" value={newPath} onChange={(event) => setNewPath(event.target.value)} autoFocus required />
        </FormField>
      )}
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
      <FormField label={t('file.commitMessage')}>
        <Input value={message} onChange={(e) => setMessage(e.target.value)} placeholder={targetPath ? `${isNew ? 'Add' : 'Update'} ${targetPath}` : undefined} />
      </FormField>
      {error && <div className={viewStyles['status']}>{error}</div>}
      <div className={viewStyles['split-spaced']}>
        {!isNew && <Button variant="ghost" color="neutral" size="small" type="button" onClick={remove} className={viewStyles['action']} disabled={submitting}>Delete file</Button>}
        <Button variant="solid" size="small" type="submit" disabled={submitting || !loaded || !targetPath}>
          {submitting ? 'Committing…' : 'Commit changes'}
        </Button>
      </div>
    </form>
  )
}
