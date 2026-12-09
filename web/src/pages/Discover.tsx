import { Alert, Badge, Card, Empty, LoadingState, SegmentedControl } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Discover, type DiscoverRepo } from '../api'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'
import viewStyles from './Discover.module.css'

export default function DiscoverPage() {
  const t = useT()
  const [params, setParams] = useSearchParams()
  const sort = params.get('sort') === 'recent' ? 'recent' : 'stars'
  const [items, setItems] = useState<DiscoverRepo[] | null>(null)
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    let current = true
    setItems(null)
    setFailed(false)
    Discover.list(sort, 50)
      .then((repos) => { if (current) setItems(repos ?? []) })
      .catch(() => { if (current) setFailed(true) })
    return () => { current = false }
  }, [sort])
  return (
    <div className={viewStyles['discover-page-section']}>
      <header className={viewStyles['discover-page-header']}>
        <h1 className={viewStyles['discover-page-heading']}>{t('nav.discover')}</h1>
        <SegmentedControl
          size="small"
          aria-label={t('nav.discover')}
          value={sort}
          onChange={(v) => setParams({ sort: v })}
          options={[
            { value: 'stars', label: t('discover.sort.stars') },
            { value: 'recent', label: t('discover.sort.recent') },
          ]}
        />
      </header>
      {failed ? (
        <Alert color="danger" size="small">{t('common.failed')}</Alert>
      ) : items === null ? (
        <LoadingState size="small" label={t('common.loading')} />
      ) : items.length === 0 ? (
        <Empty size="small" description={t('discover.empty')} />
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
