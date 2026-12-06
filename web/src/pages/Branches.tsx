import { FormEvent, useEffect, useState } from 'react'
import { Link, useOutletContext, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, type Branch, type Repo, type Tag, Tags } from '../api'
import { confirm } from '../components/Confirm'
import { useT } from '../i18n'
import { repositoryFilePage } from '../repoPaths'

export default function Branches() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const { repo } = useOutletContext<{ repo: Repo }>()
  const t = useT()
  const [params, setParams] = useSearchParams()
  const [branches, setBranches] = useState<Branch[]>([])
  const [tags, setTags] = useState<Tag[]>([])
  const [error, setError] = useState<string | null>(null)
  const [tagName, setTagName] = useState('')
  const [target, setTarget] = useState('')
  const [busy, setBusy] = useState(false)
  const tab = params.get('tab') === 'tags' ? 'tags' : 'branches'

  useEffect(() => {
    Promise.all([RepoApi.branches(owner, name), Tags.list(owner, name)])
      .then(([b, t]) => { setBranches(b); setTags(t ?? []) })
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name])

  async function createTag(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    setBusy(true)
    setError(null)
    try {
      const tag = await Tags.create(owner, name, tagName.trim(), target.trim())
      setTags((current) => [tag, ...current])
      setTagName('')
      setTarget('')
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function deleteTag(tag: Tag) {
    if (!(await confirm({ title: t('tags.delete', { name: tag.name }), danger: true, requireText: tag.name }))) return
    setError(null)
    setBusy(true)
    try {
      await Tags.remove(owner, name, tag)
      setTags((current) => current.filter((entry) => entry.name !== tag.name))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      try { setTags(await Tags.list(owner, name)) } catch { /* Keep the original error visible. */ }
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="space-y-4">
      <header>
        <h2 className="text-lg font-semibold">Branches & tags</h2>
      </header>
      <nav className="tabs">
        <button onClick={() => setParams({})} className={'tab' + (tab === 'branches' ? ' tab-active' : '')}>Branches ({branches.length})</button>
        <button onClick={() => setParams({ tab: 'tags' })} className={'tab' + (tab === 'tags' ? ' tab-active' : '')}>Tags ({tags.length})</button>
      </nav>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}

      {tab === 'branches' && (
        <div className="panel rows">
          {branches.length === 0 ? (
            <div className="p-6 text-center text-sm text-fg-muted">No branches.</div>
          ) : branches.map((b) => (
            <Link key={b.name} to={repositoryFilePage(owner, name, 'tree', b.name)} className="block p-3 row-hover flex items-center justify-between">
              <span className="font-mono text-sm text-accent">{b.name}</span>
              <span className="font-mono text-xs text-fg-subtle">{b.commit.slice(0, 7)}</span>
            </Link>
          ))}
        </div>
      )}

      {tab === 'tags' && (
        <>
          {repo.can_write && (
            <form onSubmit={createTag} className="panel flex flex-wrap items-end gap-3 p-4">
              <label className="space-y-1">
                <span className="label">{t('tags.name')}</span>
                <input className="input font-mono" value={tagName} onChange={(e) => setTagName(e.target.value)} required disabled={busy} />
              </label>
              <label className="space-y-1">
                <span className="label">{t('tags.target')}</span>
                <input className="input font-mono" value={target} onChange={(e) => setTarget(e.target.value)}
                  placeholder={repo.default_branch} disabled={busy} />
              </label>
              <button className="btn-primary" disabled={busy || !tagName.trim()}>{t('tags.create')}</button>
            </form>
          )}
          <div className="panel rows">
          {tags.length === 0 ? (
            <div className="p-6 text-center text-sm text-fg-muted">
              {t('tags.empty')}
            </div>
          ) : tags.map((entry) => (
            <div key={entry.name} className="p-3 flex items-center justify-between">
              <div>
                <span className="font-mono text-sm text-accent">{entry.name}</span>
                {entry.protected && <span className="ml-2 text-xs text-fg-muted">{t('tags.protected')}</span>}
                {entry.message && <div className="text-xs text-fg-muted mt-1">{entry.message.slice(0, 100)}</div>}
              </div>
              <div className="flex flex-wrap items-center gap-3">
                <span className="font-mono text-xs text-fg-subtle">{(entry.commit || entry.object_id).slice(0, 7)}</span>
                {entry.can_delete && <button className="btn-ghost text-xs text-red-400" disabled={busy}
                  onClick={() => void deleteTag(entry)}>{t('common.delete')}</button>}
              </div>
            </div>
          ))}
          </div>
        </>
      )}
    </div>
  )
}
