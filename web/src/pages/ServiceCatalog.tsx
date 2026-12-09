import { Alert, Button, Card, Input, Select, SelectItem } from 'minerva-design'
import { type FormEvent, useEffect, useMemo, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, ServiceCatalog, type RepoCatalogEntry, type ServiceCatalogEntry } from '../api'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import styles from './ServiceCatalog.module.css'

const descriptorPath = 'catalog-info.yaml'

function repoURL(entry: ServiceCatalogEntry) {
  return `/${encodeURIComponent(entry.repository.owner)}/${encodeURIComponent(entry.repository.name)}`
}

export function ServiceCatalogPage() {
  const t = useT()
  const navigate = useNavigate()
  const [params, setParams] = useSearchParams()
  const [namespace, setNamespace] = useState(params.get('namespace') ?? '')
  const [keyword, setKeyword] = useState('')
  const [lifecycle, setLifecycle] = useState('all')
  const [page, setPage] = useState<{ items: ServiceCatalogEntry[]; next?: number } | null>(null)
  const [error, setError] = useState('')
  const query = params.toString()
  const namespaceFilter = params.get('namespace') ?? ''
  useDocumentTitle(t('nav.catalog'))

  useEffect(() => {
    let active = true
    setPage(null)
    setError('')
    ServiceCatalog.list(new URLSearchParams(query))
      .then((data) => { if (active) setPage(data) })
      .catch((err) => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    return () => { active = false }
  }, [query, t])

  useEffect(() => { setNamespace(namespaceFilter) }, [namespaceFilter])

  function showPage(after?: number, filter = namespaceFilter) {
    const next = new URLSearchParams()
    if (filter) next.set('namespace', filter)
    if (after) next.set('after', String(after))
    setParams(next)
  }

  const filtered = useMemo(() => {
    const q = keyword.trim().toLowerCase()
    return (page?.items ?? []).filter((entry) => {
      const lc = entry.component?.lifecycle?.toLowerCase() ?? ''
      const matchesLifecycle = lifecycle === 'all' || lc === lifecycle
      const hay = `${entry.component?.title ?? ''} ${entry.component?.name ?? ''} ${entry.component?.owner ?? ''} ${entry.repository.owner}/${entry.repository.name}`.toLowerCase()
      return matchesLifecycle && (!q || hay.includes(q))
    })
  }, [page, keyword, lifecycle])

  return (
    <section className={styles.page}>
      <header className={styles.pageHeader}>
        <div className={styles.titleBlock}>
          <div className={styles.titleRow}>
            <h1>{t('nav.catalog')}</h1>
            {page && <span className={styles.count}>{page.items.length}</span>}
          </div>
          <p className={styles.subtitle}>{t('catalog.subtitle')}</p>
        </div>
        <Button variant="solid" size="small" onClick={() => navigate('/repos')} startIcon={<Icon name="repos" size={14} />}>
          {t('catalog.goRepos')}
        </Button>
      </header>

      <Card padding="none" className={styles.toolbarCard}>
        <form
          className={styles.toolbarForm}
          onSubmit={(e) => { e.preventDefault(); showPage(undefined, namespace.trim()) }}
        >
          <Input
            size="small"
            value={keyword}
            onChange={(e) => setKeyword(e.target.value)}
            placeholder={t('catalog.search')}
            prefix={<Icon name="search" size={14} />}
            className={styles.searchField}
          />
          <Input
            size="small"
            value={namespace}
            onChange={(e) => setNamespace(e.target.value)}
            placeholder={t('catalog.namespace')}
            aria-label={t('catalog.namespace')}
            className={styles.namespaceField}
          />
          <Select size="small" value={lifecycle} onChange={setLifecycle} className={styles.lifecycleField} aria-label={t('catalog.lifecycle')}>
            <SelectItem value="all">{t('catalog.lifecycle.all')}</SelectItem>
            <SelectItem value="production">production</SelectItem>
            <SelectItem value="experimental">experimental</SelectItem>
            <SelectItem value="deprecated">deprecated</SelectItem>
          </Select>
          <Button variant="outline" color="neutral" size="small" type="submit">
            {t('catalog.filter')}
          </Button>
        </form>
      </Card>

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}
      {!error && page === null && <p className="quiet-copy">{t('common.loading')}</p>}

      {page && page.items.length === 0 && (
        <Card padding="none" className={styles.emptyCard}>
          <div className={styles.emptyHead}>
            <span className={styles.emptyIcon}><Icon name="catalog" size={20} /></span>
            <div>
              <h2 className={styles.emptyTitle}>{t('catalog.empty.title')}</h2>
              <p className={styles.emptySub}>{t('catalog.empty')}</p>
            </div>
          </div>
          <ol className={styles.steps}>
            <li><span className={styles.stepNum}>01</span><span>{t('catalog.empty.step1')}</span></li>
            <li><span className={styles.stepNum}>02</span><span>{t('catalog.empty.step2')}</span></li>
            <li><span className={styles.stepNum}>03</span><span>{t('catalog.empty.step3')}</span></li>
          </ol>
        </Card>
      )}

      {page && page.items.length > 0 && filtered.length === 0 && (
        <Card padding="none" className={styles.emptyCard}>
          <p className="supporting-copy">{t('dashboard.noResults')}</p>
        </Card>
      )}

      {page && filtered.length > 0 && (
        <Card as="ul" padding="none" className={styles.serviceList} aria-label={t('nav.catalog')}>
          {filtered.map((entry) => (
            <li key={entry.repository.id} className={styles.serviceRow}>
              <div className={styles.serviceMain}>
                <div className={styles.serviceNameRow}>
                  <Link className={styles.serviceLink} to={`${repoURL(entry)}/catalog`}>
                    {entry.component?.title || entry.component?.name || entry.repository.name}
                  </Link>
                  {entry.component?.type && <span className={styles.metaPill}>{entry.component.type}</span>}
                  {entry.component?.system && <span className={styles.metaPill}>{entry.component.system}</span>}
                </div>
                <div className={styles.serviceRepo}>{entry.repository.owner}/{entry.repository.name}</div>
              </div>

              <div className={styles.serviceRight}>
                {entry.component ? (
                  <>
                    <span className={styles.ownerPill}>{entry.component.owner}</span>
                    <span className={styles.lifecyclePill}>{entry.component.lifecycle}</span>
                  </>
                ) : entry.issue ? (
                  <span className="supporting-copy">{t(`catalog.issue.${entry.issue}`)}</span>
                ) : null}
                <Link className={styles.detailArrow} to={`${repoURL(entry)}/catalog`} aria-label={entry.repository.name}>
                  <Icon name="arrow" size={14} />
                </Link>
              </div>
            </li>
          ))}
        </Card>
      )}

      {(params.has('after') || page?.next) && (
        <nav className={styles.pagination} aria-label={t('nav.catalog')}>
          {params.has('after') && (
            <Button variant="outline" color="neutral" size="small" onClick={() => showPage()}>
              {t('common.first')}
            </Button>
          )}
          {page?.next && (
            <Button variant="outline" color="neutral" size="small" onClick={() => showPage(page.next)}>
              {t('common.next')}
            </Button>
          )}
        </nav>
      )}
    </section>
  )
}

export function RepoServiceCatalog() {
  const { owner = '', name = '' } = useParams()
  return <RepoServiceCatalogView key={`${owner}/${name}`} owner={owner} name={name} />
}

function RepoServiceCatalogView({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const [entry, setEntry] = useState<RepoCatalogEntry | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const [serviceOwner, setServiceOwner] = useState('')

  useEffect(() => {
    let active = true
    setEntry(null)
    setError('')
    setServiceOwner('')
    ServiceCatalog.get(owner, name)
      .then((data) => { if (active) setEntry(data) })
      .catch((err) => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    return () => { active = false }
  }, [owner, name, t])

  async function update(action: 'register' | 'unregister' | 'bootstrap') {
    setBusy(true)
    setError('')
    try {
      if (action === 'bootstrap') await ServiceCatalog.bootstrap(owner, name, serviceOwner.trim())
      else await ServiceCatalog[action](owner, name)
      setEntry(await ServiceCatalog.get(owner, name))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  function bootstrap(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    void update('bootstrap')
  }

  const base = entry ? repoURL(entry) : ''
  const manifestURL = entry?.revision ? `${base}/blob/${entry.revision}/${descriptorPath}` : ''
  const component = entry?.component
  const pipeline = entry?.latest_pipeline
  const deployment = entry?.latest_deployment

  return (
    <section className={styles.repoCatalog}>
      <header className={styles.repoCatalogHeader}>
        <h2>{component?.title || component?.name || t('nav.catalog')}</h2>
        <Link to="/catalog" className={styles.backLink}>{t('nav.catalog')}</Link>
      </header>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {!error && !entry && <p className="quiet-copy">{t('common.loading')}</p>}
      {entry && !entry.registered && <p className="supporting-copy">{t('catalog.unregistered')}</p>}
      {entry?.issue && (
        <p className="supporting-copy">
          {t(`catalog.issue.${entry.issue}`)}
          {manifestURL && entry.issue === 'invalid' && <> · <Link to={manifestURL} className="accent-link">{descriptorPath}</Link></>}
        </p>
      )}
      {component && (
        <Card padding="none" className={styles.componentCard}>
          {component.description && <p className={styles.componentDesc}>{component.description}</p>}
          <dl className={styles.componentDl}>
            <div><dt className="muted-copy">{t('catalog.owner')}</dt><dd className={styles.mono}>{component.owner}</dd></div>
            <div><dt className="muted-copy">{t('catalog.type')}</dt><dd>{component.type}</dd></div>
            <div><dt className="muted-copy">{t('catalog.lifecycle')}</dt><dd>{component.lifecycle}</dd></div>
            {component.system && <div><dt className="muted-copy">{t('catalog.system')}</dt><dd>{component.system}</dd></div>}
          </dl>
          <Link to={manifestURL} className={styles.manifestLink}>
            {descriptorPath} · {entry?.revision?.slice(0, 8)}
          </Link>
        </Card>
      )}
      {entry?.can_bootstrap && !entry.registered && (
        <Card padding="none" className={styles.bootstrapCard}>
          <form onSubmit={bootstrap} className={styles.bootstrapForm}>
            <label className={styles.bootstrapLabel}>
              <span className="label">{t('catalog.owner')}</span>
              <Input
                size="small"
                className={styles.mono}
                placeholder="group:default/platform"
                value={serviceOwner}
                onChange={(e) => setServiceOwner(e.target.value)}
                maxLength={160}
                required
              />
            </label>
            <Button variant="solid" size="small" type="submit" disabled={busy || !serviceOwner.trim()}>
              {t('catalog.bootstrap')}
            </Button>
          </form>
        </Card>
      )}
      {entry?.can_manage && (component || entry.registered) && (
        <div>
          <Button
            variant="outline"
            color="neutral"
            size="small"
            type="button"
            disabled={busy}
            onClick={() => void update(entry.registered ? 'unregister' : 'register')}
          >
            {t(entry.registered ? 'catalog.unregister' : 'catalog.register')}
          </Button>
        </div>
      )}
      {entry?.registered && (
        <div className={styles.statusGrid}>
          <Card padding="none" className={styles.statusCard}>
            <Link to={`${base}/pipelines${pipeline ? `/${pipeline.id}` : ''}`} className={styles.statusTitle}>
              {t('catalog.pipeline')}
            </Link>
            {pipeline ? (
              <p className="supporting-copy">{pipeline.status} · {pipeline.ref} · {pipeline.commit_sha.slice(0, 8)}</p>
            ) : (
              <p className="supporting-copy">{t('catalog.no_pipeline')}</p>
            )}
          </Card>
          <Card padding="none" className={styles.statusCard}>
            <Link to={`${base}/deployments`} className={styles.statusTitle}>{t('catalog.deployment')}</Link>
            {deployment ? (
              <p className="supporting-copy">{deployment.environment} · {deployment.state} · {deployment.commit_sha.slice(0, 8)}</p>
            ) : (
              <p className="supporting-copy">{t('catalog.no_deployment')}</p>
            )}
            {deployment?.observation && (
              <p className="supporting-caption">
                Argo CD · {[deployment.observation.sync_status, deployment.observation.health_status].filter(Boolean).join(' · ')} · {new Date(deployment.observation.observed_at).toLocaleString()}
              </p>
            )}
          </Card>
        </div>
      )}
    </section>
  )
}
