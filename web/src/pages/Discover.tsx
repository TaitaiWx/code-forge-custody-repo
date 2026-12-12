import { Alert, List, ListItem, PageHeader, TextLink, Empty, LoadingState, SegmentedControl } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { Discover, type DiscoverRepo } from '../api'
import { Icon } from '../components/Icon'
import { useDocumentTitle } from '../hooks'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'
import viewStyles from './Discover.module.css'

export default function DiscoverPage() {
  const t = useT()
  useDocumentTitle(t('nav.discover'))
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
    <div className={viewStyles.page}>
      <PageHeader title={t('nav.discover')} actions={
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
      } />
      {failed ? (
        <Alert color="danger" size="small">{t('common.failed')}</Alert>
      ) : items === null ? (
        <LoadingState size="small" label={t('common.loading')} />
      ) : items.length === 0 ? (
        <Empty size="small" description={t('discover.empty')} />
      ) : (
        <List bordered dividers={false} aria-label={t('nav.discover')}>
          {items.map((repo) => <ListItem key={repo.owner + '/' + repo.name} icon={<Icon name="repos" size={20} />}
            primary={<TextLink asChild><Link to={`/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}`}>{repo.owner}/{repo.name}</Link></TextLink>}
            secondary={<div className={viewStyles.description}>{repo.description && <p>{repo.description}</p>}
              {(repo.topics?.length || repo.license) ? <small>{[...(repo.topics?.slice(0, 6) ?? []), repo.license].filter(Boolean).join(' · ')}</small> : null}
            </div>}
            actions={<div className={viewStyles.metadata}>
              <span aria-label={t('discover.sort.stars')}><Icon name="star" size={14} /> {repo.stars}</span>
              <RelativeTime date={repo.updated_at} />
            </div>} />)}
        </List>
      )}
    </div>
  )
}
