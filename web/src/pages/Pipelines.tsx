import { Button, Card, Checkbox, Select, SelectItem } from 'minerva-design'
import { useEffect, useRef, useState } from 'react'
import { Link, useParams } from 'react-router-dom'
import { AI, AIStream, ApiError, Dispatch, ManualJob, Pipelines as PipeApi, RepoCI, Repos as RepoApi, type Artifact, type Job, type LogLine, type Pipeline } from '../api'
import Markdown from '../components/Markdown'
import DependencyReports from '../components/DependencyReports'
import SASTReports from '../components/SASTReports'
import StatusBadge from '../components/StatusBadge'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import { useT } from '../i18n'
import viewStyles from './Pipelines.module.css'

export default function PipelineList() {
  const t = useT()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [pipes, setPipes] = useState<Pipeline[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      setPipes(await PipeApi.list(owner, name))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  useEffect(() => {
    refresh()
    const t = setInterval(refresh, 4000)
    return () => clearInterval(t)
  }, [owner, name])

  return (
    <div className={viewStyles['pipeline-list-section']}>
      <header className={viewStyles['pipeline-list-split']}>
        <div>
          <h2 className={viewStyles['pipeline-list-subheading']}>{t('pipelines.title')}</h2>
          <p className={viewStyles['pipeline-list-description']}>{t('pipelines.help')}</p>
        </div>
        <DispatchButton owner={owner} name={name} onTriggered={refresh} />
      </header>
      {error && <div className="validation-message">{error}</div>}
      <Card padding="none" className="rows">
        {pipes === null ? (
          <div className={viewStyles['pipeline-list-detail']}>{t('common.loading')}</div>
        ) : pipes.length === 0 ? (
          <div className={viewStyles['pipeline-list-section-centered']}>
            <div className="supporting-copy">{t('pipelines.empty')}</div>
            <ScaffoldButton owner={owner} name={name} />
          </div>
        ) : (
          pipes.map((p) => (
            <Link key={p.id} to={`/${owner}/${name}/pipelines/${p.id}`} className={`row-hover ${viewStyles['pipeline-list-link']}`}>
              <div className="inline-controls-spaced">
                <StatusBadge status={p.status} />
                <span className={viewStyles['pipeline-list-identifier']}>{p.commit_sha.slice(0, 7)}</span>
                <span className="supporting-copy">on</span>
                <span className={viewStyles['pipeline-list-identifier-small']}>{p.ref}</span>
              </div>
              <div className={viewStyles['pipeline-list-detail-compact']}>
                #{p.id} · {p.trigger} · <RelativeTime date={p.created_at} />
                {p.finished_at && <> · finished <RelativeTime date={p.finished_at} /></>}
              </div>
            </Link>
          ))
        )}
      </Card>
    </div>
  )
}

export function PipelineDetail() {
  const { owner = '', name = '', id = '' } = useParams<{ owner: string; name: string; id: string }>()
  const pid = parseInt(id, 10)
  const [pipe, setPipe] = useState<Pipeline | null>(null)
  const [jobs, setJobs] = useState<Job[]>([])
  const [error, setError] = useState<string | null>(null)
  const [activeJob, setActiveJob] = useState<number | null>(null)

  async function refresh() {
    try {
      const r = await PipeApi.get(owner, name, pid)
      setPipe(r.pipeline)
      setJobs(r.jobs)
      if (activeJob === null && r.jobs.length > 0) setActiveJob(r.jobs[0].id)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  useEffect(() => {
    refresh()
    const t = setInterval(refresh, 3000)
    return () => clearInterval(t)
  }, [owner, name, pid])

  const [artifacts, setArtifacts] = useState<Artifact[]>([])
  const [busy, setBusy] = useState(false)
  const [aiEnabled, setAIEnabled] = useState(false)
  const [aiBusy, setAIBusy] = useState(false)
  const [diagnosis, setDiagnosis] = useState<string | null>(null)

  useEffect(() => {
    PipeApi.artifacts(owner, name, pid).then((a) => setArtifacts(a ?? [])).catch(() => setArtifacts([]))
    AI.status().then((s) => setAIEnabled(s.enabled)).catch(() => {})
  }, [owner, name, pid, pipe?.status])

  async function diagnose() {
    setAIBusy(true)
    setDiagnosis('') // start streaming view
    let buf = ''
    try {
      await AIStream.diagnosePipeline(owner, name, pid,
        (chunk) => { buf += chunk; setDiagnosis(buf) },
        (_model, err) => { if (err) toast.error(err) },
      )
    } catch (e) {
      // fall back to non-stream
      try {
        const r = await AI.diagnosePipeline(owner, name, pid)
        setDiagnosis(r.diagnosis)
      } catch (e2) {
        toast.error(e2 instanceof ApiError ? e2.message : 'AI failed')
        setDiagnosis(null)
      }
    } finally {
      setAIBusy(false)
    }
  }

  if (error) return <div className="validation-message">{error}</div>
  if (!pipe) return <div className="quiet-copy">Loading…</div>

  async function doCancel() {
    setBusy(true)
    try { await PipeApi.cancel(owner, name, pid); await refresh() } catch (e) { toast.error(String(e)) } finally { setBusy(false) }
  }
  async function doRetry() {
    setBusy(true)
    try {
      const r = await PipeApi.retry(owner, name, pid)
      window.location.assign(`/${owner}/${name}/pipelines/${r.new_pipeline_id}`)
    } catch (e) {
      toast.error(String(e))
      setBusy(false)
    }
  }
  const running = pipe.status === 'pending' || pipe.status === 'running'

  return (
    <div className={viewStyles['pipeline-detail-section']}>
      <header className={viewStyles['pipeline-detail-split']}>
        <div className={viewStyles['pipeline-detail-section-2']}>
          <div className={viewStyles['pipeline-detail-row']}>
            <h2 className={viewStyles['pipeline-detail-subheading']}>Pipeline #{pipe.id}</h2>
            <StatusBadge status={pipe.status} />
          </div>
          <div className={viewStyles['pipeline-detail-detail']}>
            {pipe.commit_sha.slice(0, 7)} · {pipe.ref} · {pipe.workflow}
          </div>
        </div>
        <div className={viewStyles['pipeline-detail-row-spaced']}>
          {aiEnabled && pipe.status === 'failure' && (
            <Button variant="outline" color="neutral" size="small" onClick={diagnose}  disabled={aiBusy}>
              {aiBusy ? 'Diagnosing…' : '✨ AI diagnose'}
            </Button>
          )}
          {running && <Button variant="outline" color="neutral" size="small" onClick={doCancel}  disabled={busy}>Cancel</Button>}
          {!running && pipe.trigger !== 'merge_queue' && <Button variant="outline" color="neutral" size="small" onClick={doRetry}  disabled={busy}>Re-run</Button>}
        </div>
      </header>

      {diagnosis && (
        <Card padding="none" className={viewStyles['pipeline-detail-content']}>
          <div className={viewStyles['pipeline-detail-toolbar']}>
            <span>🤖 AI diagnosis</span>
            <Button variant="ghost" color="neutral" size="small" className={viewStyles['pipeline-detail-action']} onClick={() => setDiagnosis(null)}>dismiss</Button>
          </div>
          <Markdown>{diagnosis}</Markdown>
        </Card>
      )}

      <div className={viewStyles['pipeline-detail-grid']}>
        <Card padding="none" className="rows">
          {jobs.map((j) => (
            <Button variant="ghost" color="neutral" size="small"
              key={j.id}
              onClick={() => setActiveJob(j.id)}
              className={
                `row-hover ${viewStyles['pipeline-detail-action-wide']} ` +
                (activeJob === j.id ? viewStyles['pipeline-detail-selected'] : '')
              }
            >
              <div className="inline-controls">
                <StatusBadge status={j.status} />
                <span className={viewStyles['pipeline-detail-caption']}>{j.name}</span>
              </div>
              <div className={viewStyles['pipeline-detail-detail-muted']}>{j.image}</div>
            </Button>
          ))}
        </Card>
        <div className={viewStyles['pipeline-detail-section-3']}>
          {activeJob !== null && (() => {
            const j = jobs.find((x) => x.id === activeJob)
            if (j && j.status === 'manual_pending') {
              return (
                <ManualTriggerPanel
                  owner={owner}
                  name={name}
                  pipelineID={pipe.id}
                  jobID={j.id}
                  jobName={j.name}
                  onTriggered={refresh}
                />
              )
            }
            return null
          })()}
          {activeJob !== null ? (
            <JobLog owner={owner} name={name} jobID={activeJob} />
          ) : (
            <div className="quiet-copy">Select a job to view logs.</div>
          )}
        </div>
      </div>

      <DependencyReports owner={owner} name={name} pipelineID={pid} status={pipe.status} />
      <SASTReports key={pid} owner={owner} name={name} pipelineID={pid} status={pipe.status} />

      {artifacts.length > 0 && (
        <section className={viewStyles['pipeline-detail-section-2']}>
          <h3 className={viewStyles['pipeline-detail-group-heading']}>Artifacts</h3>
          <Card padding="none" className="rows">
            {artifacts.map((a) => (
              <div key={a.id} className={viewStyles['pipeline-detail-toolbar-small']}>
                <a href={a.url} className={viewStyles['pipeline-detail-link']}>{a.name}</a>
                <span className={viewStyles['pipeline-detail-detail']}>{formatBytes(a.size)}</span>
              </div>
            ))}
          </Card>
        </section>
      )}
    </div>
  )
}

function ScaffoldButton({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const [busy, setBusy] = useState(false)
  async function go() {
    setBusy(true)
    try {
      const r = await RepoCI.scaffold(owner, name)
      toast.success(t('pipelines.scaffold.done', { branch: r.branch }))
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
    finally { setBusy(false) }
  }
  return (
    <Button variant="solid" size="small" onClick={go} disabled={busy} className={viewStyles['scaffold-button-action']}>
      {busy ? t('pipelines.scaffold.scaffolding') : t('pipelines.scaffold')}
    </Button>
  )
}

function DispatchButton({ owner, name, onTriggered }: { owner: string; name: string; onTriggered: () => void }) {
  const [open, setOpen] = useState(false)
  const [branches, setBranches] = useState<string[]>([])
  const [branch, setBranch] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    if (!open) return
    RepoApi.branches(owner, name).then((bs) => {
      setBranches(bs.map((b) => b.name))
      if (bs.length > 0) setBranch(bs[0].name)
    })
  }, [open, owner, name])
  async function trigger() {
    setBusy(true)
    try {
      await Dispatch.trigger(owner, name, branch)
      setOpen(false)
      onTriggered()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally {
      setBusy(false)
    }
  }
  if (!open) return <Button variant="outline" color="neutral" size="small" onClick={() => setOpen(true)} >Run workflow</Button>
  return (
    <div className={viewStyles['dispatch-button-row']}>
      <Select size="small" value={branch} onChange={(value) => setBranch(value)} className={viewStyles['dispatch-button-choice']}>
        {branches.map((b) => <SelectItem key={b} value={b}>{b}</SelectItem>)}
      </Select>
      <Button variant="solid" size="small" onClick={trigger} className={viewStyles['pipeline-detail-action']} disabled={busy || !branch}>{busy ? 'Triggering…' : 'Run'}</Button>
      <Button variant="ghost" color="neutral" size="small" onClick={() => setOpen(false)} className={viewStyles['pipeline-detail-action']}>Cancel</Button>
    </div>
  )
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}

function JobLog({ owner, name, jobID }: { owner: string; name: string; jobID: number }) {
  const [lines, setLines] = useState<LogLine[]>([])
  const ref = useRef<HTMLDivElement | null>(null)
  const sourceRef = useRef<EventSource | null>(null)
  const [autoScroll, setAutoScroll] = useState(true)

  useEffect(() => {
    setLines([])
    if (sourceRef.current) sourceRef.current.close()
    const url = `/api/repos/${owner}/${name}/jobs/${jobID}/logs/stream`
    const es = new EventSource(url, { withCredentials: true })
    sourceRef.current = es
    es.onmessage = (ev) => {
      try {
        const data = JSON.parse(ev.data) as LogLine
        setLines((cur) => [...cur, data])
      } catch {}
    }
    es.addEventListener('end', () => {
      es.close()
    })
    es.onerror = () => {
      es.close()
    }
    return () => es.close()
  }, [owner, name, jobID])

  useEffect(() => {
    if (autoScroll && ref.current) {
      ref.current.scrollTop = ref.current.scrollHeight
    }
  }, [lines, autoScroll])

  return (
    <Card padding="none" className={viewStyles['job-log-viewport']}>
      <div className={viewStyles['job-log-toolbar']}>
        <span>{lines.length} log line{lines.length === 1 ? '' : 's'}</span>
        <div className="inline-controls"><Checkbox checked={autoScroll} onChange={(checked) => setAutoScroll(checked)}>Auto-scroll</Checkbox></div>
      </div>
      <div ref={ref} className={viewStyles['job-log-viewport-2']}>
        <pre className={viewStyles['job-log-code']}>
          {lines.map((l, i) => (
            <div key={i} className={l.stream === 'stderr' ? viewStyles['job-log-error'] : l.stream === 'system' ? viewStyles['job-log-variant'] : viewStyles['job-log-variant-2']}>
              {l.line}
            </div>
          ))}
          {lines.length === 0 && <div className="secondary-copy">Waiting for logs…</div>}
        </pre>
      </div>
    </Card>
  )
}

// ManualTriggerPanel surfaces a job stuck in `manual_pending` (`when: manual`
// in the workflow YAML). The action is a single button — clicking it flips
// the job back to pending and the engine resumes the pipeline.
function ManualTriggerPanel({
  owner, name, pipelineID, jobID, jobName, onTriggered,
}: {
  owner: string
  name: string
  pipelineID: number
  jobID: number
  jobName: string
  onTriggered: () => Promise<void> | void
}) {
  const [busy, setBusy] = useState(false)
  async function trigger() {
    setBusy(true)
    try {
      await ManualJob.trigger(owner, name, pipelineID, jobID)
      await onTriggered()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'trigger failed')
    } finally {
      setBusy(false)
    }
  }
  return (
    <Card padding="none" className={viewStyles['manual-trigger-panel-toolbar']}>
      <div>
        <div className={viewStyles['pipeline-detail-caption']}>
          <strong className={viewStyles['manual-trigger-panel-emphasis']}>Manual gate</strong>{' '}
          — <span className={viewStyles['manual-trigger-panel-identifier']}>{jobName}</span> is waiting for you.
        </div>
        <div className={viewStyles['pipeline-list-detail-compact']}>
          Workflow says <code>when: manual</code>. Click trigger to release.
        </div>
      </div>
      <Button variant="solid" size="small" onClick={trigger} disabled={busy} className={viewStyles['scaffold-button-action']}>
        {busy ? 'Triggering…' : '▶︎ Trigger job'}
      </Button>
    </Card>
  )
}
