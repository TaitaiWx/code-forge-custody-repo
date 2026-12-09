import { Alert, Avatar, Badge, Card, LoadingState } from 'minerva-design'
import { useEffect, useState } from 'react'
import { useParams } from 'react-router-dom'
import { ApiError, Profile, type ActivityEntry, type Repo, type User } from '../api'
import CommitActivity from '../components/CommitActivity'
import RepoCard from '../components/RepoCard'
import { useT } from '../i18n'
import viewStyles from './Profile.module.css'

export default function ProfilePage() {
  const t = useT()
  const { username = '' } = useParams<{ username: string }>()
  const [data, setData] = useState<{ user: User; repos: Repo[]; starred: Repo[]; activity: ActivityEntry[] } | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    setError(null)
    setData(null)
    Profile.get(username)
      .then((res) => { if (!cancelled) setData(res) })
      .catch((e) => { if (!cancelled) setError(e instanceof ApiError ? e.message : 'Failed') })
    return () => { cancelled = true }
  }, [username])

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (!data) return <LoadingState size="medium" label={t('common.loading')} />

  return (
    <div className={viewStyles['profile-page-grid']}>
      <aside className={viewStyles['profile-page-aside']}>
        <Avatar name={data.user.username} size="large" shape="rounded" />
        <div className={viewStyles['profile-page-meta']}>
          <div className={viewStyles['profile-page-name-row']}>
            <h1 className={viewStyles['profile-page-heading']}>{data.user.username}</h1>
            {data.user.is_admin && (
              <Badge variant="subtle" color="primary" size="small" content={t('nav.admin')} />
            )}
          </div>
          {data.user.email && (
            <div className={viewStyles['profile-page-detail-small']}>{data.user.email}</div>
          )}
        </div>
      </aside>

      <main className={viewStyles['profile-page-main']}>
        <CommitActivity repos={data.repos} activity={data.activity} weeks={30} limit={10} />

        <Section title={t('nav.repos')} count={data.repos.length}>
          {data.repos.length === 0 ? (
            <div className={viewStyles['profile-page-empty']}>{t('profile.empty.repos')}</div>
          ) : (
            <Card padding="none" className="rows">
              {data.repos.map((r) => <RepoCard key={r.id} repo={r} />)}
            </Card>
          )}
        </Section>

        {data.starred.length > 0 && (
          <Section title={t('profile.starred')} count={data.starred.length}>
            <Card padding="none" className="rows">
              {data.starred.map((r) => <RepoCard key={r.id} repo={r} />)}
            </Card>
          </Section>
        )}
      </main>
    </div>
  )
}

function Section({ title, count, children }: { title: string; count: number; children: React.ReactNode }) {
  return (
    <section className={viewStyles['section-section']}>
      <div className={viewStyles['section-head']}>
        <h2 className={viewStyles['section-subheading']}>{title}</h2>
        <span className={viewStyles['section-count']}>{count}</span>
      </div>
      {children}
    </section>
  )
}
