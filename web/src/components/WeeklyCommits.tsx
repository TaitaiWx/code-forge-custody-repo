import { Alert, Button, Card, IconButton, SegmentedControl } from 'minerva-design'
import { BarChart } from 'minerva-design/charts'
import { useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { ApiError, RepoInsightsAPI, type CommitWeek, type RepoInsights } from '../api'
import { useLang, useT } from '../i18n'
import { repositoryPage } from '../repoPaths'
import { Icon } from './Icon'
import styles from './WeeklyCommits.module.css'

type Props = { owner: string; name: string; insights: RepoInsights }

function dates(week: CommitWeek) {
  return week.week_start === week.week_end ? week.week_start : `${week.week_start} – ${week.week_end}`
}

function commitTime(timestamp: string) {
  return timestamp.slice(5, 16).replace('T', ' ')
}

function WeekPreview({ week }: { week: CommitWeek }) {
  const t = useT()
  return <div className={styles.preview}>
    <div className={styles.caption}>{dates(week)} · UTC</div>
    <strong>{t('insights.count', { n: week.count })}</strong>
    {week.recent.map(c => <div key={c.hash} className={styles.previewRow}>
      <span className={styles.caption}>{commitTime(c.timestamp)} · {c.author}</span>
      <span>{c.subject || c.hash.slice(0, 8)}</span>
    </div>)}
    {week.count > week.recent.length && <span className={styles.caption}>
      {t('insights.more', { n: week.count - week.recent.length })}
    </span>}
  </div>
}

export default function WeeklyCommits({ owner, name, insights }: Props) {
  const t = useT()
  const [lang] = useLang()
  const [range, setRange] = useState('52')
  const weeks = insights.commits_per_week.slice(-Number(range))
  const [selection, setSelection] = useState('')
  const current = weeks.find(w => w.week_start === selection) ?? weeks.filter(w => w.count > 0).at(-1) ?? weeks.at(-1)
  const index = current ? weeks.indexOf(current) : -1
  const total = weeks.reduce((sum, w) => sum + w.count, 0)
  const peak = Math.max(0, ...weeks.map(w => w.count))
  const select = (i: number) => {
    if (weeks[i]) setSelection(weeks[i].week_start)
  }

  return <Card padding="none" className={styles.activity}>
    <div className={styles.header}>
      <div>
        <h2>{t('insights.commitsPerWeek')}</h2>
        <div className={styles.summary}>
          <strong>{t('insights.count', { n: total })}</strong>
          <span>{t('insights.active', { n: weeks.filter(w => w.count).length })}</span>
          <span>{t('insights.peak', { n: peak })}</span>
        </div>
      </div>
      <SegmentedControl size="small" aria-label={t('insights.range')} value={range}
        onChange={value => { setRange(value); setSelection('') }}
        options={['12', '26', '52'].map(value => ({ value, label: t('insights.weeks', { n: value }) }))} />
    </div>
    {current && total ? <>
      <BarChart
        className={styles.chart} height={206} renderer="canvas2d" ariaLabel={t('insights.commitsPerWeek')} locale={lang}
        series={[{
          name: t('insights.commits'), color: 'var(--primary-color)', barWidth: 0.74,
          data: weeks.map((w, i) => ({ y: w.count, opacity: i === index ? 1 : 0.64 })),
        }]}
        xAxis={{ type: 'category', categories: weeks.map(w => w.week_start.slice(5).replace('-', '/')) }}
        yAxis={{ min: 0, max: 4 * Math.max(1, Math.ceil(peak / 4)), tickCount: 4, format: v => Number.isInteger(v) ? String(v) : '' }}
        annotations={[{ type: 'rect', x0: index - 0.5, x1: index + 0.5, color: 'var(--primary-color)', opacity: 0.12 }]}
        legend={false} crosshair interaction={{ zoom: false, pan: false, keyboard: true }}
        tooltip={{ mode: 'axis' }}
        renderTooltip={({ x }) => weeks[x] ? <WeekPreview week={weeks[x]} /> : null}
        onPointClick={({ x }) => select(x)} onPlotClick={({ x }) => select(Math.round(x))}
      />
      <div className={styles.detailHeader}>
        <IconButton label={t('insights.prev')} size="small" disabled={index === 0} onClick={() => select(index - 1)}
          icon={<Icon name="chevron" className={styles.previous} size={15} />} />
        <strong>{dates(current)}</strong>
        <IconButton label={t('insights.next')} size="small" disabled={index === weeks.length - 1}
          onClick={() => select(index + 1)} icon={<Icon name="chevron" size={15} />} />
        <span className={styles.caption}>{t('insights.count', { n: current.count })} · UTC</span>
        <span className={styles.hint}>{t('insights.selectWeek')}</span>
      </div>
      <WeekDetails key={current.week_start} week={current} owner={owner} name={name} head={insights.head} />
    </> : <div className="quiet-caption">{t('insights.noCommits')}</div>}
  </Card>
}

function WeekDetails({ week, owner, name, head }: Pick<Props, 'owner' | 'name'> & { week: CommitWeek; head: string }) {
  const t = useT()
  const [commits, setCommits] = useState(week.recent)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')
  const pending = useRef<AbortController | null>(null)
  useEffect(() => () => pending.current?.abort(), [])

  async function loadMore() {
    if (pending.current) return
    const controller = new AbortController()
    pending.current = controller
    setLoading(true)
    setError('')
    try {
      const next = await RepoInsightsAPI.week(owner, name, head, week.week_start, commits.length, controller.signal)
      setCommits(rows => [...rows, ...next.recent])
    } catch (e) {
      if (!controller.signal.aborted) setError(t(e instanceof ApiError && e.status === 409 ? 'insights.changed' : 'common.failed'))
    } finally {
      pending.current = null
      setLoading(false)
    }
  }

  return <div className={styles.commits} aria-live="polite">
    {commits.length === 0 && <span className="quiet-caption">{t('insights.noCommits')}</span>}
    {commits.map(c => (
      <Link key={c.hash} to={repositoryPage(owner, name) + '/commits/' + c.hash} className={styles.commit}>
        <time dateTime={c.timestamp}>{commitTime(c.timestamp)}</time>
        <span className={styles.subject}>{c.subject || c.hash.slice(0, 8)}</span>
        <span className={styles.author}>{c.author}</span>
        <code>{c.hash.slice(0, 8)}</code>
      </Link>
    ))}
    {error && <Alert color="warning">{error}</Alert>}
    {commits.length < week.count && <Button size="small" variant="ghost" onClick={loadMore} disabled={loading}>
      {loading ? t('common.loading') : t('insights.loadMore', { n: week.count - commits.length })}
    </Button>}
  </div>
}
