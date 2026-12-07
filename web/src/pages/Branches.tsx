import { Button, Card, Input } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useOutletContext, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, type Branch, type Repo, type Tag, Tags } from '../api'
import { confirm } from '../components/Confirm'
import { useT } from '../i18n'
import { repositoryFilePage } from '../repoPaths'
import viewStyles from './Branches.module.css'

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
    <div className={viewStyles['section']}>
      <header>
        <h2 className={viewStyles['subheading']}>Branches & tags</h2>
      </header>
      <nav className="tabs">
        <Button variant="ghost" color="neutral" size="small" onClick={() => setParams({})} className={'tab' + (tab === 'branches' ? ' tab-active' : '')}>Branches ({branches.length})</Button>
        <Button variant="ghost" color="neutral" size="small" onClick={() => setParams({ tab: 'tags' })} className={'tab' + (tab === 'tags' ? ' tab-active' : '')}>Tags ({tags.length})</Button>
      </nav>
      {error && <p role="alert" className="validation-message">{error}</p>}

      {tab === 'branches' && (
        <Card padding="none" className="rows">
          {branches.length === 0 ? (
            <div className={viewStyles['detail']}>No branches.</div>
          ) : branches.map((b) => (
            <Link key={b.name} to={repositoryFilePage(owner, name, 'tree', b.name)} className={`row-hover ${viewStyles['toolbar']}`}>
              <span className={viewStyles['identifier']}>{b.name}</span>
              <span className={viewStyles['identifier-compact']}>{b.commit.slice(0, 7)}</span>
            </Link>
          ))}
        </Card>
      )}

      {tab === 'tags' && (
        <>
          {repo.can_write && (
            <form onSubmit={createTag} className={`panel ${viewStyles['form']}`}>
              <label className={viewStyles['field-label']}>
                <span className="label">{t('tags.name')}</span>
                <Input className={viewStyles['field']} value={tagName} onChange={(e) => setTagName(e.target.value)} required disabled={busy} />
              </label>
              <label className={viewStyles['field-label']}>
                <span className="label">{t('tags.target')}</span>
                <Input className={viewStyles['field']} value={target} onChange={(e) => setTarget(e.target.value)}
                  placeholder={repo.default_branch} disabled={busy} />
              </label>
              <Button type="submit" variant="solid" size="small"  disabled={busy || !tagName.trim()}>{t('tags.create')}</Button>
            </form>
          )}
          <Card padding="none" className="rows">
          {tags.length === 0 ? (
            <div className={viewStyles['detail']}>
              {t('tags.empty')}
            </div>
          ) : tags.map((entry) => (
            <div key={entry.name} className={viewStyles['toolbar-2']}>
              <div>
                <span className={viewStyles['identifier']}>{entry.name}</span>
                {entry.protected && <span className={viewStyles['caption']}>{t('tags.protected')}</span>}
                {entry.message && <div className={viewStyles['detail-compact']}>{entry.message.slice(0, 100)}</div>}
              </div>
              <div className={viewStyles['row']}>
                <span className={viewStyles['identifier-compact']}>{(entry.commit || entry.object_id).slice(0, 7)}</span>
                {entry.can_delete && <Button variant="ghost" color="neutral" size="small" className="validation-caption" disabled={busy}
                  onClick={() => void deleteTag(entry)}>{t('common.delete')}</Button>}
              </div>
            </div>
          ))}
          </Card>
        </>
      )}
    </div>
  )
}
