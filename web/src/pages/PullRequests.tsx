import { Alert, Button, SegmentedControl, Input, Select, SelectItem, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, PRs as PRApi, Repos as RepoApi, type Branch, type PR } from '../api'
import { WorkflowList, WorkflowRow } from '../components/WorkflowList'
import { useRepositoryAccess } from '../repoAccess'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'
import viewStyles from './PullRequests.module.css'

export default function PullRequests() {
  const { canContribute } = useRepositoryAccess()
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [search, setSearch] = useSearchParams()
  const states = ['open', 'merged', 'closed', 'all']
  const requested = search.get('state') || 'open'
  const state = states.includes(requested) ? requested : 'open'
  const [items, setItems] = useState<PR[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [attempt, setAttempt] = useState(0)
  const navigate = useNavigate()
  const path = `/${owner}/${name}/prs`

  useEffect(() => {
    let current = true
    setItems(null)
    setError(null)
    PRApi.list(owner, name, state)
      .then((result) => { if (current) setItems(result ?? []) })
      .catch((err) => { if (current) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    return () => { current = false }
  }, [owner, name, state, attempt])

  return (
    <WorkflowList title={t('prs.title')} icon="pr" loading={items === null} empty={!items?.length}
      error={error} onRetry={() => setAttempt((value) => value + 1)} emptyTitle={t('prs.empty')}
      filters={<SegmentedControl size="small" aria-label={t('work.status')} value={state}
        onChange={(value) => setSearch({ state: value })}
        options={states.map((value) => ({ value, label: t(`prs.${value}`) }))} />}
      actions={canContribute && <>
        <Button variant="ghost" color="neutral" size="small" title={t('prs.fromForkTitle')}
          onClick={() => navigate(`${path}/from-fork`)}>{t('prs.fromFork')}</Button>
        <Button variant="solid" size="small" startIcon={<Icon name="plus" size={14} />}
          onClick={() => navigate(`${path}/new`)}>{t('prs.newPR')}</Button>
      </>}>
      {items?.map((item) => (
        <WorkflowRow key={item.id} to={`${path}/${item.number}`} number={item.number} title={item.title} state={item.state}
          context={`${item.source_branch_name ?? item.source_branch} → ${item.target_branch}`}
          meta={<>{t('work.startedBy', { author: item.author })} · <RelativeTime date={item.created_at} /></>} />
      ))}
    </WorkflowList>
  )
}

export function NewPullRequest() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const navigate = useNavigate()
  const [branches, setBranches] = useState<Branch[] | null>(null)
  const [defaultBranch, setDefaultBranch] = useState('main')
  const [source, setSource] = useState('')
  const [target, setTarget] = useState('')
  const [title, setTitle] = useState('')
  const [description, setDescription] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)

  useEffect(() => {
    Promise.all([RepoApi.branches(owner, name), RepoApi.get(owner, name)]).then(([bs, repo]) => {
      setBranches(bs)
      setDefaultBranch(repo.default_branch)
      setTarget(repo.default_branch)
      const non = bs.find((b) => b.name !== repo.default_branch)
      if (non) setSource(non.name)
    }).catch((err) => setError(err instanceof ApiError ? err.message : t('common.failed')))
  }, [owner, name])

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const pr = await PRApi.create(owner, name, { title, description, source_branch: source, target_branch: target })
      navigate(`/${owner}/${name}/prs/${pr.number}`)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
      setSubmitting(false)
    }
  }

  return (
    <form onSubmit={handleSubmit} className={viewStyles['new-pull-request-form']}>
      <h2 className={viewStyles['subheading']}>{t('work.newPr')}</h2>
      <div className={viewStyles['new-pull-request-grid']}>
        <div>
          <label htmlFor="pr-source" className="label">{t('work.sourceBranch')}</label>
          <Select id="pr-source" size="small" value={source} onChange={(value) => setSource(value)} >
            {branches?.map((b) => (
              <SelectItem key={b.name} value={b.name}>
                {b.name}
              </SelectItem>
            ))}
          </Select>
        </div>
        <div>
          <label htmlFor="pr-target" className="label">{t('work.targetBranch')}</label>
          <Select id="pr-target" size="small" value={target} onChange={(value) => setTarget(value)} >
            {branches?.map((b) => (
              <SelectItem key={b.name} value={b.name}>
                {b.name} {b.name === defaultBranch ? `(${t('work.default')})` : ''}
              </SelectItem>
            ))}
          </Select>
        </div>
      </div>
      {branches && (branches.length < 2 || source === target) && <Alert color="info" variant="subtle" size="small">
        {t(branches.length < 2 ? 'work.noSource' : 'work.differentBranches')}
      </Alert>}
      <div>
        <label htmlFor="pr-title" className="label">{t('issues.field.title')}</label>
        <Input id="pr-title" value={title} onChange={(e) => setTitle(e.target.value)}  required />
      </div>
      <div>
        <label htmlFor="pr-description" className="label">{t('issues.field.description')}</label>
        <Textarea id="pr-description" value={description} onChange={(e) => setDescription(e.target.value)} className={viewStyles['new-pull-request-editor']} />
      </div>
      {error && (
        <Alert color="danger" variant="subtle" size="small">{error}</Alert>
      )}
      <div className={viewStyles['new-pull-request-row']}>
        <Button variant="ghost" color="neutral" size="small" type="button"  onClick={() => navigate(`/${owner}/${name}/prs`)}>
          {t('common.cancel')}
        </Button>
        <Button variant="solid" size="small" type="submit"  disabled={submitting || !title.trim() || !source || !target || source === target}>
          {submitting ? t('issues.creating') : t('work.newPr')}
        </Button>
      </div>
    </form>
  )
}
