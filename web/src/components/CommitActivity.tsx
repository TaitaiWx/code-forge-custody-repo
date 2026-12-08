import { Card } from 'minerva-design'
import { useEffect, useMemo, useState, type CSSProperties } from 'react'
import { Link } from 'react-router-dom'
import { Repos, type ActivityEntry, type Commit, type Repo } from '../api'
import { useLang, useT } from '../i18n'
import { Icon } from './Icon'
import RelativeTime from './RelativeTime'
import styles from './CommitActivity.module.css'

type CommitRecord = {
  hash: string
  short: string
  subject: string
  author: string
  date: string
  owner: string
  repo: string
}

type Props = {
  repos: Repo[]
  activity?: ActivityEntry[]
  weeks?: number
  limit?: number
  compact?: boolean
}

function dayKey(date: Date): string {
  const y = date.getFullYear()
  const m = String(date.getMonth() + 1).padStart(2, '0')
  const d = String(date.getDate()).padStart(2, '0')
  return `${y}-${m}-${d}`
}

function parseDate(raw: string): Date | null {
  const parsed = new Date(raw)
  return Number.isNaN(parsed.getTime()) ? null : parsed
}

function intensity(count: number, max: number): 0 | 1 | 2 | 3 | 4 {
  if (count <= 0) return 0
  if (max <= 1) return 2
  const ratio = count / max
  if (ratio <= 0.25) return 1
  if (ratio <= 0.5) return 2
  if (ratio <= 0.75) return 3
  return 4
}

export default function CommitActivity({
  repos,
  activity = [],
  weeks = 16,
  limit = 8,
  compact = false,
}: Props) {
  const t = useT()
  const [lang] = useLang()
  const [commits, setCommits] = useState<CommitRecord[]>([])
  const [loading, setLoading] = useState(false)

  const repoSignature = useMemo(
    () => repos
      .slice()
      .sort((a, b) => new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime())
      .slice(0, 8)
      .map((r) => `${r.owner}/${r.name}@${r.default_branch}:${r.updated_at}`)
      .join('|'),
    [repos],
  )

  useEffect(() => {
    const targets = repos
      .slice()
      .sort((a, b) => new Date(b.updated_at).getTime() - new Date(a.updated_at).getTime())
      .slice(0, 8)

    if (targets.length === 0) {
      setCommits([])
      setLoading(false)
      return
    }

    let cancelled = false
    setLoading(true)

    Promise.all(
      targets.map(async (repo) => {
        try {
          const list: Commit[] = await Repos.commits(repo.owner, repo.name, repo.default_branch, 30)
          return (list ?? []).map((c) => ({
            hash: c.Hash,
            short: c.Hash.slice(0, 7),
            subject: c.Subject,
            author: c.Author,
            date: c.Timestamp,
            owner: repo.owner,
            repo: repo.name,
          }))
        } catch {
          return [] as CommitRecord[]
        }
      }),
    )
      .then((groups) => {
        if (cancelled) return
        const seen = new Set<string>()
        const merged = groups
          .flat()
          .filter((item) => {
            const key = `${item.owner}/${item.repo}:${item.hash}`
            if (seen.has(key)) return false
            seen.add(key)
            return true
          })
          .sort((a, b) => new Date(b.date).getTime() - new Date(a.date).getTime())
        setCommits(merged)
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })

    return () => { cancelled = true }
  }, [repoSignature])

  const calendar = useMemo(() => {
    const counts = new Map<string, number>()

    for (const c of commits) {
      const dt = parseDate(c.date)
      if (!dt) continue
      const k = dayKey(dt)
      counts.set(k, (counts.get(k) ?? 0) + 1)
    }

    if (commits.length === 0) {
      for (const a of activity) {
        const dt = parseDate(a.created_at)
        if (!dt) continue
        const k = dayKey(dt)
        counts.set(k, (counts.get(k) ?? 0) + 1)
      }
    }

    const today = new Date()
    today.setHours(0, 0, 0, 0)
    const endOffset = 6 - today.getDay()
    const totalDays = weeks * 7
    const start = new Date(today)
    start.setDate(today.getDate() + endOffset - (totalDays - 1))

    const columns: { key: string; date: string; count: number; future: boolean; month: number }[][] = []
    let maxCount = 0
    let totalCount = 0

    for (let w = 0; w < weeks; w++) {
      const col: { key: string; date: string; count: number; future: boolean; month: number }[] = []
      for (let d = 0; d < 7; d++) {
        const cur = new Date(start)
        cur.setDate(start.getDate() + w * 7 + d)
        const key = dayKey(cur)
        const future = cur.getTime() > today.getTime()
        const count = future ? 0 : (counts.get(key) ?? 0)
        if (count > maxCount) maxCount = count
        totalCount += count
        col.push({ key, date: key, count, future, month: cur.getMonth() })
      }
      columns.push(col)
    }

    const months: { colIndex: number; label: string }[] = []
    let prevMonth = -1
    columns.forEach((col, colIndex) => {
      const m = col[0].month
      if (m !== prevMonth && (colIndex === 0 || colIndex - (months[months.length - 1]?.colIndex ?? -4) >= 3)) {
        const label = lang === 'zh'
          ? `${m + 1}月`
          : new Date(2026, m, 1).toLocaleString('en-US', { month: 'short' })
        months.push({ colIndex, label })
        prevMonth = m
      }
    })

    return { columns, maxCount, totalCount, months }
  }, [commits, activity, weeks, lang])

  const visibleCommits = commits.slice(0, limit)
  const fallbackActivity = commits.length === 0 ? activity.slice(0, limit) : []

  return (
    <Card as="section" padding="none" className={`${styles.card} ${compact ? styles.compact : ''}`}>
      <div className={styles.header}>
        <div className={styles.titleRow}>
          <Icon name="commit" size={16} />
          <h2>{t('activity.commits.title')}</h2>
        </div>
        <span className={styles.summary}>
          {lang === 'zh' ? `${calendar.totalCount} 次提交` : `${calendar.totalCount} commits`}
        </span>
      </div>

      <div className={styles.heatmapWrap}>
        <div className={styles.months} style={{ '--weeks': weeks } as CSSProperties}>
          {calendar.months.map((m) => (
            <span
              key={`${m.colIndex}-${m.label}`}
              style={m.colIndex >= weeks - 2
                ? { gridColumn: `${Math.max(1, m.colIndex)} / -1`, justifySelf: 'end' }
                : { gridColumnStart: m.colIndex + 1 }}
            >
              {m.label}
            </span>
          ))}
        </div>
        <div className={styles.grid} style={{ '--weeks': weeks } as CSSProperties} role="img" aria-label={t('activity.commits.title')}>
          {calendar.columns.map((col, ci) => (
            <div key={ci} className={styles.col}>
              {col.map((cell) => {
                const lvl = cell.future ? 0 : intensity(cell.count, calendar.maxCount)
                const tip = cell.future
                  ? ''
                  : lang === 'zh'
                    ? `${cell.date} · ${cell.count} 次提交`
                    : `${cell.date} · ${cell.count} commit${cell.count === 1 ? '' : 's'}`
                return (
                  <span
                    key={cell.key}
                    className={styles.cell}
                    data-level={lvl}
                    data-future={cell.future ? 'true' : undefined}
                    title={tip}
                  />
                )
              })}
            </div>
          ))}
        </div>
        <div className={styles.legend}>
          <span>{lang === 'zh' ? '少' : 'Less'}</span>
          <i className={styles.cell} data-level={0} />
          <i className={styles.cell} data-level={1} />
          <i className={styles.cell} data-level={2} />
          <i className={styles.cell} data-level={3} />
          <i className={styles.cell} data-level={4} />
          <span>{lang === 'zh' ? '多' : 'More'}</span>
        </div>
      </div>

      <div className={styles.feed}>
        {loading && commits.length === 0 ? (
          <div className={styles.empty}>{t('common.loading')}</div>
        ) : visibleCommits.length > 0 ? (
          visibleCommits.map((c) => (
            <div key={`${c.owner}/${c.repo}:${c.hash}`} className={styles.item}>
              <Link to={`/${c.owner}/${c.repo}/commits/${c.hash}`} className={styles.sha}>
                {c.short}
              </Link>
              <div className={styles.itemBody}>
                <Link to={`/${c.owner}/${c.repo}/commits/${c.hash}`} className={styles.subject}>
                  {c.subject}
                </Link>
                <div className={styles.meta}>
                  <Link to={`/${c.owner}/${c.repo}`} className={styles.repoLink}>
                    {c.owner}/{c.repo}
                  </Link>
                  <span>·</span>
                  <span><RelativeTime date={c.date} /></span>
                </div>
              </div>
            </div>
          ))
        ) : fallbackActivity.length > 0 ? (
          fallbackActivity.map((a) => (
            <div key={a.id} className={styles.item}>
              <span className={styles.dot} />
              <div className={styles.itemBody}>
                <span className={styles.subject}>{describeActivity(a, lang)}</span>
                <div className={styles.meta}>
                  <RelativeTime date={a.created_at} />
                </div>
              </div>
            </div>
          ))
        ) : (
          <div className={styles.empty}>{t('activity.commits.empty')}</div>
        )}
      </div>
    </Card>
  )
}

function describeActivity(a: ActivityEntry, lang: 'zh' | 'en'): string {
  const repo = a.payload?.repo
  const repoName = repo ? `${repo.owner}/${repo.name}` : ''
  switch (a.kind) {
    case 'push': {
      const branch = a.payload.ref?.replace('refs/heads/', '') || 'main'
      return lang === 'zh' ? `推送到 ${repoName} (${branch})` : `Pushed to ${repoName} (${branch})`
    }
    case 'pr.opened':
      return lang === 'zh'
        ? `创建 PR #${a.payload.pr?.number} · ${a.payload.pr?.title ?? repoName}`
        : `Opened PR #${a.payload.pr?.number} in ${repoName}`
    case 'pr.merged':
      return lang === 'zh' ? `合并 PR #${a.payload.pr?.number} · ${repoName}` : `Merged PR #${a.payload.pr?.number} in ${repoName}`
    case 'issue.opened':
      return lang === 'zh' ? `创建议题 #${a.payload.issue?.number} · ${repoName}` : `Opened issue #${a.payload.issue?.number} in ${repoName}`
    case 'release.created':
      return lang === 'zh' ? `发布版本 ${a.payload.tag} · ${repoName}` : `Published release ${a.payload.tag} in ${repoName}`
    case 'repo.created':
      return lang === 'zh' ? `创建仓库 ${repoName}` : `Created ${repoName}`
    default:
      return `${a.actor} ${a.kind}`
  }
}
