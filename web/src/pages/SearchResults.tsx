import { Alert, Badge, Button, Empty, Input, List, LoadingState, Page, PageHeader, SegmentedControl, Toolbar } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Search, SiteSearch, type EntityHit, type SearchHit } from '../api'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import { repositoryFilePage, repositoryPage } from '../repoPaths'
import styles from './SearchResults.module.css'

type SemanticResponse = Awaited<ReturnType<typeof Search.semantic>>

export default function SearchResults() {
  const t = useT()
  useDocumentTitle(t('workbench.results'))
  const [params, setParams] = useSearchParams()
  const query = (params.get('q') ?? '').trim()
  const [input, setInput] = useState(query)
  const repo = params.get('repo') ?? ''
  const scoped = /^[^/]+\/[^/]+$/.test(repo)
  const semantic = scoped && params.get('mode') === 'semantic'
  useEffect(() => { setInput(query) }, [query])

  function submit(e: FormEvent) {
    e.preventDefault()
    const next = new URLSearchParams(params)
    next.set('q', input.trim())
    setParams(next)
  }

  return <Page className={styles.page}>
    <PageHeader title={t('workbench.results')} />
    <form onSubmit={submit} role="search">
      <Toolbar className={styles.toolbar}>
        <Input type="search" value={input} onChange={e => setInput(e.target.value)} aria-label={t('workbench.query')}
          className={styles.query}
          prefix={<Icon name="search" size={16} />} placeholder={t('workbench.query')} />
        <Button type="submit" disabled={!input.trim()}>{t('workbench.find')}</Button>
      </Toolbar>
    </form>
    {scoped && <SegmentedControl value={semantic ? 'semantic' : 'keyword'}
      aria-label={t('workbench.searchMode')} className={styles.mode}
      options={[{ value: 'keyword', label: t('workbench.workspaceSearch') }, { value: 'semantic', label: t('workbench.semantic') + ' · ' + repo }]}
      onChange={mode => {
        const next = new URLSearchParams(params)
        if (mode === 'semantic') next.set('mode', 'semantic')
        else next.delete('mode')
        setParams(next)
      }} />}
    {query ? semantic
      ? <SemanticResults key={repo + '/' + query} repo={repo} query={query} />
      : <KeywordResults key={query} query={query} />
      : <Empty size="medium" icon={<Icon name="search" size={24} />} description={t('workbench.searchPrompt')} />}
  </Page>
}

function KeywordResults({ query }: { query: string }) {
  const t = useT()
  const [data, setData] = useState<{ code: SearchHit[]; entities: EntityHit[]; errors: string[] } | null>(null)
  useEffect(() => {
    let current = true
    Promise.allSettled([Search.query(query), SiteSearch.entities(query)]).then(([code, entities]) => {
      if (!current) return
      setData({
        code: code.status === 'fulfilled' ? code.value ?? [] : [],
        entities: entities.status === 'fulfilled' ? entities.value ?? [] : [],
        errors: [code, entities].flatMap(result => result.status === 'rejected' ? [String(result.reason)] : []),
      })
    })
    return () => { current = false }
  }, [query])
  if (!data) return <LoadingState label={t('common.loading')} />
  return <>
    {data.errors.length > 0 && <Alert color="danger" size="small">{Array.from(new Set(data.errors)).join(' · ')}</Alert>}
    {!!data.entities.length && <section className={styles.section}>
      <h2>{t('workbench.entities')} <span>{data.entities.length}</span></h2>
      <List dividers={false} className={styles.list}>
        {data.entities.map(hit => <li key={hit.kind + hit.id}>
          <Link className={styles.result} to={hit.kind === 'user' ? '/users/' + encodeURIComponent(hit.name) : '/' + hit.name.split('/').map(encodeURIComponent).join('/')}>
            <div className={styles.identifier}><Icon name={hit.kind === 'user' ? 'user' : 'repos'} size={16} />{hit.name}</div>
            {hit.description && <p>{hit.description}</p>}
          </Link>
        </li>)}
      </List>
    </section>}
    {!!data.code.length && <section className={styles.section}>
      <h2>{t('workbench.codeFiles')} <span>{data.code.length}</span></h2>
      <List dividers={false} className={styles.list}>
        {data.code.map(hit => <li key={[hit.repo_id, hit.ref, hit.path].join('/')}>
          <Link className={styles.result} to={repositoryFilePage(hit.owner, hit.repo, 'blob', hit.ref, hit.path)}>
            <span className={styles.scope}>{hit.owner}/{hit.repo}</span>
            <div className={styles.identifier}><Icon name="file" size={15} />{hit.path}</div>
            <pre>{hit.snippet.split(/(<<[\s\S]*?>>)/g).map((part, i) =>
              part.startsWith('<<') && part.endsWith('>>') ? <mark key={i}>{part.slice(2, -2)}</mark> : part)}</pre>
          </Link>
        </li>)}
      </List>
    </section>}
    {!data.errors.length && !data.entities.length && !data.code.length && <Empty size="medium" icon={<Icon name="search" size={24} />}
      title={t('workbench.noMatches', { query })} description={t('workbench.tryQuery')} />}
  </>
}

function SemanticResults({ repo, query }: { repo: string; query: string }) {
  const t = useT()
  const [owner, name] = repo.split('/')
  const [data, setData] = useState<SemanticResponse | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [queued, setQueued] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    let current = true
    setError(null)
    Search.semantic(owner, name, query, 20).then(result => { if (current) setData(result) })
      .catch(err => { if (current) setError(String(err)) })
    return () => { current = false }
  }, [owner, name, query, attempt])

  async function reindex() {
    setSubmitting(true)
    setError(null)
    try { await Search.reindex(owner, name); setQueued(true) }
    catch (err) { setError(String(err)) }
    finally { setSubmitting(false) }
  }
  return <section className={styles.section}>
    <div className={styles.indexBar}>
      <Link to={repositoryPage(owner, name)}>{repo}</Link>
      {data && <span>{t('workbench.indexed', { count: data.indexed_count })}{data.model && ' · ' + data.model}</span>}
      <Button variant="outline" color="neutral" size="small" loading={submitting} disabled={queued} onClick={reindex}>{t('workbench.reindex')}</Button>
      {queued && <Button variant="ghost" color="neutral" size="small" onClick={() => setAttempt(n => n + 1)}>{t('common.refresh')}</Button>}
    </div>
    {queued && <Alert size="small" color="info">{t('workbench.indexQueued')}</Alert>}
    {error && <Alert size="small" color="danger">{error}</Alert>}
    {!data ? !error && <LoadingState label={t('common.loading')} /> :
      !data.hits?.length ? <Empty size="medium" description={data.hint || t('workbench.noMatches', { query })} /> :
      <List dividers={false} className={styles.list}>
        {data.hits.map(hit => <li key={hit.file}>
          <Link className={styles.result} to={repositoryFilePage(owner, name, 'blob', 'HEAD', hit.file)}>
            <div className={styles.identifier}><Icon name="file" size={15} />{hit.file}
              <Badge size="small" variant="outline" color="neutral" content={t('workbench.similarity', { score: hit.score.toFixed(3) })} /></div>
            <pre>{hit.snippet}</pre>
          </Link>
        </li>)}
      </List>}
  </section>
}
