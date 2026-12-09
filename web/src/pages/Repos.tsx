import { Alert, Button, Card, Empty, Input, SegmentedControl, Select, SelectItem } from 'minerva-design'
import { useEffect, useMemo, useState } from 'react'
import { useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, Profile as ProfileApi, Repos as RepoApi, type ActivityEntry, type Repo, type User } from '../api'
import CommitActivity from '../components/CommitActivity'
import RepoCard from '../components/RepoCard'
import { Icon } from '../components/Icon'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import styles from './Repos.module.css'

type Visibility = 'all' | 'public' | 'private'

export default function Repos({ user }: { user: User }) {
  const t = useT()
  const navigate = useNavigate()
  useDocumentTitle(t('repos.title'))
  const [searchParams] = useSearchParams()
  const [repos, setRepos] = useState<Repo[] | null>(null)
  const [userActivity, setUserActivity] = useState<ActivityEntry[]>([])
  const [error, setError] = useState<string | null>(null)
  const [query, setQuery] = useState('')
  const [visibility, setVisibility] = useState<Visibility>('all')
  const [sort, setSort] = useState('updated')

  useEffect(() => {
    if (searchParams.get('create') === '1') {
      navigate('/repos/new', { replace: true })
    }
  }, [searchParams, navigate])

  useEffect(() => {
    ProfileApi.get(user.username)
      .then((res) => setUserActivity(res.activity ?? []))
      .catch(() => setUserActivity([]))
  }, [user.username])

  useEffect(() => {
    let active = true
    RepoApi.list()
      .then((list) => {
        if (active) { setRepos(list ?? []); setError(null) }
      })
      .catch((e) => {
        if (active) setError(e instanceof ApiError ? e.message : 'Failed to load repos')
      })
    return () => { active = false }
  }, [])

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
        <div className={styles.headerActions}>
          <Button
            variant="outline"
            color="neutral"
            size="small"
            onClick={() => navigate('/import')}
            startIcon={<Icon name="import" size={14} />}
          >
            {t('nav.importRepo')}
          </Button>
          <Button
            variant="solid"
            size="small"
            className={styles.newButton}
            onClick={() => navigate('/repos/new')}
            startIcon={<Icon name="plus" size={14} />}
          >
            {t('repos.new')}
          </Button>
        </div>
      </header>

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
              prefix={<Icon name="search" size={14} />}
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
                  <Button variant="solid" size="small" onClick={() => navigate('/repos/new')} startIcon={<Icon name="plus" size={14} />}>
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
          <CommitActivity repos={repos ?? []} activity={userActivity} weeks={22} limit={7} compact />
        </aside>
      </div>
    </div>
  )
}
