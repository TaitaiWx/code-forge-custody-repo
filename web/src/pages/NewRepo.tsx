import { Alert, Button, FormField, FormLayout, Input, Radio, RadioGroup, Select, SelectItem } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, Orgs, Repos, type Org, type User } from '../api'
import RepoCreationNav from '../components/RepoCreationNav'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import { useT } from '../i18n'
import { repositoryPage } from '../repoPaths'
import { validRepositoryName } from '../repositoryCreation'
import styles from './NewRepo.module.css'

export default function NewRepoPage({ user }: { user: User }) {
  const t = useT()
  const navigate = useNavigate()
  const [params] = useSearchParams()
  const initialOwner = params.get('owner')?.trim() || user.username
  useDocumentTitle(t('repo.new.title'))
  const [orgs, setOrgs] = useState<Org[]>([])
  const [owner, setOwner] = useState(initialOwner)
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [visibility, setVisibility] = useState('private')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let current = true
    Orgs.mine().then(list => { if (current) setOrgs(list ?? []) }).catch(() => { if (current) setOrgs([]) })
    return () => { current = false }
  }, [user.id])
  useEffect(() => { setOwner(initialOwner) }, [initialOwner])
  const owners = Array.from(new Set([user.username, ...orgs.map(org => org.name), initialOwner]))
  const repoName = name.trim()
  const invalid = !!name && !validRepositoryName(repoName)
  async function create(event: FormEvent) {
    event.preventDefault()
    if (submitting || !validRepositoryName(repoName)) return
    setSubmitting(true)
    setError(null)
    try {
      const repo = await Repos.create(repoName, description.trim(), visibility === 'private', owner === user.username ? undefined : owner)
      navigate(repositoryPage(repo.owner, repo.name))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
      setSubmitting(false)
    }
  }

  return (
    <RepoCreationNav title={t('repo.new.title')} description={t('repo.new.subtitle')}>
      <FormLayout onSubmit={create} autoComplete="off" gap="22px" className={styles.form}>
        <div className={styles.namespace}>
          <FormField label={t('repos.field.owner')}>
            <Select value={owner} onChange={setOwner} aria-label={t('repos.field.owner')}>
              {owners.map(item => <SelectItem key={item} value={item}>{item}</SelectItem>)}
            </Select>
          </FormField>
          <FormField label={t('repos.field.name')} required errorMessage={invalid ? t('workbench.invalidName') : undefined}>
            <Input name="repository-name" required autoFocus autoComplete="off" spellCheck={false}
              maxLength={64} placeholder="my-service" value={name} onChange={e => setName(e.target.value)} />
          </FormField>
        </div>
        <FormField label={t('repos.field.description')}>
          <Input name="repository-description" value={description} onChange={e => setDescription(e.target.value)} placeholder={t('dashboard.form.description')} />
        </FormField>
        <RadioGroup label={t('repos.field.visibility')} name="repository-visibility" value={visibility}
          onChange={value => setVisibility(String(value))} className={styles.visibility}>
          {(['private', 'public'] as const).map(choice => (
            <Radio key={choice} value={choice} aria-labelledby={'visibility-' + choice} aria-describedby={'details-' + choice}>
              <strong id={'visibility-' + choice}>{t('repos.visibility.' + choice)}</strong>
              <span id={'details-' + choice} className={styles.hint}>{t(choice === 'private' ? 'repo.new.visibility.privateDesc' : 'workbench.publicAccess')}</span>
            </Radio>
          ))}
        </RadioGroup>
        {repoName && !invalid && <p className={styles.destination}><Icon name="repos" size={15} /><span>{t('workbench.destination')}</span> <code>{owner}/{repoName}</code></p>}
        {error && <Alert color="danger" size="small">{error}</Alert>}
        <div className={styles.actions}>
          <Button type="submit" loading={submitting} loadingText={t('repos.creating')} disabled={!repoName || invalid}
            startIcon={<Icon name="plus" size={15} />}>{t('repos.create')}</Button>
          <Button variant="ghost" color="neutral" onClick={() => navigate('/repos')}>{t('common.cancel')}</Button>
        </div>
      </FormLayout>
    </RepoCreationNav>
  )
}
