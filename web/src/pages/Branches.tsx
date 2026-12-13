import { Alert, Badge, Button, Card, Empty, Input, Tab, TabList, TabPanel, Tabs } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useOutletContext, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, type Branch, type Repo, type Tag, Tags } from '../api'
import { confirm } from '../components/Confirm'
import { useT } from '../i18n'
import { repositoryFilePage } from '../repoPaths'
import { usePagedRows } from '../components/usePagedRows'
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

  const [total, setTotal] = useState<number>()
  const [tagsLoaded, setTagsLoaded] = useState(false)
  const { page, start, end, pagination } = usePagedRows(tab === 'branches' ? total : tagsLoaded ? tags.length : undefined)
  const branchPage = tab === 'branches' ? page : 1

  useEffect(() => {
    let active = true
    setError(null)
    setBranches([])
    RepoApi.branchPage(owner, name, branchPage)
      .then(result => { if (active) { setBranches(result.items); setTotal(result.total) } })
      .catch(e => { if (active) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { active = false }
  }, [owner, name, branchPage])

  useEffect(() => {
    let active = true
    setTagsLoaded(false)
    Tags.list(owner, name)
      .then(result => { if (active) { setTags(result ?? []); setTagsLoaded(true) } })
      .catch(e => { if (active) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { active = false }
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
      try { setTags(await Tags.list(owner, name)) } catch {}
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className={viewStyles['section']}>
      <header>
        <h2 className={viewStyles['subheading']}>{t('branches.title')}</h2>
      </header>
      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      <Tabs
        value={tab}
        onChange={(next) => setParams(next === 'tags' ? { tab: 'tags' } : {})}
        variant="soft"
        color="primary"
      >
        <TabList>
          <Tab value="branches">{t('branches.tab.branches')} ({total ?? 0})</Tab>
          <Tab value="tags">{t('branches.tab.tags')} ({tags.length})</Tab>
        </TabList>

        <TabPanel value="branches">
          {pagination}
          <Card padding="none" className="rows">
            {branches.length === 0 ? (
              <Empty size="small" description={t('branches.empty')} />
            ) : branches.map((b) => (
              <Link key={b.name} to={repositoryFilePage(owner, name, 'tree', b.name)} className={`row-hover ${viewStyles['toolbar']}`}>
                <span className={viewStyles['identifier']}>{b.name}</span>
                <span className={viewStyles['identifier-compact']}>{b.commit.slice(0, 7)}</span>
              </Link>
            ))}
          </Card>
        </TabPanel>

        <TabPanel value="tags">
          {repo.can_write && (
            <Card padding="none">
              <form onSubmit={createTag} className={viewStyles['form']}>
                <label className={viewStyles['field-label']}>
                  <span className="label">{t('tags.name')}</span>
                  <Input className={viewStyles['field']} value={tagName} onChange={(e) => setTagName(e.target.value)} required disabled={busy} />
                </label>
                <label className={viewStyles['field-label']}>
                  <span className="label">{t('tags.target')}</span>
                  <Input className={viewStyles['field']} value={target} onChange={(e) => setTarget(e.target.value)}
                    placeholder={repo.default_branch} disabled={busy} />
                </label>
                <Button type="submit" variant="solid" size="small" disabled={busy || !tagName.trim()}>{t('tags.create')}</Button>
              </form>
            </Card>
          )}
          {pagination}
          <Card padding="none" className="rows">
            {tags.length === 0 ? (
              <Empty size="small" description={t('tags.empty')} />
            ) : tags.slice(start, end).map((entry) => (
              <div key={entry.name} className={viewStyles['tag-row']}>
                <div>
                  <span className={viewStyles['identifier']}>{entry.name}</span>
                  {entry.protected && <Badge variant="subtle" color="warning" size="small" content={t('tags.protected')} />}
                  {entry.message && <div className={viewStyles['detail-compact']}>{entry.message.slice(0, 100)}</div>}
                </div>
                <div className={viewStyles['row']}>
                  <span className={viewStyles['identifier-compact']}>{(entry.commit || entry.object_id).slice(0, 7)}</span>
                  {entry.can_delete && (
                    <Button variant="ghost" color="danger" size="small" disabled={busy}
                      onClick={() => void deleteTag(entry)}>{t('common.delete')}</Button>
                  )}
                </div>
              </div>
            ))}
          </Card>
        </TabPanel>
      </Tabs>
    </div>
  )
}
