import { Button, Card, Input } from 'minerva-design'
import { type FormEvent, useEffect, useState } from 'react'
import { Link, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, ServiceCatalog, type RepoCatalogEntry, type ServiceCatalogEntry } from '../api'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import viewStyles from './ServiceCatalog.module.css'

const descriptorPath = 'catalog-info.yaml'

function repoURL(entry: ServiceCatalogEntry) {
  return `/${encodeURIComponent(entry.repository.owner)}/${encodeURIComponent(entry.repository.name)}`
}

export function ServiceCatalogPage() {
  const t = useT()
  const [params, setParams] = useSearchParams()
  const [namespace, setNamespace] = useState(params.get('namespace') ?? '')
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
      .then(data => { if (active) setPage(data) })
      .catch(err => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    return () => { active = false }
  }, [query, t])

  useEffect(() => { setNamespace(namespaceFilter) }, [namespaceFilter])

  function showPage(after?: number, filter = namespaceFilter) {
    const next = new URLSearchParams()
    if (filter) next.set('namespace', filter)
    if (after) next.set('after', String(after))
    setParams(next)
  }

  return (
    <section className={viewStyles['service-catalog-page-section']}>
      <h1 className={viewStyles['service-catalog-page-heading']}>{t('nav.catalog')}</h1>
      <form className={viewStyles['service-catalog-page-form']} onSubmit={e => { e.preventDefault(); showPage(undefined, namespace.trim()) }}>
        <label className="supporting-copy">
          {t('catalog.namespace')}
          <Input className={viewStyles['service-catalog-page-field']} value={namespace} onChange={e => setNamespace(e.target.value)} />
        </label>
        <Button variant="outline" color="neutral" size="small"  type="submit">{t('catalog.filter')}</Button>
      </form>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {!error && page === null && <p className="quiet-copy">{t('common.loading')}</p>}
      {page && page.items.length === 0 && <p className="supporting-copy">{t('catalog.empty')}</p>}
      {page && page.items.length > 0 && (
        <Card as="ul" padding="none" className="rows" aria-label={t('nav.catalog')}>
          {page.items.map(entry => (
            <li key={entry.repository.id} className={viewStyles['service-catalog-page-item']}>
              <div className={viewStyles['service-catalog-page-section-2']}>
                <Link className={viewStyles['service-catalog-page-link']} to={`${repoURL(entry)}/catalog`}>
                  {entry.component?.title || entry.component?.name || entry.repository.name}
                </Link>
                <p className={viewStyles['service-catalog-page-description']}>{entry.repository.owner}/{entry.repository.name}</p>
              </div>
              {entry.component ? (
                <div className={viewStyles['service-catalog-page-detail']}>
                  <span className={viewStyles['service-catalog-page-detail-2']}>{entry.component.owner}</span> · {entry.component.lifecycle}
                </div>
              ) : entry.issue && <span className="supporting-copy">{t(`catalog.issue.${entry.issue}`)}</span>}
            </li>
          ))}
        </Card>
      )}
      {(params.has('after') || page?.next) && (
        <nav className={viewStyles['service-catalog-page-catalog-nav']} aria-label={t('nav.catalog')}>
          {params.has('after') && <Button variant="outline" color="neutral" size="small"  onClick={() => showPage()}>{t('common.first')}</Button>}
          {page?.next && <Button variant="outline" color="neutral" size="small"  onClick={() => showPage(page.next)}>{t('common.next')}</Button>}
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
      .then(data => { if (active) setEntry(data) })
      .catch(err => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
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
    <section className={viewStyles['repo-service-catalog-view-section']}>
      <header className={viewStyles['repo-service-catalog-view-toolbar']}>
        <h2 className={viewStyles['repo-service-catalog-view-subheading']}>{component?.title || component?.name || t('nav.catalog')}</h2>
        <Link to="/catalog" className={viewStyles['repo-service-catalog-view-link']}>{t('nav.catalog')}</Link>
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
        <Card padding="none" className={viewStyles['repo-service-catalog-view-section-2']}>
          {component.description && <p className={viewStyles['repo-service-catalog-view-description']}>{component.description}</p>}
          <dl className={viewStyles['repo-service-catalog-view-dl']}>
            <div><dt className="muted-copy">{t('catalog.owner')}</dt><dd className={viewStyles['repo-service-catalog-view-dd']}>{component.owner}</dd></div>
            <div><dt className="muted-copy">{t('catalog.type')}</dt><dd>{component.type}</dd></div>
            <div><dt className="muted-copy">{t('catalog.lifecycle')}</dt><dd>{component.lifecycle}</dd></div>
            {component.system && <div><dt className="muted-copy">{t('catalog.system')}</dt><dd>{component.system}</dd></div>}
          </dl>
          <Link to={manifestURL} className={viewStyles['repo-service-catalog-view-link-compact']}>
            {descriptorPath} · {entry?.revision?.slice(0, 8)}
          </Link>
        </Card>
      )}
      {entry?.can_bootstrap && !entry.registered && (
        <form onSubmit={bootstrap} className={`panel ${viewStyles['repo-service-catalog-view-form']}`}>
          <label className="supporting-copy">
            {t('catalog.owner')}
            <Input className={viewStyles['service-catalog-page-field']} placeholder="group:default/platform" value={serviceOwner}
              onChange={e => setServiceOwner(e.target.value)} maxLength={160} required />
          </label>
          <Button variant="solid" size="small" type="submit"  disabled={busy || !serviceOwner.trim()}>{t('catalog.bootstrap')}</Button>
        </form>
      )}
      {entry?.can_manage && (component || entry.registered) && (
        <Button variant="outline" color="neutral" size="small" type="button"  disabled={busy}
          onClick={() => void update(entry.registered ? 'unregister' : 'register')}>
          {t(entry.registered ? 'catalog.unregister' : 'catalog.register')}
        </Button>
      )}
      {entry?.registered && (
        <div className={viewStyles['repo-service-catalog-view-grid']}>
          <Card padding="none" className={viewStyles['repo-service-catalog-view-section-3']}>
            <Link to={`${base}/pipelines${pipeline ? `/${pipeline.id}` : ''}`} className={viewStyles['repo-service-catalog-view-link-small']}>
              {t('catalog.pipeline')}
            </Link>
            {pipeline ? <p className="supporting-copy">{pipeline.status} · {pipeline.ref} · {pipeline.commit_sha.slice(0, 8)}</p>
              : <p className="supporting-copy">{t('catalog.no_pipeline')}</p>}
          </Card>
          <Card padding="none" className={viewStyles['repo-service-catalog-view-section-3']}>
            <Link to={`${base}/deployments`} className={viewStyles['repo-service-catalog-view-link-small']}>{t('catalog.deployment')}</Link>
            {deployment ? <p className="supporting-copy">{deployment.environment} · {deployment.state} · {deployment.commit_sha.slice(0, 8)}</p>
              : <p className="supporting-copy">{t('catalog.no_deployment')}</p>}
            {deployment?.observation && <p className="supporting-caption">
              Argo CD · {[deployment.observation.sync_status, deployment.observation.health_status].filter(Boolean).join(' · ')} · {new Date(deployment.observation.observed_at).toLocaleString()}
            </p>}
          </Card>
        </div>
      )}
    </section>
  )
}
