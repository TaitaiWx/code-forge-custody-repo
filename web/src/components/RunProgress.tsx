import { ProgressIndicator, Steps, TextLink } from 'minerva-design'
import type { CSSProperties } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import type { Job, Pipeline } from '../api'
import { useLang, useT } from '../i18n'
import { pipelineDisplayStatus, pipelineStatusPresentation } from '../pipelineStatus'
import { Icon } from './Icon'
import RunLightPath from './RunLightPath'
import styles from './RunProgress.module.css'

const finishedStates = new Set(['success', 'failure', 'canceled', 'skipped'])
const queueStates = new Set(['queued-external', 'queued-local', 'queued-shell'])

export default function RunProgress({ pipeline, jobs, detailsId, elapsed }: {
  pipeline: Pipeline
  jobs: Job[]
  detailsId?: string
  elapsed: string
}) {
  const t = useT()
  const [lang] = useLang()
  const [params] = useSearchParams()
  const status = pipelineDisplayStatus(pipeline.status, jobs)
  const finished = jobs.filter(job => finishedStates.has(job.status)).length
  const firstClaim = jobs.flatMap(job => job.claimed_at ? [job.claimed_at] : []).sort()[0]
  const firstStart = jobs.flatMap(job => job.started_at ? [job.started_at] : []).sort()[0]
  const focusJob = jobs.find(job => job.status === status) ?? jobs.find(job => !finishedStates.has(job.status)) ?? jobs[0]
  const logParams = new URLSearchParams(params)
  if (focusJob) logParams.set('job', String(focusJob.id))
  const { color, icon, labelKey } = pipelineStatusPresentation(status)
  const terminal = finishedStates.has(pipeline.status)
  const ran = Boolean(firstStart) || jobs.some(job => job.status === 'running' || job.status === 'success')
  const dispatched = Boolean(firstClaim) || ran
  const stage = terminal ? 'result' : ran ? 'execution' : jobs.length ? 'scheduling' : 'created'
  const clock = new Intl.DateTimeFormat(lang === 'zh' ? 'zh-CN' : 'en', { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })

  function timestamp(value: string | undefined, label?: string) {
    if (!value || !Number.isFinite(Date.parse(value))) return null
    const date = new Date(value)
    return <time dateTime={value} aria-label={label ? t(label) + ' · ' + clock.format(date) : undefined}
      title={date.toLocaleString()}>{clock.format(date)}</time>
  }

  const phases = [
    { value: 'created', detail: timestamp(pipeline.created_at) },
    { value: 'scheduling', missed: terminal && !dispatched, detail: timestamp(firstClaim, 'execution.claimed') ??
      t(dispatched ? 'progress.dispatched' : stage === 'scheduling' ? labelKey : 'progress.notClaimed') },
    { value: 'execution', missed: terminal && !ran, detail: timestamp(firstStart, 'execution.started') ??
      t(ran ? 'progress.executed' : terminal ? 'progress.didNotRun' : 'progress.notStarted') },
    { value: 'result', detail: timestamp(pipeline.finished_at, 'execution.finished') ?? t(terminal ? labelKey : 'progress.noResult') },
  ]
  const stageIndex = phases.findIndex(phase => phase.value === stage)
  const reached = phases.map((phase, i) => i <= stageIndex && !phase.missed)

  function description() {
    if (!focusJob) return t('work.noJobs')
    const job = focusJob.name
    if (queueStates.has(status)) {
      const labels = focusJob.runs_on?.join(', ')
      return labels ? t('summary.queueLabels', { job, labels }) : t('summary.queue', { job })
    }
    if (status === 'running') return focusJob.runner
      ? t('summary.onRunner', { job, runner: focusJob.runner.name }) : t('summary.running', { job })
    if (status === 'failure') return focusJob.status === 'failure' && focusJob.exit_code !== 0
      ? t('summary.exit', { job, code: focusJob.exit_code }) : t('summary.failure', { job })
    if (status === 'success') return t('summary.success', { count: jobs.filter(item => item.status === 'success').length })
    if (status === 'canceled') return t(firstStart || firstClaim ? 'summary.canceled' : 'summary.canceledEarly')
    if (status === 'manual_pending') return t('summary.manual', { job })
    if (status === 'awaiting_approval') return t('summary.approval', { job })
    return t('summary.pending', { job })
  }

  return <aside className={styles.progress} aria-label={t('progress.title')} data-tone={color}
    data-motion={terminal ? 'still' : 'live'} style={{ '--source-x': (12.5 + stageIndex * 25) + '%' } as CSSProperties}>
    <header className={styles.heading}>
      <h3>{t('progress.title')}</h3>
      <div className={styles.metrics}>
        {elapsed && <span><Icon name="clock" size={14} />{t('progress.elapsed', { value: elapsed })}</span>}
        {jobs.length > 0 && <span>
          <ProgressIndicator decorative variant="circle" size="small" color="current" value={finished} max={jobs.length} />
          {t('progress.finishedJobs', { done: finished, total: jobs.length })}
        </span>}
      </div>
    </header>
    <div className={styles.plot}>
      <RunLightPath stageIndex={stageIndex} reached={reached} live={!terminal} tone={color} />
      <Steps readOnly value={stage} aria-label={t('progress.phases')} className={styles.steps}
        items={phases.map(({ value, detail, missed }) => ({
          value,
          label: <>
            {value === stage && <span className={styles.currentGlyph} aria-hidden="true"><Icon name={icon} size={14} /></span>}
            <span className={styles.caption} data-missed={missed || undefined}>
              <strong>{t('progress.' + value)}</strong><span className={styles.detail}>{detail}</span>
            </span>
          </>,
        }))} />
    </div>
    <footer className={styles.footer}>
      <p>{description()}</p>
      {focusJob && detailsId && <TextLink asChild className={styles.logLink}><Link to={{ search: logParams.toString(), hash: '#' + detailsId }} preventScrollReset>
        {t('summary.viewLog')}<Icon name="arrow" size={13} />
      </Link></TextLink>}
    </footer>
  </aside>
}
