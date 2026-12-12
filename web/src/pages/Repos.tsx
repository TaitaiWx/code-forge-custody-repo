import { Alert, Button, Empty, Input, List, LoadingState, Page, PageHeader, SegmentedControl, Toolbar } from 'minerva-design'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Navigate, useLocation, useNavigate, useNavigationType, useSearchParams } from 'react-router-dom'
import { ApiError, Profile, Repos as RepoApi, type Repo, type User } from '../api'
import CommitActivity from '../components/CommitActivity'
import RepoCard from '../components/RepoCard'
import { Icon } from '../components/Icon'
import { useLang, useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import styles from './Repos.module.css'

export default function Repos({ user }: { user: User }) {
  const t = useT()
  const [lang] = useLang()
  const navigate = useNavigate()
  const { pathname, hash } = useLocation()
  useDocumentTitle(t('repos.title'))
  const [params, setParams] = useSearchParams()
  const [repos, setRepos] = useState<Repo[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const activityRef = useRef<HTMLElement>(null)
  const [activityVisible, setActivityVisible] = useState(false)
  const loadActivity = useCallback(async () => (await Profile.get(user.username)).activity ?? [], [user.username])
  const urlQuery = params.get('q') ?? ''
  const [query, setQuery] = useState(urlQuery)
  const navigationType = useNavigationType()
  useEffect(() => {
    if (navigationType !== 'REPLACE') setQuery(urlQuery)
  }, [urlQuery, navigationType])
  const legacyView = params.get('view')
  const scope = params.get('visibility')
  const visibility = scope === 'private' || scope === 'public' ? scope : 'all'
  const sort = params.get('sort') === 'name' ? 'name' : 'updated'

  function update(values: Record<string, string>) {
    if ('q' in values) setQuery(values.q)
    const next = new URLSearchParams(params)
    for (const [key, value] of Object.entries(values)) {
      if (value) next.set(key, value)
      else next.delete(key)
    }
    setParams(next, { replace: true })
  }

  useEffect(() => {
    let current = true
    setError(null)
    RepoApi.list().then(list => { if (current) setRepos(list ?? []) }).catch(err => {
      if (current) setError(err instanceof ApiError ? err.message : t('common.failed'))
    })
    return () => { current = false }
  }, [attempt, user.id, t])

  const filtered = useMemo(() => {
    const normalized = query.trim().toLowerCase()
    return (repos ?? []).filter(repo =>
      (visibility === 'all' || repo.is_private === (visibility === 'private')) &&
      (repo.owner + '/' + repo.name + ' ' + repo.description).toLowerCase().includes(normalized),
    ).sort((a, b) => sort === 'name'
      ? a.name.localeCompare(b.name)
      : new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime())
  }, [repos, query, visibility, sort])

  const ready = repos !== null && !error
  useEffect(() => {
    if (ready && hash === '#commit-activity') {
      activityRef.current?.focus({ preventScroll: true })
      activityRef.current?.scrollIntoView({ block: 'start' })
    }
  }, [ready, hash])

  useEffect(() => {
    const section = activityRef.current
    if (!ready || !section || activityVisible) return
    if (!('IntersectionObserver' in window)) {
      setActivityVisible(true)
      return
    }
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) {
        setActivityVisible(true)
        observer.disconnect()
      }
    }, { rootMargin: '320px 0px' })
    observer.observe(section)
    return () => observer.disconnect()
  }, [ready, activityVisible, legacyView])

  if (params.get('create') === '1') return <Navigate to="/repos/new" replace />
  if (legacyView !== null) {
    const next = new URLSearchParams(params)
    next.delete('view')
    const anchor = hash || (legacyView === 'activity' ? '#commit-activity' : '')
    return <Navigate replace to={{ pathname, search: next.toString(), hash: anchor }} />
  }
  return (
    <Page className={styles.dashboard}>
      <PageHeader title={t('repos.title')}
        actions={<Button startIcon={<Icon name="plus" size={16} />} onClick={() => navigate('/repos/new')}>{t('repos.new')}</Button>} />
      {error ? <Alert color="danger" action={<Button variant="link" size="small" onClick={() => setAttempt(n => n + 1)}>{t('common.refresh')}</Button>}>{error}</Alert> :
        repos === null ? <LoadingState label={t('common.loading')} /> : (
          <div className={styles.workspace}>
            <section aria-label={t('workbench.directory')} className={styles.panel}>
              {repos.length === 0 ? (
                <Empty size="large" className={styles.empty} icon={<Icon name="repos" size={34} />}
                  title={t('empty.repos.title')} description={t('workbench.firstRepo')}
                  action={<Button startIcon={<Icon name="plus" size={15} />} onClick={() => navigate('/repos/new')}>{t('repo.new.tab.create')}</Button>}
                  secondaryAction={<Button variant="outline" color="neutral" startIcon={<Icon name="import" size={15} />} onClick={() => navigate('/import')}>{t('nav.importRepo')}</Button>}
                />
              ) : <>
                <Toolbar className={styles.filters} aria-label={t('workbench.directory')}>
                  <Input size="small" type="search" value={query} onChange={e => update({ q: e.target.value })}
                    className={styles.filterInput}
                    placeholder={t('dashboard.filter')} aria-label={t('dashboard.filter')} prefix={<Icon name="search" size={15} />} />
                  <SegmentedControl size="small" value={visibility} onChange={value => update({ visibility: value === 'all' ? '' : value })}
                    aria-label={t('repos.field.visibility')} options={['all', 'public', 'private'].map(value => ({ value, label: t('dashboard.visibility.' + value) }))} />
                  <SegmentedControl size="small" value={sort} aria-label={t('dashboard.sort')}
                    onChange={value => update({ sort: value === 'updated' ? '' : value })}
                    options={[{ value: 'updated', label: t('dashboard.sort.updated') }, { value: 'name', label: t('dashboard.sort.name') }]} />
                </Toolbar>
                {filtered.length === 0 ? <Empty size="medium" icon={<Icon name="search" size={24} />} title={t('dashboard.noResults')}
                  description={null} action={<Button variant="outline" size="small" onClick={() => update({ q: '', visibility: '' })}>{t('dashboard.reset')}</Button>} /> :
                  <div className={styles.directoryShell}>
                    <div className={styles.directoryHead}>
                      <strong>{t('workbench.directory')}</strong>
                      <span>{lang === 'zh' ? `共 ${filtered.length} 个仓库` : `${filtered.length} ${filtered.length === 1 ? 'repository' : 'repositories'}`}</span>
                    </div>
                    <List dividers={false} className={styles.directory} aria-label={t('workbench.directory')}>
                      {filtered.map((repo, index) => <li key={repo.id}><RepoCard repo={repo} index={index} showPipelines /></li>)}
                    </List>
                  </div>}
              </>}
            </section>
            <aside id="commit-activity" ref={activityRef} tabIndex={-1} className={styles.activity} aria-label={t('activity.commits.title')}>
              {activityVisible
                ? <CommitActivity compact repos={repos} loadActivity={repos.length ? loadActivity : undefined} weeks={26} limit={12} />
                : <LoadingState label={t('common.loading')} />}
            </aside>
          </div>
        )}
    </Page>
  )
}
