import { Badge } from 'minerva-design'
import type { CSSProperties } from 'react'
import { Link } from 'react-router-dom'
import RelativeTime from './RelativeTime'
import { Icon } from './Icon'
import { useT } from '../i18n'
import type { Repo } from '../api'
import styles from './RepoCard.module.css'

export default function RepoCard({ repo, starCount, index = 0 }: { repo: Repo; starCount?: number; index?: number }) {
  const t = useT()
  return (
    <Link
      to={`/${repo.owner}/${repo.name}`}
      className={`row-hover ${styles.link}`}
      style={{ '--card-delay': `${Math.min(index, 10) * 35}ms` } as CSSProperties}
    >
      <div className={styles.repoIcon}><Icon name="repos" size={19} /></div>
      <div className={styles.body}>
        <div className={styles.row}>
          <span className={styles.title}>{repo.owner}/<strong>{repo.name}</strong></span>
          <Chip kind={repo.is_private ? 'private' : 'public'} label={repo.is_private ? t('repo.private') : t('repo.public')} />
          {repo.is_archived && <Chip kind="archived" label={t('repo.archived')} />}
          {repo.parent_id && <Chip kind="fork" label={t('repo.fork.chip')} />}
        </div>
        {repo.description && <p className={styles.description}>{repo.description}</p>}
        <div className={styles.meta}>
          <span><Icon name="branch" size={12} />{repo.default_branch}</span>
          <span><Icon name="clock" size={12} />{t('repo.updated')} <RelativeTime date={repo.updated_at} /></span>
          {typeof starCount === 'number' && starCount > 0 && <span><Icon name="star" size={12} />{starCount}</span>}
        </div>
      </div>
      <div className={styles.open}><span>OPEN</span><Icon name="arrow" size={16} /></div>
    </Link>
  )
}

function Chip({ kind, label }: { kind: 'public' | 'private' | 'archived' | 'fork'; label: string }) {
  return (
    <Badge
      variant={kind === 'public' ? 'subtle' : 'outline'}
      color={kind === 'public' ? 'success' : kind === 'archived' ? 'warning' : 'neutral'}
      size="small"
      className={styles.chip}
      icon={kind === 'private' ? <Icon name="lock" size={10} /> : undefined}
      content={label}
    />
  )
}
