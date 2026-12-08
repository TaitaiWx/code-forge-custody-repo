import { Badge, Button, Card, Input, Select, SelectItem } from 'minerva-design'
import { FormEvent, useEffect, useMemo, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { ApiError, csrfHeader, Orgs as OrgsApi, Repos as RepoApi, type Org, type Repo, type User } from '../api'
import RepoCard from '../components/RepoCard'
import { Icon, type IconName } from '../components/Icon'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import styles from './Repos.module.css'

type Visibility = 'all' | 'public' | 'private'

export default function Repos({ user }: { user: User }) {
  const t = useT()
  useDocumentTitle(t('repos.title'))
  const [searchParams, setSearchParams] = useSearchParams()
  const [repos, setRepos] = useState<Repo[] | null>(null)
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

  const publicCount = (repos ?? []).filter((repo) => !repo.is_private).length
  const privateCount = (repos ?? []).length - publicCount
  const activeCount = (repos ?? []).filter((repo) => Date.now() - new Date(repo.updated_at).getTime() < 7 * 86400000).length
  const firstRepo = repos?.[0]

  return (
    <div className={styles.dashboard}>
      <section className={styles.hero}>
        <div className={styles.heroGrid} aria-hidden="true" />
        <div className={styles.heroCopy}>
          <Badge variant="subtle" color="neutral" size="small" className={styles.eyebrow} content="WORKSPACE / OVERVIEW" />
          <h1>{t('dashboard.title')}<em>.</em></h1>
          <p>{t('dashboard.subtitle')}</p>
        </div>
        <Button variant="solid" size="small" className={styles.newButton} onClick={() => showForm ? closeForm() : setShowForm(true)} startIcon={<Icon name={showForm ? 'close' : 'plus'} size={17} />}>
          {showForm ? t('common.cancel') : t('repos.new')}
        </Button>
        <div className={styles.heroFlow} aria-hidden="true">
          {['code', 'pr', 'pipeline', 'deploy'].map((icon, index) => <span key={icon}><Icon name={icon as IconName} size={17} />{index < 3 && <i />}</span>)}
        </div>
        <div className={styles.stats}>
          <Stat value={repos?.length ?? '—'} label={t('dashboard.stats.total')} detail="REPOSITORIES" />
          <Stat value={repos ? activeCount : '—'} label={t('dashboard.stats.active')} detail="LAST 7 DAYS" accent />
          <Stat value={repos ? publicCount : '—'} label={t('dashboard.stats.public')} detail="PUBLIC" />
          <Stat value={repos ? privateCount : '—'} label={t('dashboard.stats.private')} detail="PRIVATE" />
        </div>
      </section>

      {showForm && (
        <form onSubmit={handleCreate} className={`panel ${styles.form}`}>
          <div className={styles.formHeading}>
            <div className={styles.formIcon}><Icon name="repos" size={21} /></div>
            <div><h2>{t('repos.new')}</h2><p>{t('dashboard.form.help')}</p></div>
            <span>01 / REPOSITORY</span>
          </div>
          <div className={styles.grid}>
            <div><label className="label">{t('repos.field.owner')}</label><Select size="small" value={owner} onChange={setOwner}><SelectItem value={user.username}>{user.username} (me)</SelectItem>{orgs.map((o) => <SelectItem key={o.id} value={o.name}>{o.name} (org)</SelectItem>)}</Select></div>
            <div><label className="label">{t('repos.field.name')}</label><Input value={name} onChange={(e) => setName(e.target.value)} placeholder="my-project" pattern="[A-Za-z0-9._\-]+" required autoFocus /></div>
            <div><label className="label">{t('repos.field.visibility')}</label><Select size="small" value={isPrivate ? 'private' : 'public'} onChange={(value) => setIsPrivate(value === 'private')}><SelectItem value="private">{t('repos.visibility.private')}</SelectItem><SelectItem value="public">{t('repos.visibility.public')}</SelectItem></Select></div>
          </div>
          <div><label className="label">{t('repos.field.description')}</label><Input value={description} onChange={(e) => setDescription(e.target.value)} placeholder={t('dashboard.form.description')} /></div>
          <div className={styles.formActions}><Button variant="ghost" color="neutral" size="small" type="button" onClick={closeForm}>{t('common.cancel')}</Button><Button variant="solid" size="small" type="submit" disabled={creating || !name.trim()}>{creating ? t('repos.creating') : t('repos.create')}<Icon name="arrow" size={15} /></Button></div>
        </form>
      )}

      {error && <div className={styles.status}>{error}</div>}

      <div className={styles.workspaceGrid}>
        <section className={styles.repositories}>
          <div className={styles.listHeading}><div><span>YOUR WORK</span><h2>{t('repos.title')}<b aria-hidden="true">{repos?.length ?? 0}</b></h2></div><Link to="/discover">{t('nav.discover')}<Icon name="arrow" size={14} /></Link></div>
          <div className={styles.toolbar}>
            <div className={styles.filterSearch}><Icon name="search" size={15} /><Input value={query} onChange={(e) => setQuery(e.target.value)} placeholder={t('dashboard.filter')} aria-label={t('dashboard.filter')} /></div>
            <div className={styles.visibility} aria-label={t('repos.field.visibility')}>
              {(['all', 'public', 'private'] as Visibility[]).map((item) => (
                <Button
                  key={item}
                  type="button"
                  variant="ghost"
                  color={visibility === item ? 'primary' : 'neutral'}
                  size="small"
                  active={visibility === item}
                  className={visibility === item ? styles.filterActive : ''}
                  onClick={() => setVisibility(item)}
                >
                  {t(`dashboard.visibility.${item}`)}
                </Button>
              ))}
            </div>
            <Select size="small" value={sort} onChange={setSort} className={styles.sort} aria-label={t('dashboard.sort')}><SelectItem value="updated">{t('dashboard.sort.updated')}</SelectItem><SelectItem value="name">{t('dashboard.sort.name')}</SelectItem></Select>
          </div>
          <Card padding="none" className={styles.repoList}>
            {repos === null ? (
              <div className={styles.loading}><span /><span /><span /></div>
            ) : repos.length === 0 ? (
              <EmptyRepos onCreate={() => setShowForm(true)} username={user.username} />
            ) : filtered.length === 0 ? (
              <div className={styles.noResults}><Icon name="search" size={26} /><strong>{t('dashboard.noResults')}</strong><Button variant="link" color="primary" size="small" onClick={() => { setQuery(''); setVisibility('all') }}>{t('dashboard.reset')}</Button></div>
            ) : filtered.map((repo, index) => <RepoCard key={repo.id} repo={repo} index={index} />)}
          </Card>
        </section>

        <aside className={styles.aside}>
          <Card as="section" padding="none" className={styles.workflowCard}>
            <div className={styles.asideHeading}><span>{t('dashboard.workflow')}</span><Icon name="branch" size={17} /></div>
            <p>{t('dashboard.workflow.help')}</p>
            <div className={styles.workflowSteps}>
              <WorkflowStep number="01" icon="code" title={t('dashboard.workflow.code')} to={firstRepo ? `/${firstRepo.owner}/${firstRepo.name}` : '/repos?create=1'} />
              <WorkflowStep number="02" icon="pr" title={t('dashboard.workflow.review')} to={firstRepo ? `/${firstRepo.owner}/${firstRepo.name}/prs` : '/discover'} />
              <WorkflowStep number="03" icon="pipeline" title={t('dashboard.workflow.verify')} to={firstRepo ? `/${firstRepo.owner}/${firstRepo.name}/pipelines` : '/discover'} />
              <WorkflowStep number="04" icon="release" title={t('dashboard.workflow.ship')} to={firstRepo ? `/${firstRepo.owner}/${firstRepo.name}/releases` : '/discover'} last />
            </div>
          </Card>
          <Card as="section" padding="none" className={styles.quickCard}>
            <div className={styles.asideHeading}><span>{t('dashboard.quick')}</span><Icon name="sparkles" size={16} /></div>
            <Link to="/import"><Icon name="import" size={17} /><span>{t('nav.import')}</span><Icon name="chevron" size={13} /></Link>
            <Link to="/packages"><Icon name="packages" size={17} /><span>{t('nav.packages')}</span><Icon name="chevron" size={13} /></Link>
            <Link to="/catalog"><Icon name="catalog" size={17} /><span>{t('nav.catalog')}</span><Icon name="chevron" size={13} /></Link>
          </Card>
          <div className={styles.tip}><Icon name="code" size={16} /><p>{t('dashboard.tip')}</p><kbd>?</kbd></div>
        </aside>
      </div>
    </div>
  )
}

function Stat({ value, label, detail, accent = false }: { value: number | string; label: string; detail: string; accent?: boolean }) {
  return <div className={styles.stat}><span>{label}</span><strong className={accent ? styles.statAccent : ''}>{value}</strong><small>{detail}</small></div>
}

function WorkflowStep({ number, icon, title, to, last = false }: { number: string; icon: IconName; title: string; to: string; last?: boolean }) {
  return <Link to={to} className={styles.workflowStep}><span className={styles.workflowStepIcon}><Icon name={icon} size={16} /></span><span><small>{number}</small><strong>{title}</strong></span><Icon name="arrow" size={13} />{!last && <i />}</Link>
}

function EmptyRepos({ onCreate, username }: { onCreate: () => void; username: string }) {
  const t = useT()
  const host = typeof window !== 'undefined' ? window.location.host : 'host:8080'
  const httpURL = `${typeof window !== 'undefined' ? window.location.protocol : 'http:'}//${host}/${username}/<repo>.git`
  return (
    <div className={styles.empty}>
      <div className={styles.emptyIntro}><div className={styles.emptyIcon}><Icon name="branch" size={28} /></div><div><h3>{t('empty.repos.title')}</h3><p>{t('empty.repos.help')}</p></div></div>
      <ol className={styles.emptySteps}>
        <li><span>01</span><div><strong>{t('empty.repos.step1')}</strong><Button variant="solid" size="small" onClick={onCreate}><Icon name="plus" size={14} />{t('repos.new')}</Button></div></li>
        <li><span>02</span><div><strong>{t('empty.repos.step2')}</strong><Link to="/settings/keys" className="btn-secondary">{t('nav.settings')} · SSH<Icon name="arrow" size={13} /></Link></div></li>
        <li><span>03</span><div><strong>{t('empty.repos.step3')}</strong><code>{`git clone ${httpURL}\ncd <repo>\ngit push origin main`}</code></div></li>
      </ol>
    </div>
  )
}
