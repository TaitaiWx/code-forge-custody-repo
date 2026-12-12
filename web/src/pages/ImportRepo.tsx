import { Alert, Badge, Button, Empty, FormField, FormLayout, Input, List, ListItem, LoadingState, Switch } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ApiError, Import, Repos, type ImportStatus, type Repo } from '../api'
import RepoCreationNav from '../components/RepoCreationNav'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import { repositoryPage } from '../repoPaths'
import { importSource, suggestedRepositoryName, validRepositoryName } from '../repositoryCreation'
import shared from './NewRepo.module.css'
import styles from './ImportRepo.module.css'

const statusColors = { pending: 'warning', running: 'info', success: 'success', failure: 'danger' } as const

export default function ImportRepoPage() {
  const t = useT()
  const navigate = useNavigate()
  useDocumentTitle(t('import.title'))
  const [url, setUrl] = useState('')
  const [name, setName] = useState('')
  const [withToken, setWithToken] = useState(false)
  const [token, setToken] = useState('')
  const [urlTouched, setUrlTouched] = useState(false)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [accepted, setAccepted] = useState<number | null>(null)
  const [history, setHistory] = useState<ImportStatus[] | null>(null)
  const [historyError, setHistoryError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [repos, setRepos] = useState<Repo[]>([])
  const source = importSource(url)
  const inferred = suggestedRepositoryName(source)
  const targetName = name.trim() || inferred
  const invalidName = !!(source || name) && !validRepositoryName(targetName)
  const invalidToken = !!token && source?.protocol !== 'https:'
  const successful = history?.filter(item => item.status === 'success').map(item => item.target_repo_id).join(',') ?? ''

  useEffect(() => {
    let current = true
    let timer: ReturnType<typeof setTimeout>
    async function refresh() {
      try {
        const jobs = (await Import.list()) ?? []
        if (!current) return
        setHistory(jobs)
        setHistoryError(null)
        if (jobs.some(job => job.status === 'pending' || job.status === 'running')) timer = setTimeout(refresh, 3000)
      } catch (err) {
        if (current) setHistoryError(err instanceof ApiError ? err.message : t('common.failed'))
      }
    }
    void refresh()
    return () => { current = false; clearTimeout(timer) }
  }, [attempt, t])

  useEffect(() => {
    if (!successful) return
    let current = true
    Repos.list().then(list => { if (current) setRepos(list ?? []) }).catch(() => {})
    return () => { current = false }
  }, [successful, attempt])

  async function start(e: FormEvent) {
    e.preventDefault()
    if (submitting || !source || invalidName || invalidToken) return
    setSubmitting(true)
    setError(null)
    try {
      const result = await Import.start({ url: url.trim(), name: name.trim() || undefined, token: token.trim() || undefined })
      setAccepted(result.import_id)
      setUrl('')
      setToken('')
      setWithToken(false)
      setName('')
      setUrlTouched(false)
      setAttempt(n => n + 1)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setSubmitting(false) }
  }

  return (
    <RepoCreationNav title={t('import.title')} description={t('workbench.importHelp')}>
      <FormLayout onSubmit={start} autoComplete="off" gap="20px" className={shared.form}>
        <FormField label={t('import.sourceUrl')} required errorMessage={urlTouched && url && !source ? t('workbench.invalidUrl') : undefined}>
          <Input name="import-source-url" type="url" required autoFocus spellCheck={false} autoComplete="off"
            value={url} onChange={e => setUrl(e.target.value)} onBlur={() => setUrlTouched(true)}
            placeholder="https://github.com/owner/repo.git" />
        </FormField>
        <FormField label={t('import.targetName')} errorMessage={invalidName ? t('workbench.invalidName') : undefined}>
          <Input name="import-repo-name" maxLength={64} spellCheck={false} autoComplete="off"
            value={name} onChange={e => setName(e.target.value)} placeholder={inferred || t('import.targetNamePlaceholder')} />
        </FormField>
        <div className={styles.credentials}>
          <Switch checked={withToken} label={t('workbench.credentials')} onChange={enabled => {
            setWithToken(enabled)
            if (!enabled) setToken('')
          }} />
          {withToken && <FormField label={t('import.authToken')} errorMessage={invalidToken ? t('workbench.tokenHttps') : undefined}>
            <Input type="password" name="import-pat-token" autoComplete="new-password" value={token}
              onChange={e => setToken(e.target.value)} placeholder={t('import.authTokenPlaceholder')} />
          </FormField>}
        </div>
        {error && <Alert color="danger" size="small">{error}</Alert>}
        <div className={shared.actions}>
          <Button type="submit" disabled={!source || invalidName || invalidToken} loading={submitting}
            loadingText={t('import.starting')} startIcon={<Icon name="import" size={15} />}>{t('import.submit')}</Button>
          <Button variant="ghost" color="neutral" onClick={() => navigate('/repos')}>{t('common.cancel')}</Button>
        </div>
      </FormLayout>
      <section className={styles.history} aria-labelledby="import-history">
        <div className={styles.historyHeader}>
          <h2 id="import-history">{t('import.recent')}</h2>
          <Button size="small" variant="ghost" color="neutral" onClick={() => setAttempt(n => n + 1)} startIcon={<Icon name="refresh" size={14} />}>{t('common.refresh')}</Button>
        </div>
        {accepted && <p role="status" className={styles.accepted}>{t('workbench.importAccepted', { id: accepted })}</p>}
        {historyError && <Alert color="danger" size="small">{historyError}</Alert>}
        {history === null ? (!historyError && <LoadingState label={t('common.loading')} size="small" />) :
          history.length === 0 ? <Empty size="small" icon={null} description={t('import.empty')} /> :
          <List dividers={false} className={styles.jobs}>
            {history.map(job => {
              const repo = repos.find(item => item.id === job.target_repo_id)
              return <ListItem key={job.id} primary={<span className={styles.jobUrl}>{job.url}</span>}
                secondary={<div className={styles.jobMeta}>
                  <Badge variant="subtle" color={statusColors[job.status]} size="small" content={t('pipelines.status.' + job.status)} />
                  <span>#{job.id}</span><RelativeTime date={job.created_at} />
                  {job.error && <p className={styles.jobError}>{job.error}</p>}
                  {repo && <Link to={repositoryPage(repo.owner, repo.name)}>{repo.owner}/{repo.name} <Icon name="arrow" size={13} /></Link>}
                </div>} />
            })}
          </List>}
      </section>
    </RepoCreationNav>
  )
}
