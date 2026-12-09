import { Alert, Button, Card, FormField, Input, Radio, RadioGroup, Select, SelectItem } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, csrfHeader, Orgs as OrgsApi, type Org, type User } from '../api'
import RepoCreationNav from '../components/RepoCreationNav'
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
        <RepoCreationNav />
        <h1 className={styles.title}>{t('repo.new.title')}</h1>
        <p className={styles.subtitle}>{t('repo.new.subtitle')}</p>
      </header>

      <Card padding="none" className={styles.card}>
        <form onSubmit={handleSubmit} className={styles.form} autoComplete="off">
          <div className={styles.namespaceRow}>
            <FormField className={styles.ownerCol} label={t('repos.field.owner')}>
              <Select size="small" value={owner} onChange={setOwner}>
                {ownerOptions.map((item) => (
                  <SelectItem key={item} value={item}>{item}</SelectItem>
                ))}
              </Select>
            </FormField>
            <span className={styles.slash} aria-hidden="true">/</span>
            <FormField className={styles.nameCol} label={t('repos.field.name')} required>
              <Input
                size="small"
                name="repository-name"
                required
                autoComplete="off"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="my-service"
                pattern="[A-Za-z0-9._\-]+"
                aria-describedby="repository-name-help"
                autoFocus
              />
            </FormField>
          </div>
          <p id="repository-name-help" className={styles.hint}>{t('repo.new.nameHint')}</p>

          <FormField label={t('repos.field.description')}>
            <Input
              size="small"
              name="repository-description"
              autoComplete="off"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder={t('dashboard.form.description')}
            />
          </FormField>

          <RadioGroup
            label={t('repos.field.visibility')}
            name="repository-visibility"
            value={isPrivate ? 'private' : 'public'}
            onChange={(value) => setIsPrivate(value === 'private')}
            className={styles.visibility}
            size="small"
          >
            {(['private', 'public'] as const).map((choice) => (
              <Radio key={choice} value={choice} aria-labelledby={`visibility-${choice}`} aria-describedby={`visibility-${choice}-help`}>
                <span id={`visibility-${choice}`}>{t(`repos.visibility.${choice}`)}</span>
                <span id={`visibility-${choice}-help`} className={styles.visibilityHint}>{t(`repo.new.visibility.${choice}Desc`)}</span>
              </Radio>
            ))}
          </RadioGroup>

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
