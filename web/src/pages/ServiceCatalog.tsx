import { type FormEvent, useEffect, useState } from 'react'
import { Link, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, ServiceCatalog, type RepoCatalogEntry, type ServiceCatalogEntry } from '../api'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'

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
    <section className="space-y-5">
      <h1 className="text-xl font-semibold tracking-tight">{t('nav.catalog')}</h1>
      <form className="flex flex-wrap items-end gap-2" onSubmit={e => { e.preventDefault(); showPage(undefined, namespace.trim()) }}>
        <label className="text-sm text-fg-muted">
          {t('catalog.namespace')}
          <input className="input mt-1" value={namespace} onChange={e => setNamespace(e.target.value)} />
        </label>
        <button className="btn-secondary" type="submit">{t('catalog.filter')}</button>
      </form>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {!error && page === null && <p className="text-sm text-fg-subtle">{t('common.loading')}</p>}
      {page && page.items.length === 0 && <p className="text-sm text-fg-muted">{t('catalog.empty')}</p>}
      {page && page.items.length > 0 && (
        <ul className="panel rows" aria-label={t('nav.catalog')}>
          {page.items.map(entry => (
            <li key={entry.repository.id} className="flex flex-col gap-2 px-4 py-3 sm:flex-row sm:items-baseline sm:justify-between">
              <div className="min-w-0 space-y-1">
                <Link className="font-medium text-accent hover:underline" to={`${repoURL(entry)}/catalog`}>
                  {entry.component?.title || entry.component?.name || entry.repository.name}
                </Link>
                <p className="text-sm text-fg-muted break-words">{entry.repository.owner}/{entry.repository.name}</p>
              </div>
              {entry.component ? (
                <div className="text-sm text-fg-muted break-all">
                  <span className="font-medium text-fg">{entry.component.owner}</span> · {entry.component.lifecycle}
                </div>
              ) : entry.issue && <span className="text-sm text-fg-muted">{t(`catalog.issue.${entry.issue}`)}</span>}
            </li>
          ))}
        </ul>
      )}
      {(params.has('after') || page?.next) && (
        <nav className="flex gap-2" aria-label={t('nav.catalog')}>
          {params.has('after') && <button className="btn-secondary" onClick={() => showPage()}>{t('common.first')}</button>}
          {page?.next && <button className="btn-secondary" onClick={() => showPage(page.next)}>{t('common.next')}</button>}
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
    <section className="space-y-4">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="text-lg font-semibold">{component?.title || component?.name || t('nav.catalog')}</h2>
        <Link to="/catalog" className="text-sm text-accent hover:underline">{t('nav.catalog')}</Link>
      </header>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {!error && !entry && <p className="text-sm text-fg-subtle">{t('common.loading')}</p>}
      {entry && !entry.registered && <p className="text-sm text-fg-muted">{t('catalog.unregistered')}</p>}
      {entry?.issue && (
        <p className="text-sm text-fg-muted">
          {t(`catalog.issue.${entry.issue}`)}
          {manifestURL && entry.issue === 'invalid' && <> · <Link to={manifestURL} className="text-accent hover:underline">{descriptorPath}</Link></>}
        </p>
      )}
      {component && (
        <div className="panel space-y-3 p-4">
          {component.description && <p className="whitespace-pre-wrap text-sm text-fg-muted">{component.description}</p>}
          <dl className="grid gap-3 text-sm sm:grid-cols-2 lg:grid-cols-4">
            <div><dt className="text-fg-muted">{t('catalog.owner')}</dt><dd className="break-all">{component.owner}</dd></div>
            <div><dt className="text-fg-muted">{t('catalog.type')}</dt><dd>{component.type}</dd></div>
            <div><dt className="text-fg-muted">{t('catalog.lifecycle')}</dt><dd>{component.lifecycle}</dd></div>
            {component.system && <div><dt className="text-fg-muted">{t('catalog.system')}</dt><dd>{component.system}</dd></div>}
          </dl>
          <Link to={manifestURL} className="font-mono text-xs text-accent hover:underline">
            {descriptorPath} · {entry?.revision?.slice(0, 8)}
          </Link>
        </div>
      )}
      {entry?.can_bootstrap && !entry.registered && (
        <form onSubmit={bootstrap} className="panel flex flex-wrap items-end gap-3 p-4">
          <label className="text-sm text-fg-muted">
            {t('catalog.owner')}
            <input className="input mt-1" placeholder="group:default/platform" value={serviceOwner}
              onChange={e => setServiceOwner(e.target.value)} maxLength={160} required />
          </label>
          <button type="submit" className="btn-primary" disabled={busy || !serviceOwner.trim()}>{t('catalog.bootstrap')}</button>
        </form>
      )}
      {entry?.can_manage && (component || entry.registered) && (
        <button type="button" className="btn-secondary" disabled={busy}
          onClick={() => void update(entry.registered ? 'unregister' : 'register')}>
          {t(entry.registered ? 'catalog.unregister' : 'catalog.register')}
        </button>
      )}
      {entry?.registered && (
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="panel space-y-1 p-4">
            <Link to={`${base}/pipelines${pipeline ? `/${pipeline.id}` : ''}`} className="text-sm font-medium text-accent hover:underline">
              {t('catalog.pipeline')}
            </Link>
            {pipeline ? <p className="text-sm text-fg-muted">{pipeline.status} · {pipeline.ref} · {pipeline.commit_sha.slice(0, 8)}</p>
              : <p className="text-sm text-fg-muted">{t('catalog.no_pipeline')}</p>}
          </div>
          <div className="panel space-y-1 p-4">
            <Link to={`${base}/deployments`} className="text-sm font-medium text-accent hover:underline">{t('catalog.deployment')}</Link>
            {deployment ? <p className="text-sm text-fg-muted">{deployment.environment} · {deployment.state} · {deployment.commit_sha.slice(0, 8)}</p>
              : <p className="text-sm text-fg-muted">{t('catalog.no_deployment')}</p>}
            {deployment?.observation && <p className="text-xs text-fg-muted">
              Argo CD · {[deployment.observation.sync_status, deployment.observation.health_status].filter(Boolean).join(' · ')} · {new Date(deployment.observation.observed_at).toLocaleString()}
            </p>}
          </div>
        </div>
      )}
    </section>
  )
}
