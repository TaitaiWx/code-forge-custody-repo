import { useEffect, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Profile, type ActivityEntry, type Repo, type User } from '../api'
import RelativeTime from '../components/RelativeTime'
import RepoCard from '../components/RepoCard'
import { useT } from '../i18n'

export default function ProfilePage() {
  const t = useT()
  const { username = '' } = useParams<{ username: string }>()
  const [data, setData] = useState<{ user: User; repos: Repo[]; starred: Repo[]; activity: ActivityEntry[] } | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    Profile.get(username).then(setData).catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [username])

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!data) return <div className="text-sm text-fg-subtle">{t('common.loading')}</div>

  return (
    <div className="grid grid-cols-1 sm:grid-cols-[260px_1fr] gap-6 sm:gap-8">
      <aside className="space-y-3">
        <div className="w-20 h-20 rounded-full bg-bg-panel border border-line flex items-center justify-center text-3xl text-fg-muted font-semibold">
          {data.user.username[0]?.toUpperCase()}
        </div>
        <div>
          <h1 className="text-xl font-semibold">{data.user.username}</h1>
          <div className="text-sm text-fg-muted break-all">{data.user.email}</div>
          {data.user.is_admin && (
            <div className="text-[10px] uppercase tracking-wider text-amber-400 mt-1">{t('nav.admin')}</div>
          )}
        </div>
      </aside>

      <main className="space-y-8 min-w-0">
        <Section title={`${t('nav.repos')} (${data.repos.length})`}>
          {data.repos.length === 0 ? (
            <div className="p-4 text-sm text-fg-subtle">—</div>
          ) : (
            <div className="panel rows">
              {data.repos.map((r) => <RepoCard key={r.id} repo={r} />)}
            </div>
          )}
        </Section>

        <Section title={`★ (${data.starred.length})`}>
          {data.starred.length === 0 ? (
            <div className="p-4 text-sm text-fg-subtle">—</div>
          ) : (
            <div className="panel rows">
              {data.starred.map((r) => <RepoCard key={r.id} repo={r} />)}
            </div>
          )}
        </Section>

        <Section title={`${t('admin.tab.activity')} (${data.activity.length})`}>
          {data.activity.length === 0 ? (
            <div className="p-4 text-sm text-fg-subtle">—</div>
          ) : (
            <div className="panel rows">
              {data.activity.map((a) => (
                <div key={a.id} className="p-3 text-sm">
                  <span className="text-fg">{describeActivity(a)}</span>
                  <span className="text-xs text-fg-subtle ml-2"><RelativeTime date={a.created_at} /></span>
                </div>
              ))}
            </div>
          )}
        </Section>
      </main>
    </div>
  )
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-medium text-fg-muted uppercase tracking-wider">{title}</h2>
      {children}
    </section>
  )
}

function describeActivity(a: ActivityEntry): string {
  const repo = a.payload?.repo
  const repoName = repo ? `${repo.owner}/${repo.name}` : 'a repo'
  switch (a.kind) {
    case 'push':
      return `${a.actor} pushed to ${a.payload.ref?.replace('refs/heads/', '') || 'a branch'} in ${repoName}`
    case 'pr.opened':
      return `${a.actor} opened PR #${a.payload.pr?.number} in ${repoName}: ${a.payload.pr?.title}`
    case 'pr.merged':
      return `${a.actor} merged PR #${a.payload.pr?.number} in ${repoName}`
    case 'pr.closed':
      return `${a.actor} closed PR #${a.payload.pr?.number} in ${repoName}`
    case 'issue.opened':
      return `${a.actor} opened issue #${a.payload.issue?.number} in ${repoName}`
    case 'issue.closed':
      return `${a.actor} closed issue #${a.payload.issue?.number} in ${repoName}`
    case 'release.created':
      return `${a.actor} published release ${a.payload.tag} in ${repoName}`
    case 'repo.created':
      return `${a.actor} created repository ${repoName}`
    default:
      return `${a.actor} ${a.kind}`
  }
}
