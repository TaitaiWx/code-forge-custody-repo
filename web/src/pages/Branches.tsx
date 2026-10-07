import { useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Repos as RepoApi, type Branch, type Tag, Tags } from '../api'

export default function Branches() {
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [branches, setBranches] = useState<Branch[]>([])
  const [tags, setTags] = useState<Tag[]>([])
  const [error, setError] = useState<string | null>(null)
  const [tab, setTab] = useState<'branches' | 'tags'>('branches')

  useEffect(() => {
    Promise.all([RepoApi.branches(owner, name), Tags.list(owner, name)])
      .then(([b, t]) => { setBranches(b); setTags(t ?? []) })
      .catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [owner, name])

  if (error) return <div className="text-sm text-red-400">{error}</div>

  return (
    <div className="space-y-4">
      <header>
        <h2 className="text-lg font-semibold">Branches & tags</h2>
      </header>
      <nav className="tabs">
        <button onClick={() => setTab('branches')} className={'tab' + (tab === 'branches' ? ' tab-active' : '')}>Branches ({branches.length})</button>
        <button onClick={() => setTab('tags')} className={'tab' + (tab === 'tags' ? ' tab-active' : '')}>Tags ({tags.length})</button>
      </nav>

      {tab === 'branches' && (
        <div className="panel rows">
          {branches.length === 0 ? (
            <div className="p-6 text-center text-sm text-fg-muted">No branches.</div>
          ) : branches.map((b) => (
            <Link key={b.name} to={`/${owner}/${name}/tree/${b.name}`} className="block p-3 row-hover flex items-center justify-between">
              <span className="font-mono text-sm text-accent">{b.name}</span>
              <span className="font-mono text-xs text-fg-subtle">{b.commit.slice(0, 7)}</span>
            </Link>
          ))}
        </div>
      )}

      {tab === 'tags' && (
        <div className="panel rows">
          {tags.length === 0 ? (
            <div className="p-6 text-center text-sm text-fg-muted">
              No tags. Create one with <code className="font-mono">git tag v1.0.0 && git push --tags</code>.
            </div>
          ) : tags.map((t) => (
            <div key={t.name} className="p-3 flex items-center justify-between">
              <div>
                <span className="font-mono text-sm text-accent">{t.name}</span>
                {t.message && <div className="text-xs text-fg-muted mt-1">{t.message.slice(0, 100)}</div>}
              </div>
              <span className="font-mono text-xs text-fg-subtle">{t.commit.slice(0, 7)}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
