import { Button, Card, Checkbox, Input } from 'minerva-design'
import { confirm } from '../components/Confirm'
import { FormEvent, useEffect, useState } from 'react'
import { useParams } from 'react-router-dom'
import {
  ApiError,
  Deployments as DeployAPI,
  Environments as EnvAPI,
  type Deployment,
  type DeploymentDelivery,
  type EnvironmentRow,
} from '../api'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import RelativeTime from '../components/RelativeTime'
import viewStyles from './Deployments.module.css'

// Repo Deployments tab. Shows current state of every environment + history.
// Repository admins manage environments and approve deployments.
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
    if (!(await confirm(t('deploy.deleteConfirm').replace('{environment}', envName)))) return
    try { await EnvAPI.remove(owner, name, envName); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'delete failed') }
  }

  if (error) return <div className="validation-message">{error}</div>
  if (envs === null) return <div className="quiet-copy">{t('common.loading')}</div>

  return (
    <div className={viewStyles['deployments-view-section']}>
      <div className={viewStyles['deployments-view-split']}>
        <div>
          <h2 className={viewStyles['deployments-view-subheading']}>{t('deploy.title')}</h2>
          <p className={viewStyles['deployments-view-description']}>{t('deploy.help')}</p>
        </div>
        <Button variant="outline" color="neutral" size="small" onClick={() => setShowNewEnv((v) => !v)} className={viewStyles['deployments-view-action']}>
          {showNewEnv ? t('common.cancel') : t('deploy.newEnv')}
        </Button>
      </div>

      {showNewEnv && (
        <NewEnvForm owner={owner} name={name} onCreated={() => { setShowNewEnv(false); refresh() }} />
      )}

      {envs.length === 0 ? (
        <Card padding="none" className={viewStyles['deployments-view-detail']}>
          <div className={viewStyles['deployments-view-content']}>{t('deploy.empty.title')}</div>
          <div>{t('deploy.empty.help')}</div>
        </Card>
      ) : (
        <div className={viewStyles['deployments-view-grid']}>
          {envs.map(({ environment: env, latest, delivery_provider }) => (
            <Card padding="none" key={env.id} className={viewStyles['deployments-view-content-2']}>
              <div className={viewStyles['deployments-view-split']}>
                <div className={viewStyles['deployments-view-row']}>
                  <h3 className={viewStyles['deployments-view-group-heading']}>{env.name}</h3>
                  {env.require_approval && (
                    <span className={viewStyles['deployments-view-status']}>
                      {t('deploy.approvalGate')}
                    </span>
                  )}
                </div>
                <Button variant="ghost" color="neutral" size="small" onClick={() => rmEnv(env.name)} className="validation-caption">
                  {t('common.delete')}
                </Button>
              </div>
              {env.description && <div className={viewStyles['deployments-view-detail-compact']}>{env.description}</div>}
              {env.branch_pattern && (
                <div className={viewStyles['deployments-view-detail-compact']}>
                  {t('deploy.field.branchPattern')} <code>{env.branch_pattern}</code>
                </div>
              )}
              {env.url && (
                <div className={viewStyles['deployments-view-detail-flow']}>
                  <a href={env.url} target="_blank" rel="noreferrer" className={viewStyles['deployments-view-link']}>
                    {env.url}
                  </a>
                </div>
              )}
              <div className={viewStyles['deployments-view-detail-2']}>
                {latest ? (
                  <>
                    <div className="inline-controls">
                      <StateChip state={latest.state} />
                      <span className={viewStyles['deployments-view-identifier']}>{latest.commit_sha.slice(0, 8)}</span>
                      <span className="secondary-copy">·</span>
                      <RelativeTime date={latest.created_at} />
                    </div>
                    {latest.triggered_by_name && (
                      <div className={viewStyles['deployments-view-detail-muted']}>
                        {t('deploy.triggeredBy')}: {latest.triggered_by_name}
                      </div>
                    )}
                    {latest.state === 'pending' && env.require_approval && (
                      <div className={viewStyles['deployments-view-row-flow']}>
                        <Button variant="solid" size="small" onClick={() => approve(latest.id)} className={viewStyles['deployments-view-action-compact']}>
                          {t('deploy.approve')}
                        </Button>
                        <Button variant="ghost" color="neutral" size="small" onClick={() => reject(latest.id)} className="validation-caption">
                          {t('deploy.reject')}
                        </Button>
                      </div>
                    )}
                    {delivery_provider === 'argocd' && (
                      <ArgoDelivery key={`${owner}/${name}/${latest.id}/${latest.state}`} owner={owner} name={name} deployment={latest} />
                    )}
                  </>
                ) : (
                  <div className="secondary-copy">{t('deploy.noDeploys')}</div>
                )}
              </div>
            </Card>
          ))}
        </div>
      )}

      {/* Deployment history */}
      {deps.length > 0 && (
        <div>
          <h3 className={viewStyles['deployments-view-group-heading-small']}>{t('deploy.history')}</h3>
          <Card padding="none" className={`rows ${viewStyles['deployments-view-action']}`}>
            {deps.slice(0, 30).map((d) => (
              <div key={d.id} className={viewStyles['deployments-view-grid-columns']}>
                <div className={viewStyles['deployments-view-detail-3']}><StateChip state={d.state} /></div>
                <div className={viewStyles['deployments-view-detail-4']}>{d.environment_name}</div>
                <div className={viewStyles['deployments-view-detail-5']}>{d.commit_sha.slice(0, 8)}</div>
                <div className={viewStyles['deployments-view-detail-6']}>
                  {d.triggered_by_name && `by ${d.triggered_by_name}`}
                </div>
                <div className={viewStyles['deployments-view-detail-right-aligned']}>
                  <RelativeTime date={d.created_at} />
                </div>
              </div>
            ))}
          </Card>
        </div>
      )}
    </div>
  )
}

function ArgoDelivery({ owner, name, deployment }: { owner: string; name: string; deployment: Deployment }) {
  const t = useT()
  const [delivery, setDelivery] = useState<DeploymentDelivery>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  async function request(sync: boolean) {
    setBusy(true)
    setError('')
    if (sync) setDelivery((current) => current && { ...current, can_sync: false })
    try {
      const run = sync ? DeployAPI.sync : DeployAPI.delivery
      setDelivery(await run(owner, name, deployment.id))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('deploy.delivery.loadError'))
    } finally {
      setBusy(false)
    }
  }

  const desired = delivery?.desired_revision || deployment.gitops_revision
  return (
    <div className={viewStyles['argo-delivery-section']}>
      <div className={viewStyles['argo-delivery-row']}>
        <span className={viewStyles['argo-delivery-detail']}>Argo CD{delivery ? ` · ${delivery.application}` : ''}</span>
        {delivery?.ready && <span className={viewStyles['argo-delivery-status']}>{t('deploy.delivery.ready')}</span>}
      </div>
      <dl className={viewStyles['argo-delivery-dl']}>
        {desired && (
          <div className={viewStyles['argo-delivery-row-spaced']}><dt>{t('deploy.delivery.desired')}</dt><dd><code title={desired}>{desired.slice(0, 12)}</code></dd></div>
        )}
        {delivery?.observed_revision && (
          <div className={viewStyles['argo-delivery-row-spaced']}><dt>{t('deploy.delivery.observed')}</dt><dd><code title={delivery.observed_revision}>{delivery.observed_revision.slice(0, 12)}</code></dd></div>
        )}
        {delivery?.sync_status && <div className={viewStyles['argo-delivery-row-2']}><dt>{t('deploy.delivery.syncStatus')}</dt><dd>{delivery.sync_status}</dd></div>}
        {delivery?.health_status && <div className={viewStyles['argo-delivery-row-2']}><dt>{t('deploy.delivery.health')}</dt><dd>{delivery.health_status}</dd></div>}
        {delivery?.operation_phase && <div className={viewStyles['argo-delivery-row-2']}><dt>{t('deploy.delivery.operation')}</dt><dd>{delivery.operation_phase}</dd></div>}
      </dl>
      {delivery?.sync_request && <p className="muted-copy">{t(`deploy.delivery.${delivery.sync_request}`)}</p>}
      {delivery?.observed_at && <RelativeTime date={delivery.observed_at} />}
      {error && <p className={viewStyles['argo-delivery-status-error']} role="alert">{error}</p>}
      <div className={viewStyles['argo-delivery-row-2']}>
        <Button variant="outline" color="neutral" size="small" type="button" className={viewStyles['deployments-view-action-compact']} disabled={busy} onClick={() => request(false)}>
          {busy ? t('common.loading') : t('deploy.delivery.refresh')}
        </Button>
        {delivery?.can_sync && (
          <Button variant="solid" size="small" type="button" className={viewStyles['deployments-view-action-compact']} disabled={busy} onClick={() => request(true)}>
            {t('deploy.delivery.sync')}
          </Button>
        )}
      </div>
    </div>
  )
}

function StateChip({ state }: { state: Deployment['state'] }) {
  const map: Record<string, string> = {
    pending:     viewStyles['state-chip-pending'],
    in_progress: viewStyles['state-chip-in-progress'],
    success:     viewStyles['state-chip-success'],
    failed:      viewStyles['state-chip-failed'],
    rejected:    viewStyles['state-chip-rejected'],
  }
  return (
    <span className={`${viewStyles['state-chip-detail']} ` + (map[state] || '')}>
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
  const [branchPattern, setBranchPattern] = useState('')
  const [requireApproval, setRequireApproval] = useState(false)
  const [submitting, setSubmitting] = useState(false)

  async function submit(e: FormEvent) {
    e.preventDefault()
    setSubmitting(true)
    try {
      await EnvAPI.upsert(owner, name, {
        name: envName, url, description, branch_pattern: branchPattern, require_approval: requireApproval,
      })
      onCreated()
    } catch (err) {
      toast.error(err instanceof ApiError ? err.message : 'create failed')
    } finally { setSubmitting(false) }
  }

  return (
    <form onSubmit={submit} className={`panel ${viewStyles['new-env-form-form']}`}>
      <div className={viewStyles['new-env-form-grid']}>
        <div>
          <label className="label">{t('deploy.field.name')}</label>
          <Input className={viewStyles['new-env-form-field']} required pattern="[a-z][a-z0-9-]*"
            value={envName} onChange={(e) => setEnvName(e.target.value)}
            placeholder="staging" />
        </div>
        <div>
          <label className="label">{t('deploy.field.url')}</label>
          <Input className={viewStyles['new-env-form-field']} type="url"
            value={url} onChange={(e) => setUrl(e.target.value)}
            placeholder="https://staging.example.com" />
        </div>
      </div>
      <div>
        <label className="label">{t('deploy.field.desc')}</label>
        <Input className={viewStyles['new-env-form-field']}
          value={description} onChange={(e) => setDescription(e.target.value)} />
      </div>
      <label className={viewStyles['new-env-form-field-label']}>
        <span className="label">{t('deploy.field.branchPattern')}</span>
        <Input className={viewStyles['new-env-form-field']} value={branchPattern}
          onChange={(e) => setBranchPattern(e.target.value)} placeholder="main" />
      </label>
      <div className={viewStyles['new-env-form-field-label-spaced']}><Checkbox checked={requireApproval} onChange={(checked) => setRequireApproval(checked)}>{t('deploy.field.requireApproval')}</Checkbox></div>
      <Button variant="solid" size="small" type="submit" disabled={submitting} className={viewStyles['deployments-view-action']}>
        {submitting ? t('common.saving') : t('common.create')}
      </Button>
    </form>
  )
}
