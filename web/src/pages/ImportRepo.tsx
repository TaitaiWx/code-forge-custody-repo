import { Alert, Button, Card, Input } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ApiError, Import, type ImportStatus } from '../api'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import styles from './ImportRepo.module.css'

export default function ImportRepoPage() {
  const t = useT()
  const navigate = useNavigate()
  useDocumentTitle(t('import.title'))

  const [url, setUrl] = useState('')
  const [name, setName] = useState('')
  const [token, setToken] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [history, setHistory] = useState<ImportStatus[]>([])

  async function refresh() {
    try { setHistory((await Import.list()) ?? []) } catch {}
  }

  useEffect(() => {
    refresh()
    const timer = setInterval(refresh, 4000)
    return () => clearInterval(timer)
  }, [])

  async function start(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const r = await Import.start({
        url: url.trim(),
        name: name.trim() || undefined,
        token: token.trim() || undefined,
      })
      setUrl('')
      setName('')
      setToken('')
      pollUntilDone(r.import_id, navigate)
      refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setSubmitting(false)
    }
  }

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <div className={styles.modeTabs} role="tablist">
          <Link to="/repos/new" className={styles.modeTab} role="tab" aria-selected="false">
            <Icon name="repos" size={14} />
            <span>{t('repo.new.tab.create')}</span>
          </Link>
          <Link to="/import" className={`${styles.modeTab} ${styles.modeTabActive}`} role="tab" aria-selected="true">
            <Icon name="import" size={14} />
            <span>{t('repo.new.tab.import')}</span>
          </Link>
        </div>
        <h1 className={styles.title}>{t('import.title')}</h1>
        <p className={styles.subtitle}>{t('import.subtitle')}</p>
      </header>

      <Card padding="none" className={styles.card}>
        <form onSubmit={start} className={styles.form} autoComplete="off">
          <div className={styles.field}>
            <label className="label">{t('import.sourceUrl')}</label>
            <Input
              size="small"
              name="import-source-url"
              autoComplete="off"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              className={styles.monoField}
              placeholder="https://github.com/owner/repo.git"
              required
              autoFocus
            />
          </div>

          <div className={styles.field}>
            <label className="label">{t('import.targetName')}</label>
            <Input
              size="small"
              name="import-repo-name"
              autoComplete="off"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t('import.targetNamePlaceholder')}
            />
          </div>

          <div className={styles.field}>
            <label className="label">{t('import.authToken')}</label>
            <Input
              size="small"
              name="import-pat-token"
              type="password"
              autoComplete="new-password"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              className={styles.monoField}
              placeholder={t('import.authTokenPlaceholder')}
            />
          </div>

          {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

          <div className={styles.actions}>
            <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => navigate('/repos')}>
              {t('common.cancel')}
            </Button>
            <Button variant="solid" size="small" type="submit" disabled={submitting || !url.trim()}>
              {submitting ? t('import.starting') : t('import.submit')}
            </Button>
          </div>
        </form>
      </Card>

      <section className={styles.historySection}>
        <h2 className={styles.subheading}>{t('import.recent')}</h2>
        {history.length === 0 ? (
          <div className={styles.emptyHistory}>{t('import.empty')}</div>
        ) : (
          <Card padding="none" className={styles.historyCard}>
            {history.map((im) => (
              <div key={im.id} className={styles.historyRow}>
                <div className={styles.historyMain}>
                  <div className={styles.historyUrl}>{im.url}</div>
                  <div className={styles.historyMeta}>
                    <span className={
                      im.status === 'success' ? styles.statusOk :
                      im.status === 'failure' ? styles.statusErr :
                      styles.statusPending
                    }>
                      {im.status}
                    </span>
                    {im.error && <span>· {im.error}</span>}
                    <span>· <RelativeTime date={im.created_at} /></span>
                  </div>
                </div>
              </div>
            ))}
          </Card>
        )}
      </section>
    </div>
  )
}

async function pollUntilDone(id: number, navigate: (to: string) => void) {
  for (let i = 0; i < 60; i++) {
    try {
      const s = await Import.status(id)
      if (s.status === 'success' && s.target_repo_id) {
        navigate('/repos')
        return
      }
      if (s.status === 'failure') return
    } catch {}
    await new Promise((r) => setTimeout(r, 2000))
  }
}
