import { Button, Card, Select, SelectItem } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { ApiError, PRs as PRApi, Repos as RepoApi, type Branch, type CompareDetail } from '../api'
import Diff from '../components/Diff'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import viewStyles from './Compare.module.css'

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
    <div className={viewStyles['compare-page-section']}>
      <header>
        <h2 className={viewStyles['compare-page-subheading']}>Compare branches</h2>
        <p className={viewStyles['compare-page-description']}>View commits and file changes between any two refs.</p>
      </header>

      <Card padding="none" className={viewStyles['compare-page-grid']}>
        <div>
          <label className="label">Base (target)</label>
          <Select size="small" value={base} onChange={(value) => setSearch({ base: value, head })} >
            {branches.map((b) => <SelectItem key={b.name} value={b.name}>{b.name}{b.name === defaultBranch ? ' (default)' : ''}</SelectItem>)}
          </Select>
        </div>
        <div className={viewStyles['compare-page-detail']}>…</div>
        <div>
          <label className="label">Head (source)</label>
          <Select size="small" value={head} onChange={(value) => setSearch({ base, head: value })} >
            {branches.map((b) => <SelectItem key={b.name} value={b.name}>{b.name}</SelectItem>)}
          </Select>
        </div>
        {head && base && head !== base && (
          <Button variant="solid" size="small" onClick={openPR} disabled={opening} >
            {opening ? 'Opening…' : 'Open PR'}
          </Button>
        )}
      </Card>

      {error && <div className="validation-message">{error}</div>}

      {diff && (
        <>
          <div className="supporting-copy">
            <strong className={viewStyles['compare-page-emphasis']}>{diff.commits.length}</strong> commit{diff.commits.length === 1 ? '' : 's'} ahead,{' '}
            <strong className={viewStyles['compare-page-emphasis']}>{diff.behind}</strong> behind ·{' '}
            <strong className={viewStyles['compare-page-emphasis']}>{diff.files.length}</strong> file{diff.files.length === 1 ? '' : 's'} changed
          </div>
          {diff.commits.length > 0 && (
            <Card padding="none" className="rows">
              {diff.commits.map((c) => (
                <Link key={c.Hash} to={`/${owner}/${name}/commits/${c.Hash}`} className={`row-hover ${viewStyles['compare-page-link']}`}>
                  <div className={viewStyles['compare-page-detail-small']}>{c.Subject}</div>
                  <div className={viewStyles['compare-page-row']}>
                    <span>{c.Hash.slice(0, 7)}</span>
                    <span>{c.Author}</span>
                    <RelativeTime date={c.Timestamp} />
                  </div>
                </Link>
              ))}
            </Card>
          )}
          <Diff files={diff.files} />
        </>
      )}
    </div>
  )
}
