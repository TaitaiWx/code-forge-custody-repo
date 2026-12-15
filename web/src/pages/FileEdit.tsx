import { Alert, Button, FormField, Input, LoadingState } from 'minerva-design'
import { FormEvent, lazy, Suspense, useEffect, useRef, useState } from 'react'
import { useLocation, useNavigate, useParams } from 'react-router-dom'
import { api, ApiError, Files } from '../api'
import { confirm } from '../components/Confirm'
import { Icon } from '../components/Icon'
import { useBranchOptions } from '../components/usePagedRows'
import { useT } from '../i18n'
import { useRepositoryAccess } from '../repoAccess'
import { repositoryFilePage, repositoryFileParams, repositoryPage } from '../repoPaths'
import FileEditTree from './FileEditTree'
import styles from './FileEdit.module.css'

const SourceEditor = lazy(() => import('../components/SourceEditor'))
const messages = {
  zh: {
    denied: '需要仓库写入权限。', open: '打开的文件', select: '从文件树打开文件，或新建文件。',
    discard: '放弃对 {path} 的更改？', leave: '放弃全部未提交的更改？', pending: '本次提交 · {count} 个文件',
    create: '新增', update: '修改', delete: '删除', restore: '撤销删除', deleted: '提交时将删除此文件。',
    invalid: '请为每个新文件填写有效且不重复的路径。', limit: '一次最多可打开 32 个文件。请先关闭其他文件。',
  },
  en: {
    denied: 'Repository write access is required.', open: 'Open files', select: 'Open a file from the tree or create a new one.',
    discard: 'Discard changes to {path}?', leave: 'Discard all uncommitted changes?', pending: 'Files to commit · {count}',
    create: 'Add', update: 'Update', delete: 'Delete', restore: 'Undo deletion', deleted: 'This file will be deleted on commit.',
    invalid: 'Enter a valid, unique path for each new file.', limit: 'Close a file first. You can open up to 32 files.',
  },
}

type Draft = {
  id: number
  path: string
  original?: string
  text: string
  bom?: boolean
  deleted?: boolean
}
type Change = { action: 'create' | 'update'; path: string; content: string } | { action: 'delete'; path: string }

function changeFor(file: Draft): Change | undefined {
  const path = file.original === undefined ? file.path.trim() : file.path
  if (file.deleted) return { action: 'delete', path }
  if (file.original === file.text || (file.original === undefined && !file.text && (!path || path.endsWith('/')))) return
  return { action: file.original === undefined ? 'create' : 'update', path, content: (file.bom ? '\uFEFF' : '') + file.text }
}

export default function FileEdit() {
  const { pathname, search } = useLocation()
  const { owner = '', name = '' } = useParams()
  const { canWrite } = useRepositoryAccess()
  const { ref, path } = repositoryFileParams(pathname)
  const directory = new URLSearchParams(search).get('dir') ?? ''
  const { branches, branchesError, refreshBranches } = useBranchOptions(owner, name, ref, canWrite)
  const commit = branches?.find(branch => branch.name === ref)?.commit
  const t = useT(messages)
  if (!canWrite) return <Alert color="danger">{t('denied')}</Alert>
  if (branchesError || (branches && !commit)) return <Alert color="danger" action={
    <Button size="small" variant="ghost" onClick={refreshBranches}>{t('common.refresh')}</Button>
  }>{branchesError || t('file.conflict')}</Alert>
  if (!commit) return <LoadingState size="small" label={t('common.loading')} />
  return <Workspace key={pathname + search} owner={owner} name={name} branch={ref} commit={commit} path={path} directory={directory} />
}

type WorkspaceProps = { owner: string; name: string; branch: string; commit: string; path: string; directory: string }

function Workspace({ owner, name, branch, commit, path, directory }: WorkspaceProps) {
  const navigate = useNavigate()
  const t = useT(messages)
  const newPath = directory ? directory + '/' : ''
  const [files, setFiles] = useState<Draft[]>(path ? [] : [{ id: 0, path: newPath, text: '' }])
  const [selected, select] = useState(0)
  const nextId = useRef(1)
  const [message, setMessage] = useState('')
  const [error, setError] = useState('')
  const [commitError, setCommitError] = useState('')
  const tabs = useRef<HTMLDivElement>(null)
  const [loading, setLoading] = useState(!!path)
  const [submitting, setSubmitting] = useState(false)
  const pending = useRef<AbortController | null>(null)
  const active = files.find(file => file.id === selected)
  const changes = files.flatMap(file => changeFor(file) ?? [])
  const dirty = changes.length > 0
  const invalid = changes.some(({ action, path }) => {
    if (action !== 'create') return false
    if (!path || path.includes('..') || path.split('/').some(part => !part || part === '.' || part.toLowerCase() === '.git')) return true
    return files.some(file => file.original !== undefined && file.path === path)
      || changes.some(other => other.path.startsWith(path + '/') || path.startsWith(other.path + '/'))
  }) || new Set(changes.map(change => change.path)).size !== changes.length
  const first = changes[0]
  const summary = changes.length > 1 ? `Update ${changes.length} files` : first
    ? `${first.action === 'create' ? 'Add' : first.action === 'delete' ? 'Delete' : 'Update'} ${first.path}` : ''

  function explain(e: unknown) {
    if (e instanceof ApiError && e.status === 409) return t('file.conflict')
    if (e instanceof ApiError) return e.status === 415 ? t('file.unsupported') : e.message
    return t('common.failed')
  }

  async function openFile(target?: string) {
    const existing = files.find(file => target ? file.path === target && file.original !== undefined : file.original === undefined && !changeFor(file))
    if (existing) return select(existing.id)
    if (files.length >= 32) return setError(t('limit'))
    setError('')
    const draft: Draft = { id: nextId.current++, path: target ?? newPath, text: '' }
    if (target) {
      const controller = new AbortController()
      pending.current = controller
      setLoading(true)
      try {
        const result = await Files.open(owner, name, commit, target, controller.signal)
        if (controller.signal.aborted) return
        if (result.commit !== commit) throw new ApiError(409, 'Missing file revision')
        draft.bom = result.text.startsWith('\uFEFF')
        draft.original = draft.text = result.text.replace(/^\uFEFF/, '')
      } catch (e) {
        if (!controller.signal.aborted) setError(explain(e))
        return
      } finally {
        if (!controller.signal.aborted) setLoading(false)
      }
    }
    setFiles(current => [...current, draft])
    select(draft.id)
  }

  useEffect(() => {
    if (path) void openFile(path)
    return () => pending.current?.abort()
  }, [])

  useEffect(() => {
    const bar = tabs.current
    const tab = bar?.querySelector<HTMLElement>('[data-selected="true"]')
    if (!bar || !tab) return
    const left = tab.offsetLeft
    if (left < bar.scrollLeft) bar.scrollLeft = left
    else if (left + tab.offsetWidth > bar.scrollLeft + bar.clientWidth) bar.scrollLeft = left + tab.offsetWidth - bar.clientWidth
  }, [selected])

  useEffect(() => {
    if (!dirty) return
    const warn = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [dirty])

  function edit(fields: Partial<Draft>) {
    setFiles(current => current.map(file => file.id === selected ? { ...file, ...fields } : file))
  }

  async function close(file: Draft) {
    if (changeFor(file) && !(await confirm(t('discard', { path: file.path || t('file.new') })))) return
    const remaining = files.filter(other => other !== file)
    setFiles(remaining)
    if (file === active) select(remaining.at(-1)?.id ?? 0)
    setError('')
  }

  async function cancel() {
    if (dirty && !(await confirm(t('leave')))) return
    navigate(repositoryFilePage(owner, name, path ? 'blob' : 'tree', branch, path || directory))
  }

  async function save(e: FormEvent) {
    e.preventDefault()
    if (!dirty || invalid || submitting || loading) return
    setCommitError('')
    setSubmitting(true)
    const base = { branch, expected_commit: commit, message: message.trim() || summary }
    try {
      if (changes.length > 1) {
        const result = await api.post<{ sha: string }>(`/api/repos${repositoryPage(owner, name)}/files`, { ...base, changes })
        navigate(`${repositoryPage(owner, name)}/commits/${result.sha}`)
      } else if (first.action === 'delete') {
        await Files.remove(owner, name, { ...base, path: first.path })
        navigate(repositoryFilePage(owner, name, 'tree', branch))
      } else {
        await Files.edit(owner, name, { ...base, path: first.path, content: first.content, create_only: first.action === 'create' })
        navigate(repositoryFilePage(owner, name, 'blob', branch, first.path))
      }
    } catch (e) {
      setCommitError(explain(e))
      setSubmitting(false)
    }
  }

  const busy = submitting || loading
  return <form onSubmit={save} className={styles.form}>
    <div className={styles.header}>
      <h2><Icon name="code" />Web IDE</h2>
      <span><Icon name="branch" size={15} />{branch} <code title={commit}>{commit.slice(0, 8)}</code></span>
      <Button type="button" size="small" variant="ghost" color="neutral" disabled={submitting} onClick={cancel}>{t('common.cancel')}</Button>
    </div>
    <div className={styles.workspace}>
      <aside className={styles.explorer} aria-label={t('work.files')}>
        <header>{t('work.files')}
          <Button type="button" size="small" variant="ghost" disabled={busy} onClick={() => openFile()} startIcon={<Icon name="plus" size={14} />}>
            {t('file.new')}
          </Button>
        </header>
        <div className={styles.scroll}>
          <FileEditTree owner={owner} name={name} commit={commit} initialPath={path || newPath}
            active={active?.path} disabled={busy} openFile={openFile} />
        </div>
      </aside>
      <div className={styles.pane}>
        <div ref={tabs} className={styles.tabs} role="group" aria-label={t('open')}>
          {files.map(file => {
            const change = changeFor(file)
            const label = file.path || t('file.new')
            return <div key={file.id} data-selected={active === file}>
              <button type="button" aria-pressed={active === file} title={label} onClick={() => select(file.id)}>
                {change && <strong aria-label={t(change.action)}>{change.action === 'delete' ? '−' : change.action === 'create' ? '+' : '●'}</strong>}
                <span>{label}</span>
              </button>
              <button type="button" disabled={busy} aria-label={t('common.close') + ' ' + label} onClick={() => close(file)}><Icon name="close" size={14} /></button>
            </div>
          })}
        </div>
        {loading && <LoadingState size="small" label={t('common.loading')} />}
        {error && <Alert color="danger" size="small">{error}</Alert>}
        {active ? <>
          {active.original === undefined && <FormField label={t('file.newPath')} required>
            <Input name="file-path" value={active.path} onChange={event => edit({ path: event.target.value })} disabled={submitting} autoFocus />
          </FormField>}
          {active.deleted && <Alert color="warning" size="small">{t('deleted')}</Alert>}
          <Suspense fallback={<LoadingState size="small" label={t('common.loading')} />}>
            <SourceEditor key={active.id} path={active.path} label={active.path || t('file.new')} value={active.text}
              onChange={text => edit({ text })} disabled={submitting || active.deleted} />
          </Suspense>
          {active.original !== undefined && <div>
            <Button type="button" variant="ghost" color={active.deleted ? 'neutral' : 'danger'} size="small"
              disabled={busy} onClick={async () => {
                if (active.deleted || await confirm(t('file.confirmDelete', { path: active.path }))) edit({ deleted: !active.deleted })
              }}>{active.deleted ? t('restore') : t('common.delete')}</Button>
          </div>}
        </> : !loading && <p className="quiet-copy">{t('select')}</p>}
      </div>
    </div>
    {dirty && <section className={styles.summary}>
      <strong>{t('pending', { count: changes.length })}</strong>
      <ul className="record-pairs">
        {changes.map((change, i) => <li key={i}><b>{t(change.action)}</b><code>{change.path || t('file.new')}</code></li>)}
      </ul>
    </section>}
    {invalid && <Alert color="warning" size="small">{t('invalid')}</Alert>}
    {commitError && <Alert color="danger" size="small">{commitError}</Alert>}
    <div className={styles.commit}>
      <FormField label={t('file.commitMessage')}>
        <Input value={message} disabled={submitting} onChange={e => setMessage(e.target.value)} placeholder={summary} />
      </FormField>
      <Button variant="solid" size="small" type="submit" disabled={busy || !dirty || invalid} startIcon={<Icon name="commit" size={16} />}>
        {submitting ? t('common.loading') : t('file.commit')}
      </Button>
    </div>
  </form>
}
