import { useEffect, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, PRs as PRApi, Repos as RepoApi, type Branch, type CompareDetail } from '../api'
import Diff from '../components/Diff'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'

// Compare arbitrary refs and optionally open a PR.
// Route: /<owner>/<name>/compare?base=main&head=feature
export default function ComparePage() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [search, setSearch] = useSearchParams()
  const [branches, setBranches] = useState<Branch[]>([])
  const [defaultBranch, setDefaultBranch] = useState('main')
  const navigate = useNavigate()

  const base = search.get('base') || ''
  const head = search.get('head') || ''

  const [diff, setDiff] = useState<CompareDetail | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [opening, setOpening] = useState(false)

  useEffect(() => {
    Promise.all([RepoApi.branches(owner, name), RepoApi.get(owner, name)]).then(([bs, repo]) => {
      setBranches(bs)
      setDefaultBranch(repo.default_branch)
      if (!base) setSearch({ base: repo.default_branch, head: head || (bs.find((b) => b.name !== repo.default_branch)?.name || '') }, { replace: true })
    })
  }, [owner, name])

  useEffect(() => {
    if (!base || !head) return
    setDiff(null)
    setError(null)
    RepoApi.compare(owner, name, base, head)
      .then(setDiff)
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name, base, head])

  async function openPR() {
    setOpening(true)
    try {
      const pr = await PRApi.create(owner, name, {
        title: `Merge ${head} into ${base}`,
        description: '',
        source_branch: head,
        target_branch: base,
      })
      navigate(`/${owner}/${name}/prs/${pr.number}`)
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
      setOpening(false)
    }
  }

  return (
    <div className="space-y-5">
      <header>
        <h2 className="text-lg font-semibold">Compare branches</h2>
        <p className="text-sm text-fg-muted mt-1">View commits and file changes between any two refs.</p>
      </header>

      <div className="panel p-4 grid grid-cols-[1fr_auto_1fr_auto] gap-3 items-end">
        <div>
          <label className="label">Base (target)</label>
          <select value={base} onChange={(e) => setSearch({ base: e.target.value, head })} className="input">
            {branches.map((b) => <option key={b.name} value={b.name}>{b.name}{b.name === defaultBranch ? ' (default)' : ''}</option>)}
          </select>
        </div>
        <div className="text-fg-subtle pb-2">…</div>
        <div>
          <label className="label">Head (source)</label>
          <select value={head} onChange={(e) => setSearch({ base, head: e.target.value })} className="input">
            {branches.map((b) => <option key={b.name} value={b.name}>{b.name}</option>)}
          </select>
        </div>
        {head && base && head !== base && (
          <button onClick={openPR} disabled={opening} className="btn-primary">
            {opening ? 'Opening…' : 'Open PR'}
          </button>
        )}
      </div>

      {error && <div className="text-sm text-red-400">{error}</div>}

      {diff && (
        <>
          <div className="text-sm text-fg-muted">
            <strong className="text-fg">{diff.commits.length}</strong> commit{diff.commits.length === 1 ? '' : 's'} ahead,{' '}
            <strong className="text-fg">{diff.behind}</strong> behind ·{' '}
            <strong className="text-fg">{diff.files.length}</strong> file{diff.files.length === 1 ? '' : 's'} changed
          </div>
          {diff.commits.length > 0 && (
            <div className="panel rows">
              {diff.commits.map((c) => (
                <Link key={c.Hash} to={`/${owner}/${name}/commits/${c.Hash}`} className="block px-4 py-3 row-hover">
                  <div className="text-sm text-fg">{c.Subject}</div>
                  <div className="text-xs text-fg-subtle mt-1 font-mono flex gap-3">
                    <span>{c.Hash.slice(0, 7)}</span>
                    <span>{c.Author}</span>
                    <RelativeTime date={c.Timestamp} />
                  </div>
                </Link>
              ))}
            </div>
          )}
          <Diff files={diff.files} />
        </>
      )}
    </div>
  )
}
