import { FormEvent, useEffect, useState } from 'react'
import { useParams } from 'react-router-dom'
import {
  ApiError,
  Deployments as DeployAPI,
  Environments as EnvAPI,
  type Deployment,
  type EnvironmentRow,
} from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import RelativeTime from '../components/RelativeTime'

// Repo Deployments tab. Shows current state of every environment + history.
// Admin can create/edit envs. Maintainers can trigger + approve / reject deploys.
export default function DeploymentsView() {
  const t = useT()
  const toast = useToast()
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const [envs, setEnvs] = useState<EnvironmentRow[] | null>(null)
  const [deps, setDeps] = useState<Deployment[]>([])
  const [showNewEnv, setShowNewEnv] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      const [e, d] = await Promise.all([
        EnvAPI.list(owner, name),
        DeployAPI.list(owner, name),
      ])
      setEnvs(e || [])
      setDeps(d || [])
      setError(null)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : 'load failed')
    }
  }
  useEffect(() => { refresh() /* eslint-disable-next-line react-hooks/exhaustive-deps */ }, [owner, name])

  async function approve(id: number) {
    try { await DeployAPI.approve(owner, name, id); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'approve failed') }
  }
  async function reject(id: number) {
    try { await DeployAPI.reject(owner, name, id); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'reject failed') }
  }
  async function rmEnv(envName: string) {
    if (!confirm(`Delete environment "${envName}"? Deployment history is kept.`)) return
    try { await EnvAPI.remove(owner, name, envName); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'delete failed') }
  }

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (envs === null) return <div className="text-sm text-fg-subtle">{t('common.loading')}</div>

  return (
    <div className="space-y-6">
      <div className="flex items-baseline justify-between">
        <div>
          <h2 className="text-lg font-semibold">{t('deploy.title')}</h2>
          <p className="text-sm text-fg-muted mt-1">{t('deploy.help')}</p>
        </div>
        <button onClick={() => setShowNewEnv((v) => !v)} className="btn-secondary text-sm">
          {showNewEnv ? t('common.cancel') : t('deploy.newEnv')}
        </button>
      </div>

      {showNewEnv && (
        <NewEnvForm owner={owner} name={name} onCreated={() => { setShowNewEnv(false); refresh() }} />
      )}

      {envs.length === 0 ? (
        <div className="panel p-8 text-center text-sm text-fg-muted">
          <div className="font-medium text-fg mb-1">{t('deploy.empty.title')}</div>
          <div>{t('deploy.empty.help')}</div>
        </div>
      ) : (
        <div className="grid md:grid-cols-2 gap-4">
          {envs.map(({ environment: env, latest }) => (
            <div key={env.id} className="panel p-4">
              <div className="flex items-baseline justify-between">
                <div className="flex items-baseline gap-2">
                  <h3 className="text-base font-semibold">{env.name}</h3>
                  {env.require_approval && (
                    <span className="text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 bg-amber-500/15 text-amber-300">
                      {t('deploy.approvalGate')}
                    </span>
                  )}
                </div>
                <button onClick={() => rmEnv(env.name)} className="btn-ghost text-xs text-red-400">
                  {t('common.delete')}
                </button>
              </div>
              {env.description && <div className="text-xs text-fg-muted mt-1">{env.description}</div>}
              {env.url && (
                <div className="mt-2 text-xs">
                  <a href={env.url} target="_blank" rel="noreferrer" className="text-accent hover:underline font-mono">
                    {env.url}
                  </a>
                </div>
              )}
              <div className="mt-3 rounded-md bg-bg-subtle p-3 text-xs">
                {latest ? (
                  <>
                    <div className="flex items-center gap-2">
                      <StateChip state={latest.state} />
                      <span className="font-mono text-fg-subtle">{latest.commit_sha.slice(0, 8)}</span>
                      <span className="text-fg-subtle">·</span>
                      <RelativeTime date={latest.created_at} />
                    </div>
                    {latest.triggered_by_name && (
                      <div className="mt-1 text-fg-subtle">
                        {t('deploy.triggeredBy')}: {latest.triggered_by_name}
                      </div>
                    )}
                    {latest.state === 'pending' && env.require_approval && (
                      <div className="mt-2 flex gap-2">
                        <button onClick={() => approve(latest.id)} className="btn-primary text-xs">
                          {t('deploy.approve')}
                        </button>
                        <button onClick={() => reject(latest.id)} className="btn-ghost text-xs text-red-400">
                          {t('deploy.reject')}
                        </button>
                      </div>
                    )}
                  </>
                ) : (
                  <div className="text-fg-subtle">{t('deploy.noDeploys')}</div>
                )}
              </div>
            </div>
          ))}
        </div>
      )}

      {/* Deployment history */}
      {deps.length > 0 && (
        <div>
          <h3 className="text-sm font-semibold mb-2">{t('deploy.history')}</h3>
          <div className="panel rows text-sm">
            {deps.slice(0, 30).map((d) => (
              <div key={d.id} className="px-3 py-2 grid grid-cols-12 gap-2 items-center">
                <div className="col-span-2 text-xs"><StateChip state={d.state} /></div>
                <div className="col-span-2 text-xs font-mono">{d.environment_name}</div>
                <div className="col-span-2 text-xs font-mono text-fg-subtle">{d.commit_sha.slice(0, 8)}</div>
                <div className="col-span-3 text-xs text-fg-muted">
                  {d.triggered_by_name && `by ${d.triggered_by_name}`}
                </div>
                <div className="col-span-3 text-xs text-fg-subtle text-right">
                  <RelativeTime date={d.created_at} />
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  )
}

function StateChip({ state }: { state: Deployment['state'] }) {
  const map: Record<string, string> = {
    pending:     'bg-amber-500/15 text-amber-300',
    in_progress: 'bg-blue-500/15 text-blue-300',
    success:     'bg-emerald-500/15 text-emerald-300',
    failed:      'bg-red-500/15 text-red-300',
    rejected:    'bg-zinc-500/15 text-zinc-400',
  }
  return (
    <span className={'text-[10px] uppercase tracking-wider rounded px-1.5 py-0.5 ' + (map[state] || '')}>
      {state.replace('_', ' ')}
    </span>
  )
}

function NewEnvForm({ owner, name, onCreated }: { owner: string; name: string; onCreated: () => void }) {
  const t = useT()
  const toast = useToast()
  const [envName, setEnvName] = useState('')
  const [url, setUrl] = useState('')
  const [description, setDescription] = useState('')
  const [requireApproval, setRequireApproval] = useState(false)
  const [submitting, setSubmitting] = useState(false)

  async function submit(e: FormEvent) {
    e.preventDefault()
    setSubmitting(true)
    try {
      await EnvAPI.upsert(owner, name, {
        name: envName, url, description, require_approval: requireApproval,
      })
      onCreated()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : 'create failed')
    } finally { setSubmitting(false) }
  }

  return (
    <form onSubmit={submit} className="panel p-4 space-y-3">
      <div className="grid grid-cols-2 gap-3">
        <div>
          <label className="label">{t('deploy.field.name')}</label>
          <input className="input w-full text-sm" required pattern="[a-z][a-z0-9-]*"
            value={envName} onChange={(e) => setEnvName(e.target.value)}
            placeholder="staging" />
        </div>
        <div>
          <label className="label">{t('deploy.field.url')}</label>
          <input className="input w-full text-sm" type="url"
            value={url} onChange={(e) => setUrl(e.target.value)}
            placeholder="https://staging.example.com" />
        </div>
      </div>
      <div>
        <label className="label">{t('deploy.field.desc')}</label>
        <input className="input w-full text-sm"
          value={description} onChange={(e) => setDescription(e.target.value)} />
      </div>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={requireApproval} onChange={(e) => setRequireApproval(e.target.checked)} />
        {t('deploy.field.requireApproval')}
      </label>
      <button type="submit" disabled={submitting} className="btn-primary text-sm">
        {submitting ? t('common.saving') : t('common.create')}
      </button>
    </form>
  )
}
