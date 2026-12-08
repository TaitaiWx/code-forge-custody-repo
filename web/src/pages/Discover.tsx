import { Badge, Card, SegmentedControl } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Discover, type DiscoverRepo } from '../api'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'
import viewStyles from './Discover.module.css'

export default function DiscoverPage() {
  const t = useT()
  const [params, setParams] = useSearchParams()
  const sort = (params.get('sort') as 'stars' | 'recent') || 'stars'
  const [items, setItems] = useState<DiscoverRepo[] | null>(null)
  useEffect(() => {
    setItems(null)
    Discover.list(sort, 50).then(setItems).catch(() => setItems([]))
  }, [sort])
  return (
    <div className={viewStyles['discover-page-section']}>
      <header className={viewStyles['discover-page-header']}>
        <h1 className={viewStyles['discover-page-heading']}>{t('nav.discover')}</h1>
        <SegmentedControl
          size="small"
          value={sort}
          onChange={(v) => setParams({ sort: v })}
          options={[
            { value: 'stars', label: t('discover.sort.stars') },
            { value: 'recent', label: t('discover.sort.recent') },
          ]}
        />
      </header>
      {items === null ? (
        <div className="quiet-copy">{t('common.loading')}</div>
      ) : items.length === 0 ? (
        <div className="supporting-copy">{t('discover.empty')}</div>
      ) : (
        <Card padding="none" className="rows">
          {items.map((r) => (
            <Link key={`${r.owner}/${r.name}`} to={`/${encodeURIComponent(r.owner)}/${encodeURIComponent(r.name)}`} className={`row-hover ${viewStyles['discover-page-link']}`}>
              <div className={viewStyles['discover-page-row']}>
                <span className={viewStyles['discover-page-detail']}>
                  {r.owner}/<span className={viewStyles['discover-page-detail-2']}>{r.name}</span>
                </span>
                <Badge variant="outline" color="neutral" size="small" content={t('repo.public')} />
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
                  {r.topics.slice(0, 6).map((topic) => (
                    <span key={topic} className={viewStyles['discover-page-detail-3']}>{topic}</span>
                  ))}
                </div>
              )}
              <div className={viewStyles['discover-page-detail-compact']}>
                {t('repo.updated')} <RelativeTime date={r.updated_at} />
              </div>
            </Link>
          ))}
        </Card>
      )}
    </div>
  )
}
