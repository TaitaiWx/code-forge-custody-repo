import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Discover, type DiscoverRepo } from '../api'
import RelativeTime from '../components/RelativeTime'

export default function DiscoverPage() {
  const [params, setParams] = useSearchParams()
  const sort = (params.get('sort') as 'stars' | 'recent') || 'stars'
  const [items, setItems] = useState<DiscoverRepo[] | null>(null)
  useEffect(() => {
    setItems(null)
    Discover.list(sort, 50).then(setItems).catch(() => setItems([]))
  }, [sort])
  return (
    <div className="space-y-5">
      <header>
        <h1 className="text-xl font-semibold">Discover</h1>
        <p className="text-sm text-fg-muted mt-1">Public repositories on this instance.</p>
      </header>
      <nav className="flex gap-1 text-sm">
        {(['stars', 'recent'] as const).map((s) => (
          <button
            key={s}
            onClick={() => setParams({ sort: s })}
            className={'rounded-md px-2.5 py-1 transition-colors ' + (sort === s ? 'bg-bg-hover text-fg' : 'text-fg-muted hover:text-fg hover:bg-bg-hover')}
          >
            {s === 'stars' ? 'Most starred' : 'Recently updated'}
          </button>
        ))}
      </nav>
      {items === null ? (
        <div className="text-sm text-fg-subtle">Loading…</div>
      ) : items.length === 0 ? (
        <div className="text-sm text-fg-muted">No public repositories yet.</div>
      ) : (
        <div className="panel rows">
          {items.map((r) => (
            <Link key={`${r.owner}/${r.name}`} to={`/${encodeURIComponent(r.owner)}/${encodeURIComponent(r.name)}`} className="block p-4 row-hover">
              <div className="flex items-center gap-2 flex-wrap">
                <span className="font-medium text-fg">
                  {r.owner}/<span className="text-accent">{r.name}</span>
                </span>
                <span className="text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 border border-line text-fg-subtle">
                  public
                </span>
                {r.license && (
                  <span className="text-[10px] rounded px-1.5 py-0.5 bg-bg-subtle border border-line text-fg-muted">
                    {r.license}
                  </span>
                )}
                <span className="ml-auto text-xs text-fg-subtle inline-flex items-center gap-1">
                  <span className="text-amber-400">★</span> {r.stars}
                </span>
              </div>
              {r.description && <div className="text-sm text-fg-muted mt-1.5">{r.description}</div>}
              {r.topics && r.topics.length > 0 && (
                <div className="flex flex-wrap gap-1 mt-2">
                  {r.topics.slice(0, 6).map((t) => (
                    <span key={t} className="text-[11px] px-1.5 py-0.5 rounded bg-accent/10 text-accent">{t}</span>
                  ))}
                </div>
              )}
              <div className="text-xs text-fg-subtle mt-2">Updated <RelativeTime date={r.updated_at} /></div>
            </Link>
          ))}
        </div>
      )}
    </div>
  )
}
