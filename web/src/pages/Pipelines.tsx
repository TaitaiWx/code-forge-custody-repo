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
    <div className="space-y-6">
      <header className="flex items-baseline justify-between flex-wrap gap-3">
        <div>
          <h2 className="text-lg font-semibold">{t('pipelines.title')}</h2>
          <p className="text-sm text-fg-muted mt-1">{t('pipelines.help')}</p>
        </div>
        <DispatchButton owner={owner} name={name} onTriggered={refresh} />
      </header>
      {error && <div className="text-sm text-red-400">{error}</div>}
      <div className="panel rows">
        {pipes === null ? (
          <div className="p-4 text-sm text-fg-subtle">{t('common.loading')}</div>
        ) : pipes.length === 0 ? (
          <div className="p-8 text-center space-y-3">
            <div className="text-sm text-fg-muted">{t('pipelines.empty')}</div>
            <ScaffoldButton owner={owner} name={name} />
          </div>
        ) : (
          pipes.map((p) => (
            <Link key={p.id} to={`/${owner}/${name}/pipelines/${p.id}`} className="block p-4 row-hover">
              <div className="flex items-center gap-3">
                <StatusBadge status={p.status} />
                <span className="font-mono text-sm text-fg">{p.commit_sha.slice(0, 7)}</span>
                <span className="text-sm text-fg-muted">on</span>
                <span className="font-mono text-sm text-accent">{p.ref}</span>
              </div>
              <div className="text-xs text-fg-subtle mt-1">
                #{p.id} · {p.trigger} · <RelativeTime date={p.created_at} />
                {p.finished_at && <> · finished <RelativeTime date={p.finished_at} /></>}
              </div>
            </Link>
          ))
        )}
      </div>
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

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!pipe) return <div className="text-sm text-fg-subtle">Loading…</div>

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
    <div className="space-y-5">
      <header className="flex items-baseline justify-between gap-3">
        <div className="space-y-2">
          <div className="flex items-baseline gap-3">
            <h2 className="text-xl font-semibold">Pipeline #{pipe.id}</h2>
            <StatusBadge status={pipe.status} />
          </div>
          <div className="text-xs text-fg-subtle font-mono">
            {pipe.commit_sha.slice(0, 7)} · {pipe.ref} · {pipe.workflow}
          </div>
        </div>
        <div className="flex gap-2">
          {aiEnabled && pipe.status === 'failure' && (
            <button onClick={diagnose} className="btn-secondary" disabled={aiBusy}>
              {aiBusy ? 'Diagnosing…' : '✨ AI diagnose'}
            </button>
          )}
          {running && <button onClick={doCancel} className="btn-secondary" disabled={busy}>Cancel</button>}
          {!running && pipe.trigger !== 'merge_queue' && <button onClick={doRetry} className="btn-secondary" disabled={busy}>Re-run</button>}
        </div>
      </header>

      {diagnosis && (
        <div className="panel p-5 bg-bg-subtle">
          <div className="text-xs text-fg-subtle mb-2 flex items-center justify-between">
            <span>🤖 AI diagnosis</span>
            <button className="btn-ghost text-xs" onClick={() => setDiagnosis(null)}>dismiss</button>
          </div>
          <Markdown>{diagnosis}</Markdown>
        </div>
      )}

      <div className="grid grid-cols-[240px_1fr] gap-4">
        <div className="panel rows">
          {jobs.map((j) => (
            <button
              key={j.id}
              onClick={() => setActiveJob(j.id)}
              className={
                'block w-full text-left px-3 py-2 row-hover ' +
                (activeJob === j.id ? 'bg-bg-hover' : '')
              }
            >
              <div className="flex items-center gap-2">
                <StatusBadge status={j.status} />
                <span className="text-sm text-fg">{j.name}</span>
              </div>
              <div className="text-[11px] text-fg-subtle mt-1 font-mono">{j.image}</div>
            </button>
          ))}
        </div>
        <div className="min-w-0 space-y-3">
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
            <div className="text-sm text-fg-subtle">Select a job to view logs.</div>
          )}
        </div>
      </div>

      <DependencyReports owner={owner} name={name} pipelineID={pid} status={pipe.status} />
      <SASTReports key={pid} owner={owner} name={name} pipelineID={pid} status={pipe.status} />

      {artifacts.length > 0 && (
        <section className="space-y-2">
          <h3 className="text-sm font-medium text-fg-muted uppercase tracking-wider">Artifacts</h3>
          <div className="panel rows">
            {artifacts.map((a) => (
              <div key={a.id} className="flex items-center justify-between p-3 text-sm">
                <a href={a.url} className="text-accent hover:underline font-mono">{a.name}</a>
                <span className="text-xs text-fg-subtle font-mono">{formatBytes(a.size)}</span>
              </div>
            ))}
          </div>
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
    <button onClick={go} disabled={busy} className="btn-primary text-sm">
      {busy ? t('pipelines.scaffold.scaffolding') : t('pipelines.scaffold')}
    </button>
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
  if (!open) return <button onClick={() => setOpen(true)} className="btn-secondary">Run workflow</button>
  return (
    <div className="flex items-end gap-2">
      <select value={branch} onChange={(e) => setBranch(e.target.value)} className="input py-1 text-xs w-auto">
        {branches.map((b) => <option key={b} value={b}>{b}</option>)}
      </select>
      <button onClick={trigger} className="btn-primary text-xs" disabled={busy || !branch}>{busy ? 'Triggering…' : 'Run'}</button>
      <button onClick={() => setOpen(false)} className="btn-ghost text-xs">Cancel</button>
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
    <div className="panel overflow-hidden">
      <div className="flex items-center justify-between px-3 py-2 bg-bg-subtle text-xs text-fg-muted">
        <span>{lines.length} log line{lines.length === 1 ? '' : 's'}</span>
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={autoScroll} onChange={(e) => setAutoScroll(e.target.checked)} />
          Auto-scroll
        </label>
      </div>
      <div ref={ref} className="overflow-auto max-h-[60vh] bg-bg">
        <pre className="text-xs font-mono leading-relaxed p-3">
          {lines.map((l, i) => (
            <div key={i} className={l.stream === 'stderr' ? 'text-red-300' : l.stream === 'system' ? 'text-accent' : 'text-fg'}>
              {l.line}
            </div>
          ))}
          {lines.length === 0 && <div className="text-fg-subtle">Waiting for logs…</div>}
        </pre>
      </div>
    </div>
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
    <div className="panel p-4 border-amber-500/60 bg-amber-950/20 flex items-center justify-between">
      <div>
        <div className="text-sm text-fg">
          <strong className="text-amber-400">Manual gate</strong>{' '}
          — <span className="font-mono">{jobName}</span> is waiting for you.
        </div>
        <div className="text-xs text-fg-subtle mt-1">
          Workflow says <code>when: manual</code>. Click trigger to release.
        </div>
      </div>
      <button onClick={trigger} disabled={busy} className="btn-primary text-sm">
        {busy ? 'Triggering…' : '▶︎ Trigger job'}
      </button>
    </div>
  )
}
