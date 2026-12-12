import { Alert, Button, DescriptionList, Empty, IconButton, List, ListItem, LoadingState, Switch, TextLink } from 'minerva-design'
import { memo, useEffect, useRef, useState } from 'react'
import { Link, useLocation, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { AI, AIStream, ApiError, ManualJob, Pipelines as PipeApi, type Artifact, type Job, type LogLine, type Pipeline } from '../api'
import { useRepositoryAccess } from '../repoAccess'
import { Icon } from '../components/Icon'
import Markdown from '../components/Markdown'
import DependencyReports from '../components/DependencyReports'
import SASTReports from '../components/SASTReports'
import { PipelineStatusBadge } from '../components/StatusBadge'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import { useLang, useT } from '../i18n'
import { pipelineDisplayStatus, pipelineStatusPresentation } from '../pipelineStatus'
import PipelineGraph from '../components/PipelineGraph'
import RunProgress from '../components/RunProgress'
import { repositoryFilePage, repositoryPage } from '../repoPaths'
import runStyles from './Pipelines.module.css'

export function PipelineDetail() {
  const { owner = '', name = '', id = '' } = useParams<{ owner: string; name: string; id: string }>()
  return <PipelineRun key={`${owner}/${name}/${id}`} owner={owner} name={name} pid={Number(id)} />
}

function PipelineRun({ owner, name, pid }: { owner: string; name: string; pid: number }) {
  const t = useT()
  const [lang] = useLang()
  const { canWrite } = useRepositoryAccess()
  const navigate = useNavigate()
  const sequence = useRef(0)
  const [pipe, setPipe] = useState<Pipeline | null>(null)
  const [jobs, setJobs] = useState<Job[]>([])
  const [error, setError] = useState<string | null>(null)
  const [params] = useSearchParams()
  const location = useLocation()
  const requested = params.get('job')
  const requestedJob = jobs.find(job => String(job.id) === requested)
  const targetReady = Boolean(requestedJob)
  const detailsId = 'pipeline-job-' + pid
  useEffect(() => {
    if (!targetReady || location.hash !== '#' + detailsId) return
    const details = document.getElementById(detailsId)
    details?.focus({ preventScroll: true })
    details?.scrollIntoView({ block: 'start' })
  }, [detailsId, location.hash, location.key, targetReady])

  function chooseJob(jobID: number) {
    if (params.get('job') === String(jobID)) return
    const next = new URLSearchParams(params)
    next.set('job', String(jobID))
    navigate({ search: next.toString(), hash: '#' + detailsId }, { preventScrollReset: true })
  }

  async function refresh() {
    const request = ++sequence.current
    try {
      const r = await PipeApi.get(owner, name, pid)
      if (request !== sequence.current) return
      setError(null)
      setPipe(r.pipeline)
      setJobs(r.jobs)
      return Boolean(r.pipeline.finished_at)
    } catch (e) {
      if (request === sequence.current) setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }
  useEffect(() => {
    let active = true
    let timer: ReturnType<typeof setTimeout>
    async function poll() {
      const finished = await refresh()
      if (active && !finished) timer = setTimeout(poll, 3000)
    }
    void poll()
    return () => { active = false; clearTimeout(timer); sequence.current++ }
  }, [owner, name, pid])

  const [artifacts, setArtifacts] = useState<Artifact[]>([])
  const [busy, setBusy] = useState(false)
  const [aiEnabled, setAIEnabled] = useState(false)
  const [aiBusy, setAIBusy] = useState(false)
  const [diagnosis, setDiagnosis] = useState<string | null>(null)

  useEffect(() => {
    let current = true
    PipeApi.artifacts(owner, name, pid).then((items) => { if (current) setArtifacts(items ?? []) }).catch(() => {})
    return () => { current = false }
  }, [owner, name, pid, pipe?.status])

  useEffect(() => {
    let current = true
    AI.status().then((config) => { if (current) setAIEnabled(config.enabled) }).catch(() => {})
    return () => { current = false }
  }, [])

  async function diagnose() {
    setAIBusy(true)
    setDiagnosis('')
    let buf = ''
    try {
      await AIStream.diagnosePipeline(owner, name, pid,
        (chunk) => { buf += chunk; setDiagnosis(buf) },
        (_model, err) => { if (err) toast.error(err) },
      )
    } catch {
      try {
        const r = await AI.diagnosePipeline(owner, name, pid)
        setDiagnosis(r.diagnosis)
      } catch (e2) {
        toast.error(e2 instanceof ApiError ? e2.message : t('common.failed'))
        setDiagnosis(null)
      }
    } finally {
      setAIBusy(false)
    }
  }

  if (error && !pipe) return <Alert variant="subtle" color="danger" size="small">{error}
    <Button variant="ghost" size="small" onClick={refresh}>{t('common.refresh')}</Button></Alert>
  if (!pipe) return <LoadingState size="small" label={t('common.loading')} />

  async function doCancel() {
    setBusy(true)
    try { await PipeApi.cancel(owner, name, pid); await refresh() } catch (e) { toast.error(String(e)) } finally { setBusy(false) }
  }
  async function doRetry() {
    setBusy(true)
    try {
      const r = await PipeApi.retry(owner, name, pid)
      navigate(`/${owner}/${name}/pipelines/${r.new_pipeline_id}`)
    } catch (e) {
      toast.error(String(e))
      setBusy(false)
    }
  }
  const single = jobs.length === 1
  const selectedJob = requestedJob ?? (single ? jobs[0] : undefined)
  const runName = pipe.workflow.split('/').pop() || t('work.pipeline')
  const displayStatus = pipelineDisplayStatus(pipe.status, jobs)
  const summaryParams = new URLSearchParams(params)
  summaryParams.delete('job')
  const overviewLabel = lang === 'zh' ? '运行概览' : 'Run overview'
  const knownTrigger = ['push', 'manual', 'schedule', 'merge_queue'].includes(pipe.trigger)
  const running = ['pending', 'running', 'awaiting_approval'].includes(pipe.status)
  const base = repositoryPage(owner, name)
  const elapsed = duration(lang, pipe.created_at, pipe.finished_at, running)
  const ref = pipe.ref.replace(/^refs\/(heads|tags)\//, '')

  return (
    <div className={runStyles.run}>
      <header className={runStyles.header}>
        <nav className={runStyles.crumbs} aria-label={t('work.runs')}>
          <TextLink asChild className={runStyles.back}><Link to={base + '/pipelines'}>{t('work.runs')}</Link></TextLink>
          <Icon name="chevron" size={12} /><span>#{pipe.id}</span>
        </nav>
        <div className={runStyles.runNav} data-status={displayStatus}>
          <h2>{runName}</h2><PipelineStatusBadge status={displayStatus} showIcon />
          <div className={runStyles.actions}>
            {aiEnabled && pipe.status === 'failure' && <Button variant="outline" color="neutral" size="small" onClick={diagnose} disabled={aiBusy}>
              {aiBusy ? t('pipelines.diagnosing') : t('pipelines.diagnose')}
            </Button>}
            {canWrite && running && <Button variant="outline" color="neutral" size="small" onClick={doCancel} disabled={busy}>{t('common.cancel')}</Button>}
            {canWrite && !running && pipe.trigger !== 'merge_queue' && <Button variant="outline" color="neutral" size="small" onClick={doRetry}
              startIcon={<Icon name="refresh" size={14} />} disabled={busy}>{t('pipelines.retry')}</Button>}
          </div>
        </div>
        <div className={runStyles.context}>
          {pipe.trigger && <span><Icon name="pipeline" size={14} />{knownTrigger ? t('history.trigger.' + pipe.trigger) : pipe.trigger}</span>}
          <span><Icon name="branch" size={14} />{ref}</span>
          {pipe.commit_sha && <TextLink asChild><Link to={base + '/commits/' + encodeURIComponent(pipe.commit_sha)}>
            <Icon name="commit" size={15} /><code>{pipe.commit_sha.slice(0, 8)}</code>
          </Link></TextLink>}
          {pipe.workflow && <TextLink asChild><Link to={repositoryFilePage(owner, name, 'blob', pipe.workflow_sha || pipe.commit_sha, pipe.workflow)}>
            <Icon name="file" size={14} />{pipe.workflow}</Link></TextLink>}
          <span><Icon name="clock" size={14} /><RelativeTime date={pipe.created_at} /></span>
        </div>
      </header>

      {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}
      {diagnosis && (
        <section className={runStyles.inspector} aria-label={t('pipelines.diagnose')}>
          <div className={runStyles.titlebar}><h3>{t('pipelines.diagnose')}</h3>
            <Button variant="ghost" color="neutral" size="small" onClick={() => setDiagnosis(null)}>{t('common.dismiss')}</Button>
          </div>
          <Markdown>{diagnosis}</Markdown>
        </section>
      )}

      {requested !== null && !requestedJob && <Alert color="warning" size="small">{t('execution.missing')}</Alert>}
      <RunProgress pipeline={pipe} jobs={jobs} elapsed={elapsed} detailsId={!selectedJob ? detailsId : undefined} />
      {!selectedJob ? (jobs.length > 0
          ? <PipelineGraph jobs={jobs} onSelect={chooseJob} />
          : <Empty size="small" title={t('work.noJobs')} description={null} icon={<Icon name="pipeline" />} />
      ) : <div className={runStyles.detail} data-single={single || undefined}>
        {single ? <PipelineGraph jobs={jobs} selected={selectedJob.id} onSelect={chooseJob} /> : <nav className={runStyles.jobNavigation} aria-label={t('work.jobs')}>
          <TextLink asChild className={runStyles.overviewLink}><Link to={{ search: summaryParams.toString() }} preventScrollReset>
            <Icon name="pipeline" size={15} />{overviewLabel}
          </Link></TextLink>
          <h3>{t('work.jobs')} <span>{jobs.length}</span></h3>
          <div className={runStyles.jobLinks}>{jobs.map(job => {
            const linkParams = new URLSearchParams(params)
            linkParams.set('job', String(job.id))
            const { color, icon, labelKey } = pipelineStatusPresentation(job.status)
            return <TextLink asChild key={job.id}><Link to={{ search: linkParams.toString() }}
              aria-current={job.id === selectedJob.id ? 'page' : undefined} preventScrollReset>
              <span data-tone={color} title={t(labelKey)}><Icon name={icon} size={15} /></span>
              <span>{job.name}</span>
            </Link></TextLink>
          })}</div>
        </nav>}
        <section id={detailsId} className={runStyles.jobInspector} tabIndex={-1} aria-label={t('execution.details')}>
          <header className={runStyles.jobHead} data-status={selectedJob.status}>
            <h3>{selectedJob.name}</h3><span className={runStyles.jobId}>#{selectedJob.id}</span>
            {!single && <PipelineStatusBadge status={selectedJob.status} />}
          </header>
          {canWrite && selectedJob.status === 'manual_pending' && <ManualTriggerPanel owner={owner} name={name}
            pipelineID={pipe.id} jobID={selectedJob.id} jobName={selectedJob.name} onTriggered={refresh} />}
          <JobFacts job={selectedJob} jobs={jobs} onSelect={chooseJob} />
          <JobLog key={selectedJob.id} owner={owner} name={name} jobID={selectedJob.id} />
        </section>
      </div>}

      <DependencyReports owner={owner} name={name} pipelineID={pid} status={pipe.status} />
      <SASTReports key={pid} owner={owner} name={name} pipelineID={pid} status={pipe.status} />

      {artifacts.length > 0 && (
        <section className={runStyles.inspector}>
          <h3>{t('work.artifacts')}</h3>
          <List bordered dividers={false} aria-label={t('work.artifacts')}>
            {artifacts.map(artifact => <ListItem key={artifact.id} icon={<Icon name="packages" size={17} />}
              primary={<TextLink href={artifact.url}>{artifact.name}</TextLink>}
              secondary={jobs.find(job => job.id === artifact.job_id)?.name} actions={formatBytes(artifact.size)} />)}
          </List>
        </section>
      )}
    </div>
  )
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}

const logClock = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' })

const LogRow = memo(function LogRow({ line }: { line: LogLine }) {
  const time = Date.parse(line.timestamp)
  return <span className={runStyles.logLine} data-stream={line.stream}>
    <span aria-hidden="true" className={runStyles.lineNumber}>{line.seq + 1}</span>
    <time className={runStyles.lineTime} dateTime={line.timestamp} title={line.timestamp}>
      {Number.isFinite(time) ? logClock.format(time) : ''}
    </time>
    <span className={runStyles.lineText}>{line.line}</span>
  </span>
})

function JobLog({ owner, name, jobID }: { owner: string; name: string; jobID: number }) {
  const t = useT()
  const [connection, setConnection] = useState<'open' | 'closed' | 'error'>('open')
  const [attempt, setAttempt] = useState(0)
  const [lines, setLines] = useState<LogLine[]>([])
  const ref = useRef<HTMLDivElement | null>(null)
  const [autoScroll, setAutoScroll] = useState(true)

  useEffect(() => {
    setLines([])
    setConnection('open')
    const es = new EventSource(PipeApi.jobLogStreamURL(owner, name, jobID), { withCredentials: true })
    es.onmessage = (ev) => {
      try {
        const data = JSON.parse(ev.data) as LogLine
        setLines((cur) => [...cur, data])
      } catch {}
    }
    es.addEventListener('end', () => {
      setConnection('closed')
      es.close()
    })
    es.onerror = () => {
      setConnection('error')
      es.close()
    }
    return () => es.close()
  }, [owner, name, jobID, attempt])

  useEffect(() => {
    if (autoScroll && ref.current) {
      ref.current.scrollTop = ref.current.scrollHeight
    }
  }, [lines, autoScroll])

  async function copyLog() {
    try {
      await navigator.clipboard.writeText(lines.map(line => line.line).join('\n'))
      toast.success(t('common.copied'))
    } catch {
      toast.error(t('work.copyFailed'))
    }
  }

  return (
    <section className={runStyles.terminal} aria-label={t('work.log')}>
      <header className={runStyles.terminalBar}>
        <div className={runStyles.logTitle}><h4><Icon name="terminal" size={16} />{t('work.log')}</h4>
          <span className={runStyles.logCount}>{t('work.logLines', { count: lines.length })}</span>
        </div>
        <div className={runStyles.logActions}>
          <Switch checked={autoScroll} onChange={setAutoScroll} size="small" label={t('work.followLogs')} />
          <IconButton variant="ghost" color="neutral" size="small" label={t('common.copy')}
            icon={<Icon name="copy" size={15} />} disabled={!lines.length} onClick={copyLog} />
        </div>
      </header>
      {connection === 'error' && <Alert variant="subtle" color="warning" size="small">{t('work.logLost')}
        <Button size="small" variant="ghost" onClick={() => setAttempt(v => v + 1)}>{t('common.refresh')}</Button></Alert>}
      <div ref={ref} className={runStyles.console} tabIndex={0} aria-label={t('work.log')}>
        <pre>{lines.map(line => <LogRow key={line.seq} line={line} />)}</pre>
        {lines.length === 0 && connection !== 'error' && <p>{t(connection === 'closed' ? 'work.noLogs' : 'work.waitingLogs')}</p>}
      </div>
    </section>
  )
}

function duration(lang: string, start: string | undefined, end: string | undefined, active: boolean) {
  if (!start || (!end && !active)) return ''
  const seconds = Math.floor(((end ? Date.parse(end) : Date.now()) - Date.parse(start)) / 1000)
  if (!Number.isFinite(seconds) || seconds < 0) return ''
  const unit = (amount: number, unit: 'second' | 'minute' | 'hour') => new Intl.NumberFormat(lang, {
    style: 'unit', unit, unitDisplay: 'narrow',
  }).format(amount)
  if (seconds < 60) return unit(seconds, 'second')
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return [unit(minutes, 'minute'), unit(seconds % 60, 'second')].join(' ')
  return [unit(Math.floor(minutes / 60), 'hour'), unit(minutes % 60, 'minute')].join(' ')
}

function JobFacts({ job, jobs, onSelect }: { job: Job; jobs: Job[]; onSelect: (id: number) => void }) {
  const t = useT()
  const [lang] = useLang()
  const parents = jobs.filter(item => job.dependency_ids?.includes(item.id))
  const children = jobs.filter(item => item.dependency_ids?.includes(job.id))
  const timestamp = (value?: string) => value && <time dateTime={value}>{new Date(value).toLocaleString()}</time>
  const elapsed = duration(lang, job.started_at, job.finished_at, job.status === 'running')
  const runner = job.runner
  const pending = !job.claimed_at && !job.started_at && !job.finished_at
  const facts = [
    { key: 'runner', label: t('execution.runner'), value: runner ? <><strong>{runner.name}</strong> · {runner.executor}</> : t(pending ? 'execution.unassigned' : 'execution.unrecorded') },
    { key: 'labels', label: t('execution.labels'), value: job.runs_on?.length ? <code>{job.runs_on.join(', ')}</code> : null },
    { key: 'matrix', label: t('execution.matrix'), value: job.matrix_key && <code>{job.matrix_key}</code> },
    { key: 'image', label: t('execution.image'), value: job.image && <code>{job.image}</code> },
    { key: 'claimed', label: t('execution.claimed'), value: timestamp(job.claimed_at) },
    { key: 'started', label: t('execution.started'), value: timestamp(job.started_at) },
    { key: 'finished', label: t('execution.finished'), value: timestamp(job.finished_at) },
    { key: 'duration', label: t('execution.duration'), value: elapsed },
    { key: 'exit', label: t('execution.exitCode'), value: job.finished_at && ['failure', 'success'].includes(job.status) ? String(job.exit_code) : null },
  ]
  return <aside className={runStyles.facts} aria-label={t('execution.context')}>
    <DescriptionList items={facts.filter(item => item.value)} />
    {[{ key: 'execution.upstream', related: parents }, { key: 'execution.downstream', related: children }].map(({ key, related }) =>
      related.length > 0 && <div key={key} role="group" aria-label={t(key)} className={runStyles.relationships}>
        <span>{t(key)}</span><div>{related.map(item => <Button variant="outline" color="neutral" size="small" key={item.id}
          onClick={() => onSelect(item.id)}>{item.name}</Button>)}</div>
      </div>)}
  </aside>
}

function ManualTriggerPanel({
  owner, name, pipelineID, jobID, jobName, onTriggered,
}: {
  owner: string
  name: string
  pipelineID: number
  jobID: number
  jobName: string
  onTriggered: () => Promise<unknown>
}) {
  const t = useT()
  const [busy, setBusy] = useState(false)
  async function trigger() {
    setBusy(true)
    try {
      await ManualJob.trigger(owner, name, pipelineID, jobID)
      await onTriggered()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Alert color="warning" variant="subtle" title={t('work.manualGate')}
      action={<Button variant="solid" size="small" onClick={trigger} disabled={busy}>
        {busy ? t('pipelines.dispatching') : t('work.triggerJob')}
      </Button>}>
      {jobName} · {t('work.manualHint')}
    </Alert>
  )
}
