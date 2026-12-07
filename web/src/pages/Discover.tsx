import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Discover, type DiscoverRepo } from '../api'
import RelativeTime from '../components/RelativeTime'
import viewStyles from './Discover.module.css'

export default function DiscoverPage() {
  const [params, setParams] = useSearchParams()
  const sort = (params.get('sort') as 'stars' | 'recent') || 'stars'
  const [items, setItems] = useState<DiscoverRepo[] | null>(null)
  useEffect(() => {
    setItems(null)
    Discover.list(sort, 50).then(setItems).catch(() => setItems([]))
  }, [sort])
  return (
    <div className={viewStyles['discover-page-section']}>
      <header>
        <h1 className={viewStyles['discover-page-heading']}>Discover</h1>
        <p className={viewStyles['discover-page-description']}>Public repositories on this instance.</p>
      </header>
      <nav className={viewStyles['discover-page-nav']}>
        {(['stars', 'recent'] as const).map((s) => (
          <Button variant="ghost" color="neutral" size="small"
            key={s}
            onClick={() => setParams({ sort: s })}
            className={`${viewStyles['discover-page-action']} ` + (sort === s ? viewStyles['discover-page-selected'] : viewStyles['discover-page-muted'])}
          >
            {s === 'stars' ? 'Most starred' : 'Recently updated'}
          </Button>
        ))}
      </nav>
      {items === null ? (
        <div className="quiet-copy">Loading…</div>
      ) : items.length === 0 ? (
        <div className="supporting-copy">No public repositories yet.</div>
      ) : (
        <Card padding="none" className="rows">
          {items.map((r) => (
            <Link key={`${r.owner}/${r.name}`} to={`/${encodeURIComponent(r.owner)}/${encodeURIComponent(r.name)}`} className={`row-hover ${viewStyles['discover-page-link']}`}>
              <div className={viewStyles['discover-page-row']}>
                <span className={viewStyles['discover-page-detail']}>
                  {r.owner}/<span className={viewStyles['discover-page-detail-2']}>{r.name}</span>
                </span>
                <span className={viewStyles['discover-page-caption']}>
                  public
                </span>
                {r.license && (
                  <span className={viewStyles['discover-page-caption-muted']}>
                    {r.license}
                  </span>
                )}
                <span className={viewStyles['discover-page-caption-compact']}>
                  <span className={viewStyles['discover-page-status']}>★</span> {r.stars}
                </span>
              </div>
              {r.description && <div className={viewStyles['discover-page-detail-small']}>{r.description}</div>}
              {r.topics && r.topics.length > 0 && (
                <div className={viewStyles['discover-page-row-dense']}>
                  {r.topics.slice(0, 6).map((t) => (
                    <span key={t} className={viewStyles['discover-page-detail-3']}>{t}</span>
                  ))}
                </div>
              )}
              <div className={viewStyles['discover-page-detail-compact']}>Updated <RelativeTime date={r.updated_at} /></div>
            </Link>
          ))}
        </Card>
      )}
    </div>
  )
}
