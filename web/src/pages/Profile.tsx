import { Alert, Avatar, Badge, Card, Empty, LoadingState } from 'minerva-design'
import { useEffect, useState } from 'react'
import { useParams } from 'react-router-dom'
import { ApiError, Profile, type ActivityEntry, type Repo, type User } from '../api'
import RelativeTime from '../components/RelativeTime'
import RepoCard from '../components/RepoCard'
import { useT } from '../i18n'
import viewStyles from './Profile.module.css'

export default function ProfilePage() {
  const t = useT()
  const { username = '' } = useParams<{ username: string }>()
  const [data, setData] = useState<{ user: User; repos: Repo[]; starred: Repo[]; activity: ActivityEntry[] } | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    Profile.get(username).then(setData).catch((e) => setError(e instanceof ApiError ? e.message : 'Failed'))
  }, [username])

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (!data) return <LoadingState size="medium" label={t('common.loading')} />

  return (
    <div className={viewStyles['profile-page-grid']}>
      <aside className={viewStyles['profile-page-aside']}>
        <Avatar name={data.user.username} size="large" shape="rounded" />
        <div>
          <h1 className={viewStyles['profile-page-heading']}>{data.user.username}</h1>
          <div className={viewStyles['profile-page-detail-small']}>{data.user.email}</div>
          {data.user.is_admin && (
            <Badge variant="subtle" color="primary" size="small" content={t('nav.admin')} />
          )}
        </div>
      </aside>

      <main className={viewStyles['profile-page-main']}>
        <Section title={`${t('nav.repos')} (${data.repos.length})`}>
          {data.repos.length === 0 ? (
            <Empty size="small" description="—" />
          ) : (
            <Card padding="none" className="rows">
              {data.repos.map((r) => <RepoCard key={r.id} repo={r} />)}
            </Card>
          )}
        </Section>

        <Section title={`★ (${data.starred.length})`}>
          {data.starred.length === 0 ? (
            <Empty size="small" description="—" />
          ) : (
            <Card padding="none" className="rows">
              {data.starred.map((r) => <RepoCard key={r.id} repo={r} />)}
            </Card>
          )}
        </Section>

        <Section title={`${t('admin.tab.activity')} (${data.activity.length})`}>
          {data.activity.length === 0 ? (
            <Empty size="small" description="—" />
          ) : (
            <Card padding="none" className="rows">
              {data.activity.map((a) => (
                <div key={a.id} className={viewStyles['profile-page-detail-2']}>
                  <span className={viewStyles['profile-page-detail-3']}>{describeActivity(a)}</span>
                  <span className={viewStyles['profile-page-caption']}><RelativeTime date={a.created_at} /></span>
                </div>
              ))}
            </Card>
          )}
        </Section>
      </main>
    </div>
  )
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className={viewStyles['section-section']}>
      <h2 className={viewStyles['section-subheading']}>{title}</h2>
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
