import { Link } from 'react-router-dom'
import RelativeTime from './RelativeTime'
import { useT } from '../i18n'
import type { Repo } from '../api'
import viewStyles from './RepoCard.module.css'

// Standardized repo list-card. Used by Repos, Discover, and Profile so all
// three pages have identical "is this repo alive?" affordances:
//   - visibility chip (always shown — public OR private)
//   - archived flag
//   - fork-of indicator
//   - description
//   - relative-time updated
//
// Topics + star count + PR/issue counts are intentionally NOT here yet —
// those need a bulk-fetch endpoint that we don't have. When we add it the
// chips slot below has room for them.
export default function RepoCard({ repo, starCount }: { repo: Repo; starCount?: number }) {
  const t = useT()
  return (
    <Link to={`/${repo.owner}/${repo.name}`} className={`row-hover ${viewStyles['link']}`}>
      <div className={viewStyles['row']}>
        <span className={viewStyles['detail']}>
          {repo.owner}/<span className={viewStyles['detail-2']}>{repo.name}</span>
        </span>
        <Chip kind={repo.is_private ? 'private' : 'public'} label={repo.is_private ? t('repo.private') : t('repo.public')} />
        {repo.is_archived && <Chip kind="archived" label={t('repo.archived')} />}
        {repo.parent_id && <Chip kind="fork" label={t('repo.fork.chip')} />}
        {typeof starCount === 'number' && starCount > 0 && (
          <span className={viewStyles['caption']}>
            <span className={viewStyles['status']}>★</span>
            {starCount}
          </span>
        )}
      </div>
      {repo.description && (
        <div className={viewStyles['detail-small']}>{repo.description}</div>
      )}
      <div className={viewStyles['detail-compact']}>
        {t('repo.updated')} <RelativeTime date={repo.updated_at} />
      </div>
    </Link>
  )
}

function Chip({ kind, label }: { kind: 'public' | 'private' | 'archived' | 'fork'; label: string }) {
  const styles: Record<string, string> = {
    public:   viewStyles['chip-public'],
    private:  viewStyles['chip-public'],
    archived: viewStyles['chip-archived'],
    fork:     viewStyles['chip-fork'],
  }
  return (
    <span className={`${viewStyles['chip-detail']} ` + styles[kind]}>
      {label}
    </span>
  )
}
