import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, PRs as PRApi, Repos as RepoApi, type Branch, type PR } from '../api'
import StatusBadge from '../components/StatusBadge'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'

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
    <div className="space-y-6">
      <header className="flex items-baseline justify-between">
        <h2 className="text-lg font-semibold">{t('prs.title')}</h2>
        <div className="flex items-center gap-2">
          <button
            className="btn-ghost text-sm"
            onClick={() => navigate(`/${owner}/${name}/prs/from-fork`)}
            title={t('prs.fromForkTitle')}
          >
            {t('prs.fromFork')}
          </button>
          <button
            className="btn-secondary"
            onClick={() => navigate(`/${owner}/${name}/prs/new`)}
          >
            {t('prs.newPR')}
          </button>
        </div>
      </header>

      <div className="flex gap-2 text-sm">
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

      {error && <div className="text-sm text-red-400">{error}</div>}

      <div className="panel rows">
        {prs === null ? (
          <div className="p-4 text-sm text-fg-subtle">{t('common.loading')}</div>
        ) : prs.length === 0 ? (
          <div className="p-8 text-center text-sm text-fg-muted">{t('prs.empty')}</div>
        ) : (
          prs.map((p) => (
            <Link
              key={p.id}
              to={`/${owner}/${name}/prs/${p.number}`}
              className="block p-4 row-hover"
            >
              <div className="flex items-center gap-2">
                <StatusBadge status={p.state} />
                <span className="font-medium text-fg">{p.title}</span>
              </div>
              <div className="text-xs text-fg-subtle mt-1">
                #{p.number} · opened by {p.author} · <RelativeTime date={p.created_at} /> ·
                <span className="font-mono ml-1">{p.source_branch_name ?? p.source_branch} → {p.target_branch}</span>
              </div>
            </Link>
          ))
        )}
      </div>
    </div>
  )
}

function FilterLink({ to, active, children }: { to: string; active: boolean; children: React.ReactNode }) {
  return (
    <Link
      to={to}
      className={
        'rounded-md px-2.5 py-1 text-sm transition-colors ' +
        (active ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg hover:bg-bg-hover')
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
    <form onSubmit={handleSubmit} className="space-y-4 max-w-2xl">
      <h2 className="text-lg font-semibold">Open a pull request</h2>
      <div className="grid grid-cols-2 gap-4">
        <div>
          <label className="label">From branch</label>
          <select value={source} onChange={(e) => setSource(e.target.value)} className="input">
            {branches.map((b) => (
              <option key={b.name} value={b.name}>
                {b.name}
              </option>
            ))}
          </select>
        </div>
        <div>
          <label className="label">Into branch</label>
          <select value={target} onChange={(e) => setTarget(e.target.value)} className="input">
            {branches.map((b) => (
              <option key={b.name} value={b.name}>
                {b.name} {b.name === defaultBranch ? '(default)' : ''}
              </option>
            ))}
          </select>
        </div>
      </div>
      <div>
        <label className="label">Title</label>
        <input value={title} onChange={(e) => setTitle(e.target.value)} className="input" required />
      </div>
      <div>
        <label className="label">Description</label>
        <textarea value={description} onChange={(e) => setDescription(e.target.value)} className="input h-32" />
      </div>
      {error && (
        <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">{error}</div>
      )}
      <div className="flex justify-end gap-2">
        <button type="button" className="btn-ghost" onClick={() => navigate(`/${owner}/${name}/prs`)}>
          Cancel
        </button>
        <button type="submit" className="btn-primary" disabled={submitting || !title || source === target}>
          {submitting ? 'Creating…' : 'Open pull request'}
        </button>
      </div>
    </form>
  )
}
