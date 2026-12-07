import { Button, Card, Input, Select, SelectItem, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, PRs as PRApi, Repos as RepoApi, type Branch, type PR } from '../api'
import StatusBadge from '../components/StatusBadge'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'
import viewStyles from './PullRequests.module.css'

export default function PullRequests() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [search] = useSearchParams()
  const state = search.get('state') || 'open'
  const [prs, setPrs] = useState<PR[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const navigate = useNavigate()

  async function refresh() {
    try {
      setPrs(await PRApi.list(owner, name, state))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed to load PRs')
    }
  }
  useEffect(() => {
    refresh()
  }, [owner, name, state])

  return (
    <div className={viewStyles['section']}>
      <header className={viewStyles['split']}>
        <h2 className={viewStyles['subheading']}>{t('prs.title')}</h2>
        <div className="inline-controls">
          <Button variant="ghost" color="neutral" size="small"
            className={viewStyles['action']}
            onClick={() => navigate(`/${owner}/${name}/prs/from-fork`)}
            title={t('prs.fromForkTitle')}
          >
            {t('prs.fromFork')}
          </Button>
          <Button variant="outline" color="neutral" size="small"

            onClick={() => navigate(`/${owner}/${name}/prs/new`)}
          >
            {t('prs.newPR')}
          </Button>
        </div>
      </header>

      <div className={viewStyles['row']}>
        <FilterLink to={`/${owner}/${name}/prs?state=open`} active={state === 'open'}>
          {t('prs.open')}
        </FilterLink>
        <FilterLink to={`/${owner}/${name}/prs?state=merged`} active={state === 'merged'}>
          {t('prs.merged')}
        </FilterLink>
        <FilterLink to={`/${owner}/${name}/prs?state=closed`} active={state === 'closed'}>
          {t('prs.closed')}
        </FilterLink>
        <FilterLink to={`/${owner}/${name}/prs?state=all`} active={state === 'all'}>
          {t('prs.all')}
        </FilterLink>
      </div>

      {error && <div className="validation-message">{error}</div>}

      <Card padding="none" className="rows">
        {prs === null ? (
          <div className={viewStyles['detail']}>{t('common.loading')}</div>
        ) : prs.length === 0 ? (
          <div className={viewStyles['detail-centered']}>{t('prs.empty')}</div>
        ) : (
          prs.map((p) => (
            <Link
              key={p.id}
              to={`/${owner}/${name}/prs/${p.number}`}
              className={`row-hover ${viewStyles['link']}`}
            >
              <div className="inline-controls">
                <StatusBadge status={p.state} />
                <span className={viewStyles['detail-2']}>{p.title}</span>
              </div>
              <div className={viewStyles['detail-compact']}>
                #{p.number} · opened by {p.author} · <RelativeTime date={p.created_at} /> ·
                <span className={viewStyles['identifier']}>{p.source_branch_name ?? p.source_branch} → {p.target_branch}</span>
              </div>
            </Link>
          ))
        )}
      </Card>
    </div>
  )
}

function FilterLink({ to, active, children }: { to: string; active: boolean; children: React.ReactNode }) {
  return (
    <Link
      to={to}
      className={
        `${viewStyles['filter-link-link']} ` +
        (active ? viewStyles['filter-link-selected'] : viewStyles['filter-link-muted'])
      }
    >
      {children}
    </Link>
  )
}

export function NewPullRequest() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const navigate = useNavigate()
  const [branches, setBranches] = useState<Branch[]>([])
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
    })
  }, [owner, name])

  async function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const pr = await PRApi.create(owner, name, { title, description, source_branch: source, target_branch: target })
      navigate(`/${owner}/${name}/prs/${pr.number}`)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Create failed')
      setSubmitting(false)
    }
  }

  return (
    <form onSubmit={handleSubmit} className={viewStyles['new-pull-request-form']}>
      <h2 className={viewStyles['subheading']}>Open a pull request</h2>
      <div className={viewStyles['new-pull-request-grid']}>
        <div>
          <label className="label">From branch</label>
          <Select size="small" value={source} onChange={(value) => setSource(value)} >
            {branches.map((b) => (
              <SelectItem key={b.name} value={b.name}>
                {b.name}
              </SelectItem>
            ))}
          </Select>
        </div>
        <div>
          <label className="label">Into branch</label>
          <Select size="small" value={target} onChange={(value) => setTarget(value)} >
            {branches.map((b) => (
              <SelectItem key={b.name} value={b.name}>
                {b.name} {b.name === defaultBranch ? '(default)' : ''}
              </SelectItem>
            ))}
          </Select>
        </div>
      </div>
      <div>
        <label className="label">Title</label>
        <Input value={title} onChange={(e) => setTitle(e.target.value)}  required />
      </div>
      <div>
        <label className="label">Description</label>
        <Textarea value={description} onChange={(e) => setDescription(e.target.value)} className={viewStyles['new-pull-request-editor']} />
      </div>
      {error && (
        <div className={viewStyles['new-pull-request-status']}>{error}</div>
      )}
      <div className={viewStyles['new-pull-request-row']}>
        <Button variant="ghost" color="neutral" size="small" type="button"  onClick={() => navigate(`/${owner}/${name}/prs`)}>
          Cancel
        </Button>
        <Button variant="solid" size="small" type="submit"  disabled={submitting || !title || source === target}>
          {submitting ? 'Creating…' : 'Open pull request'}
        </Button>
      </div>
    </form>
  )
}
