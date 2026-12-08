import { Alert, Button, Card, Empty, Input, SegmentedControl, Select, SelectItem } from 'minerva-design'
import { FormEvent, useEffect, useMemo, useState } from 'react'
import { useSearchParams } from 'react-router-dom'
import { ApiError, csrfHeader, Orgs as OrgsApi, Profile as ProfileApi, Repos as RepoApi, type ActivityEntry, type Org, type Repo, type User } from '../api'
import CommitActivity from '../components/CommitActivity'
import RepoCard from '../components/RepoCard'
import { Icon } from '../components/Icon'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import styles from './Repos.module.css'

type Visibility = 'all' | 'public' | 'private'

export default function Repos({ user }: { user: User }) {
  const t = useT()
  useDocumentTitle(t('repos.title'))
  const [searchParams, setSearchParams] = useSearchParams()
  const [repos, setRepos] = useState<Repo[] | null>(null)
  const [userActivity, setUserActivity] = useState<ActivityEntry[]>([])
  const [error, setError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [showForm, setShowForm] = useState(searchParams.get('create') === '1')
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [isPrivate, setIsPrivate] = useState(true)
  const [owner, setOwner] = useState(user.username)
  const [orgs, setOrgs] = useState<Org[]>([])
  const [query, setQuery] = useState('')
  const [visibility, setVisibility] = useState<Visibility>('all')
  const [sort, setSort] = useState('updated')

  useEffect(() => { OrgsApi.mine().then(setOrgs).catch(() => setOrgs([])) }, [])
  useEffect(() => {
    ProfileApi.get(user.username)
      .then((res) => setUserActivity(res.activity ?? []))
      .catch(() => setUserActivity([]))
  }, [user.username])
  useEffect(() => { if (searchParams.get('create') === '1') setShowForm(true) }, [searchParams])

  async function refresh() {
    try {
      const list = await RepoApi.list()
      setRepos(list ?? [])
      setError(null)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load repos')
    }
  }

  useEffect(() => { refresh() }, [])

  function closeForm() {
    setShowForm(false)
    if (searchParams.has('create')) setSearchParams({}, { replace: true })
  }

  async function handleCreate(e: FormEvent) {
    e.preventDefault()
    setCreating(true)
    setError(null)
    try {
      const r = await fetch('/api/repos', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json', ...(await csrfHeader()) },
        body: JSON.stringify({
          name: name.trim(), description: description.trim(), is_private: isPrivate,
          owner: owner !== user.username ? owner : '',
        }),
      })
      if (!r.ok) throw new ApiError(r.status, (await r.json()).error || 'Create failed')
      setName('')
      setDescription('')
      closeForm()
      await refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'Create failed')
    } finally {
      setCreating(false)
    }
  }

  const filtered = useMemo(() => {
    const normalized = query.trim().toLowerCase()
    return (repos ?? []).filter((repo) => {
      const matchesQuery = !normalized || `${repo.owner}/${repo.name} ${repo.description}`.toLowerCase().includes(normalized)
      const matchesVisibility = visibility === 'all' || (visibility === 'private' ? repo.is_private : !repo.is_private)
      return matchesQuery && matchesVisibility
    }).sort((a, b) => sort === 'name'
      ? a.name.localeCompare(b.name)
      : new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime())
  }, [repos, query, visibility, sort])

  return (
    <div className={styles.dashboard}>
      <header className={styles.pageHeader}>
        <div className={styles.titleGroup}>
          <h1>{t('repos.title')}</h1>
          <span className={styles.count}>{repos?.length ?? 0}</span>
        </div>
        <Button
          variant="solid"
          size="small"
          className={styles.newButton}
          onClick={() => showForm ? closeForm() : setShowForm(true)}
          startIcon={<Icon name={showForm ? 'close' : 'plus'} size={15} />}
        >
          {showForm ? t('common.cancel') : t('repos.new')}
        </Button>
      </header>

      {showForm && (
        <form onSubmit={handleCreate} className={`panel ${styles.form}`}>
          <div className={styles.formHeading}>
            <h2>{t('repos.new')}</h2>
          </div>
          <div className={styles.grid}>
            <div>
              <label className="label">{t('repos.field.owner')}</label>
              <Select size="small" value={owner} onChange={setOwner}>
                <SelectItem value={user.username}>{user.username}</SelectItem>
                {orgs.map((o) => <SelectItem key={o.id} value={o.name}>{o.name}</SelectItem>)}
              </Select>
            </div>
            <div>
              <label className="label">{t('repos.field.name')}</label>
              <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="my-project" pattern="[A-Za-z0-9._\-]+" required autoFocus />
            </div>
            <div>
              <label className="label">{t('repos.field.visibility')}</label>
              <Select size="small" value={isPrivate ? 'private' : 'public'} onChange={(value) => setIsPrivate(value === 'private')}>
                <SelectItem value="private">{t('repos.visibility.private')}</SelectItem>
                <SelectItem value="public">{t('repos.visibility.public')}</SelectItem>
              </Select>
            </div>
          </div>
          <div>
            <label className="label">{t('repos.field.description')}</label>
            <Input value={description} onChange={(e) => setDescription(e.target.value)} placeholder={t('dashboard.form.description')} />
          </div>
          <div className={styles.formActions}>
            <Button variant="ghost" color="neutral" size="small" type="button" onClick={closeForm}>{t('common.cancel')}</Button>
            <Button variant="solid" size="small" type="submit" disabled={creating || !name.trim()}>
              {creating ? t('repos.creating') : t('repos.create')}
            </Button>
          </div>
        </form>
      )}

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

      <div className={styles.workspaceGrid}>
        <section className={styles.repositories}>
          <div className={styles.toolbar}>
            <Input
              size="small"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={t('dashboard.filter')}
              aria-label={t('dashboard.filter')}
              prefix={<Icon name="search" size={15} />}
              className={styles.filterSearch}
            />
            <SegmentedControl<Visibility>
              size="small"
              value={visibility}
              onChange={setVisibility}
              aria-label={t('repos.field.visibility')}
              className={styles.visibility}
              options={(['all', 'public', 'private'] as Visibility[]).map((item) => ({
                value: item,
                label: t(`dashboard.visibility.${item}`),
              }))}
            />
            <Select size="small" value={sort} onChange={setSort} className={styles.sort} aria-label={t('dashboard.sort')}>
              <SelectItem value="updated">{t('dashboard.sort.updated')}</SelectItem>
              <SelectItem value="name">{t('dashboard.sort.name')}</SelectItem>
            </Select>
          </div>
          <Card padding="none" className={styles.repoList}>
            {repos === null ? (
              <div className={styles.loading}><span /><span /><span /></div>
            ) : repos.length === 0 ? (
              <Empty
                size="small"
                icon={<Icon name="repos" size={24} />}
                description={t('empty.repos.title')}
                action={
                  <Button variant="solid" size="small" onClick={() => setShowForm(true)} startIcon={<Icon name="plus" size={14} />}>
                    {t('repos.new')}
                  </Button>
                }
              />
            ) : filtered.length === 0 ? (
              <Empty
                size="small"
                icon={<Icon name="search" size={24} />}
                description={t('dashboard.noResults')}
                action={
                  <Button variant="link" color="primary" size="small" onClick={() => { setQuery(''); setVisibility('all') }}>
                    {t('dashboard.reset')}
                  </Button>
                }
              />
            ) : filtered.map((repo, index) => <RepoCard key={repo.id} repo={repo} index={index} />)}
          </Card>
        </section>

        <aside className={styles.aside}>
          <CommitActivity repos={repos ?? []} activity={userActivity} weeks={16} limit={8} compact />
        </aside>
      </div>
    </div>
  )
}
