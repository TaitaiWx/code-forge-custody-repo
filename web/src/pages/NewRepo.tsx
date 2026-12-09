import { Alert, Button, Card, Input, Select, SelectItem } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, csrfHeader, Orgs as OrgsApi, type Org, type User } from '../api'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import styles from './NewRepo.module.css'

export default function NewRepoPage({ user }: { user: User }) {
  const t = useT()
  const navigate = useNavigate()
  const [searchParams] = useSearchParams()
  const initialOwner = searchParams.get('owner')?.trim() || user.username
  useDocumentTitle(t('repo.new.title'))

  const [orgs, setOrgs] = useState<Org[]>([])
  const [owner, setOwner] = useState(initialOwner)
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [isPrivate, setIsPrivate] = useState(true)
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    OrgsApi.mine().then(setOrgs).catch(() => setOrgs([]))
  }, [])

  useEffect(() => {
    const paramOwner = searchParams.get('owner')?.trim()
    if (paramOwner) setOwner(paramOwner)
  }, [searchParams])

  const ownerOptions = [
    user.username,
    ...orgs.map((o) => o.name),
    ...(initialOwner !== user.username && !orgs.some((o) => o.name === initialOwner) ? [initialOwner] : []),
  ]

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    const repoName = name.trim()
    if (!repoName) return
    setSubmitting(true)
    setError(null)
    try {
      const response = await fetch('/api/repos', {
        method: 'POST',
        credentials: 'include',
        headers: { 'Content-Type': 'application/json', ...(await csrfHeader()) },
        body: JSON.stringify({
          name: repoName,
          description: description.trim(),
          is_private: isPrivate,
          owner: owner !== user.username ? owner : '',
        }),
      })
      if (!response.ok) {
        const body = await response.json().catch(() => ({ error: 'Create failed' }))
        throw new ApiError(response.status, body.error || 'Create failed')
      }
      navigate(`/${encodeURIComponent(owner)}/${encodeURIComponent(repoName)}`)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
      setSubmitting(false)
    }
  }

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <div className={styles.modeTabs} role="tablist">
          <Link to="/repos/new" className={`${styles.modeTab} ${styles.modeTabActive}`} role="tab" aria-selected="true">
            <Icon name="repos" size={14} />
            <span>{t('repo.new.tab.create')}</span>
          </Link>
          <Link to="/import" className={styles.modeTab} role="tab" aria-selected="false">
            <Icon name="import" size={14} />
            <span>{t('repo.new.tab.import')}</span>
          </Link>
        </div>
        <h1 className={styles.title}>{t('repo.new.title')}</h1>
        <p className={styles.subtitle}>{t('repo.new.subtitle')}</p>
      </header>

      <Card padding="none" className={styles.card}>
        <form onSubmit={handleSubmit} className={styles.form} autoComplete="off">
          <div className={styles.namespaceRow}>
            <div className={styles.ownerCol}>
              <label className="label">{t('repos.field.owner')}</label>
              <Select size="small" value={owner} onChange={setOwner}>
                {ownerOptions.map((item) => (
                  <SelectItem key={item} value={item}>{item}</SelectItem>
                ))}
              </Select>
            </div>
            <span className={styles.slash} aria-hidden="true">/</span>
            <div className={styles.nameCol}>
              <label className="label">{t('repos.field.name')}</label>
              <Input
                size="small"
                name="repository-name"
                autoComplete="off"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="my-service"
                pattern="[A-Za-z0-9._\-]+"
                required
                autoFocus
              />
            </div>
          </div>
          <p className={styles.hint}>{t('repo.new.nameHint')}</p>

          <div className={styles.field}>
            <label className="label">{t('repos.field.description')}</label>
            <Input
              size="small"
              name="repository-description"
              autoComplete="off"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder={t('dashboard.form.description')}
            />
          </div>

          <div className={styles.field}>
            <span className="label">{t('repos.field.visibility')}</span>
            <div className={styles.visibilityGrid}>
              <button
                type="button"
                className={`${styles.visibilityCard} ${isPrivate ? styles.visibilityCardActive : ''}`}
                onClick={() => setIsPrivate(true)}
                aria-pressed={isPrivate}
              >
                <span className={styles.visibilityIcon}><Icon name="lock" size={16} /></span>
                <span className={styles.visibilityCopy}>
                  <span className={styles.visibilityTitle}>{t('repos.visibility.private')}</span>
                  <span className={styles.visibilityDesc}>{t('repo.new.visibility.privateDesc')}</span>
                </span>
              </button>
              <button
                type="button"
                className={`${styles.visibilityCard} ${!isPrivate ? styles.visibilityCardActive : ''}`}
                onClick={() => setIsPrivate(false)}
                aria-pressed={!isPrivate}
              >
                <span className={styles.visibilityIcon}><Icon name="globe" size={16} /></span>
                <span className={styles.visibilityCopy}>
                  <span className={styles.visibilityTitle}>{t('repos.visibility.public')}</span>
                  <span className={styles.visibilityDesc}>{t('repo.new.visibility.publicDesc')}</span>
                </span>
              </button>
            </div>
          </div>

          {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}

          <div className={styles.actions}>
            <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => navigate('/repos')}>
              {t('common.cancel')}
            </Button>
            <Button variant="solid" size="small" type="submit" disabled={submitting || !name.trim()}>
              {submitting ? t('repos.creating') : t('repos.create')}
            </Button>
          </div>
        </form>
      </Card>
    </div>
  )
}
