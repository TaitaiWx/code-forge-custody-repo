import { Button, FormField, Input, TextLink } from 'minerva-design'
import { FormEvent, lazy, Suspense, useEffect, useState } from 'react'
import { Link, useLocation, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Files } from '../api'
import { useT } from '../i18n'
import { confirm } from '../components/Confirm'
import { repositoryFilePage, repositoryFileParams } from '../repoPaths'
import viewStyles from './FileEdit.module.css'

const SourceEditor = lazy(() => import('../components/SourceEditor'))

export default function FileEdit() {
  const { pathname, search } = useLocation()
  return <EditForm key={pathname + search} />
}

function EditForm() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const loc = useLocation()
  const navigate = useNavigate()
  const t = useT()
  const { ref, path } = repositoryFileParams(loc.pathname)

  const directory = new URLSearchParams(loc.search).get('dir')
  const [newPath, setNewPath] = useState(directory ? directory + '/' : '')
  const [content, setContent] = useState('')
  const [message, setMessage] = useState('')
  const [revision, setRevision] = useState<{ commit: string; text: string }>()
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const isNew = path === ''
  const loaded = isNew || !!revision
  const targetPath = isNew ? newPath.trim() : path

  function explain(e: unknown) {
    if (e instanceof ApiError && e.status === 409) return t('file.conflict')
    if (e instanceof ApiError) return e.status === 415 ? t('file.unsupported') : e.message
    return t('common.failed')
  }

  useEffect(() => {
    if (isNew) return
    const controller = new AbortController()
    Files.open(owner, name, ref, path, controller.signal)
      .then(result => {
        if (!controller.signal.aborted) {
          setRevision(result)
          setContent(result.text.replace(/^\uFEFF/, ''))
        }
      })
      .catch(e => { if (!controller.signal.aborted) setError(explain(e)) })
    return () => controller.abort()
  }, [owner, name, ref, path, isNew])

  const original = revision?.text ?? ''
  const source = (original.startsWith('\uFEFF') ? '\uFEFF' : '') + content
  const changed = isNew || original !== source
  const dirty = changed && (!isNew || content.length > 0)
  useEffect(() => {
    if (!loaded || !dirty || submitting) return
    const warn = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [loaded, dirty, submitting])

  async function save(e: FormEvent) {
    e.preventDefault()
    if (submitting || !loaded || !changed || !targetPath) return
    setError(null)
    setSubmitting(true)
    try {
      const r = await Files.edit(owner, name, {
        branch: ref, path: targetPath,
        expected_commit: revision?.commit, create_only: isNew, content: source,
        message: message || (isNew ? `Add ${targetPath}` : `Update ${targetPath}`),
      })
      navigate(repositoryFilePage(owner, name, 'blob', r.branch, targetPath))
    } catch (e) {
      setError(explain(e))
      setSubmitting(false)
    }
  }
  async function remove() {
    if (!revision || submitting || !(await confirm(t('file.confirmDelete', { path })))) return
    setSubmitting(true)
    try {
      await Files.remove(owner, name, { branch: ref, path, expected_commit: revision.commit, message: message || `Delete ${path}` })
      navigate(repositoryFilePage(owner, name, 'tree', ref, path.split('/').slice(0, -1).join('/')))
    } catch (e) {
      setError(explain(e))
      setSubmitting(false)
    }
  }

  return (
    <form onSubmit={save} className={viewStyles['form']}>
      <div className={viewStyles['split']}>
        <h2 className={viewStyles['subheading']}>
          {isNew ? t('file.new') : <>{t('common.edit')} · <span className={viewStyles['identifier']}>{path}</span></>}
        </h2>
        <TextLink asChild>
          <Link to={repositoryFilePage(owner, name, isNew ? 'tree' : 'blob', ref, isNew ? directory ?? '' : path)}>{t('common.cancel')}</Link>
        </TextLink>
      </div>
      <div className="quiet-caption">{t('work.branch')} · <span className={viewStyles['identifier-mono']}>{ref}</span></div>
      {isNew && (
        <FormField label={t('file.newPath')} required>
          <Input name="file-path" value={newPath} onChange={(event) => setNewPath(event.target.value)} autoFocus required />
        </FormField>
      )}
      {!loaded && !error && <div className="quiet-copy">{t('common.loading')}</div>}
      {loaded && <Suspense fallback={<div className="quiet-copy">{t('common.loading')}</div>}>
        <SourceEditor path={targetPath} label={targetPath || t('file.new')} value={content} onChange={setContent} disabled={submitting} />
      </Suspense>}
      <FormField label={t('file.commitMessage')}>
        <Input value={message} onChange={(e) => setMessage(e.target.value)} placeholder={targetPath ? `${isNew ? 'Add' : 'Update'} ${targetPath}` : undefined} />
      </FormField>
      {error && <div role="alert" className={viewStyles['status']}>{error}</div>}
      <div className={viewStyles['split-spaced']}>
        {!isNew && <Button variant="ghost" color="neutral" size="small" type="button" onClick={remove} className={viewStyles['action']} disabled={submitting || !loaded}>{t('common.delete')}</Button>}
        <Button variant="solid" size="small" type="submit" disabled={submitting || !loaded || !changed || !targetPath}>
          {submitting ? t('common.loading') : t('file.commit')}
        </Button>
      </div>
    </form>
  )
}
