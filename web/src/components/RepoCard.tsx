import { Link } from 'react-router-dom'
import RelativeTime from './RelativeTime'
import { useT } from '../i18n'
import type { Repo } from '../api'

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
    <Link to={`/${repo.owner}/${repo.name}`} className="block p-4 row-hover">
      <div className="flex items-center gap-2 flex-wrap">
        <span className="font-medium text-fg">
          {repo.owner}/<span className="text-accent">{repo.name}</span>
        </span>
        <Chip kind={repo.is_private ? 'private' : 'public'} label={repo.is_private ? t('repo.private') : t('repo.public')} />
        {repo.is_archived && <Chip kind="archived" label={t('repo.archived')} />}
        {repo.parent_id && <Chip kind="fork" label={t('repo.fork.chip')} />}
        {typeof starCount === 'number' && starCount > 0 && (
          <span className="ml-auto text-xs text-fg-subtle inline-flex items-center gap-1">
            <span className="text-amber-400">★</span>
            {starCount}
          </span>
        )}
      </div>
      {repo.description && (
        <div className="text-sm text-fg-muted mt-1.5">{repo.description}</div>
      )}
      <div className="text-xs text-fg-subtle mt-2">
        {t('repo.updated')} <RelativeTime date={repo.updated_at} />
      </div>
    </Link>
  )
}

function Chip({ kind, label }: { kind: 'public' | 'private' | 'archived' | 'fork'; label: string }) {
  const styles: Record<string, string> = {
    public:   'border border-line text-fg-subtle',
    private:  'border border-line text-fg-subtle',
    archived: 'bg-amber-500/15 text-amber-300 border border-amber-700/30',
    fork:     'bg-bg-subtle text-fg-muted border border-line',
  }
  return (
    <span className={'text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 ' + styles[kind]}>
      {label}
    </span>
  )
}
