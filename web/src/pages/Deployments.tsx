import { Alert, Button, Checkbox, FormField, Input, LoadingState, TextLink } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { Link, useParams } from 'react-router-dom'
import { ApiError, Deployments as DeployAPI, Environments as EnvAPI, type Deployment, type DeploymentDelivery, type Environment, type EnvironmentRow } from '../api'
import { confirm } from '../components/Confirm'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import StatusBadge from '../components/StatusBadge'
import { useToast } from '../components/Toast'
import { useT } from '../i18n'
import { useRepositoryAccess } from '../repoAccess'
import { repositoryPage } from '../repoPaths'
import styles from './Deployments.module.css'

export default function DeploymentsView() {
  const { owner = '', name = '' } = useParams()
  return <RepositoryDeployments key={repositoryPage(owner, name)} owner={owner} name={name} />
}

function RepositoryDeployments({ owner, name }: { owner: string; name: string }) {
  const { canManageEnvironment } = useRepositoryAccess()
  const t = useT()
  const toast = useToast()
  const base = repositoryPage(owner, name)
  const [data, setData] = useState<{ environments: EnvironmentRow[]; history: Deployment[] }>()
  const [editor, setEditor] = useState<string | null>(null)
  const [revision, setRevision] = useState(0)
  const [pending, setPending] = useState<number | null>(null)
  const [error, setError] = useState('')
  const refresh = () => setRevision(value => value + 1)
  useEffect(() => {
    let active = true
    setError('')
    Promise.all([EnvAPI.list(owner, name), DeployAPI.list(owner, name)])
      .then(([environments, history]) => { if (active) setData({ environments: environments ?? [], history: history ?? [] }) })
      .catch(err => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
    return () => { active = false }
  }, [owner, name, revision, t])

  async function decide(id: number, approved: boolean) {
    setPending(id)
    try {
      await (approved ? DeployAPI.approve : DeployAPI.reject)(owner, name, id)
      refresh()
    } catch (err) { toast.error(err instanceof ApiError ? err.message : t('common.failed')) }
    finally { setPending(null) }
  }

  async function remove(environment: string) {
    if (!await confirm(t('deploy.deleteConfirm', { environment }))) return
    try {
      await EnvAPI.remove(owner, name, environment)
      setEditor(null)
      refresh()
    } catch (err) { toast.error(err instanceof ApiError ? err.message : t('common.failed')) }
  }

  const environments = data?.environments ?? []
  const first = !!data && environments.length === 0
  const showCreate = canManageEnvironment && (first || editor === '')
  const latestIds = new Set(environments.map(row => row.latest?.id))
  function approvalActions(deployment: Deployment) {
    if (!canManageEnvironment || deployment.state !== 'pending') return null
    return <div className={styles.actions}>
      <Button size="small" disabled={pending !== null} onClick={() => decide(deployment.id, true)}>{t('deploy.approve')}</Button>
      <Button variant="outline" color="neutral" size="small" disabled={pending !== null} onClick={() => decide(deployment.id, false)}>{t('deploy.reject')}</Button>
    </div>
  }
  function saved() { setEditor(null); refresh() }
  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <div><h2>{t('deploy.title')}</h2><p>{t('deploy.help')}</p></div>
        {data && canManageEnvironment && !showCreate &&
          <Button size="small" startIcon={<Icon name="plus" size={15} />} onClick={() => setEditor('')}>{t('deploy.newEnv')}</Button>}
      </header>
      {error && <Alert variant="subtle" color="danger" action={<Button variant="ghost" size="small" onClick={refresh}>{t('common.refresh')}</Button>}>{error}</Alert>}
      {!data && !error && <LoadingState size="small" label={t('common.loading')} />}
      {showCreate && <section className={styles.section} aria-labelledby="environment-editor-title">
        <h3 id="environment-editor-title">{t(first ? 'deploy.firstEnv' : 'deploy.newEnv')}</h3>
        <EnvironmentForm owner={owner} name={name}
          environments={environments} onCancel={first ? undefined : () => setEditor(null)}
          onSaved={saved} />
      </section>}
      {first && !canManageEnvironment && <p className={styles.muted}>{t('deploy.empty.title')}</p>}
      {environments.length > 0 && <section className={styles.section} aria-labelledby="environment-list-title">
        <h3 id="environment-list-title">{t('work.environments')} <small>{environments.length}</small></h3>
        <ul className={styles.list}>
          {environments.map(({ environment: env, latest, delivery_provider }) =>
            <li key={env.id} className={styles.item}>
              <div className={styles.itemHeader}>
                <div className={styles.name}><Icon name="deploy" size={16} /><strong>{env.name}</strong>
                  {latest && <DeploymentStatus state={latest.state} />}</div>
                {canManageEnvironment && editor !== env.name && <div className={styles.actions}>
                  <Button variant="ghost" color="neutral" size="small" onClick={() => setEditor(env.name)}>{t('common.edit')}</Button>
                  <Button variant="ghost" color="neutral" size="small" onClick={() => remove(env.name)}>{t('common.delete')}</Button>
                </div>}
              </div>
              {canManageEnvironment && editor === env.name && <EnvironmentForm owner={owner} name={name} existing={env}
                environments={environments} onCancel={() => setEditor(null)} onSaved={saved} />}
              {env.description && <p>{env.description}</p>}
              <div className={styles.metadata}>
                {env.branch_pattern && <span><Icon name="branch" size={13} /><code>{env.branch_pattern}</code></span>}
                {env.require_approval && <span><Icon name="lock" size={13} />{t('deploy.approvalGate')}</span>}
                {env.url && /^https?:\/\//i.test(env.url) && <TextLink href={env.url} target="_blank" rel="noreferrer">{env.url}</TextLink>}
              </div>
              {latest ? <div className={styles.metadata}>
                <TextLink asChild><Link to={base + '/commits/' + encodeURIComponent(latest.commit_sha)}><code>{latest.commit_sha.slice(0, 8)}</code></Link></TextLink>
                <RelativeTime date={latest.created_at} />
                {latest.triggered_by_name && <span>{t('work.startedBy', { author: latest.triggered_by_name })}</span>}
              </div> : <p className={styles.muted}>{t('deploy.noDeploys')}</p>}
              {latest && approvalActions(latest)}
              {latest && delivery_provider === 'argocd' && <ArgoDelivery key={latest.id + latest.state} owner={owner} name={name} deployment={latest} />}
            </li>
          )}
        </ul>
      </section>}
      {!!data?.history.length && <section className={styles.section} aria-labelledby="deployment-history-title">
        <h3 id="deployment-history-title">{t('deploy.history')}</h3>
        <ol className={styles.list}>
          {data.history.map(deployment => <li key={deployment.id} className={styles.historyRow}>
            <div className={styles.name}><DeploymentStatus state={deployment.state} /><strong>{deployment.environment_name}</strong></div>
            <div className={styles.metadata}>
              {deployment.branch && <span><Icon name="branch" size={13} />{deployment.branch}</span>}
              <TextLink asChild><Link to={base + '/commits/' + encodeURIComponent(deployment.commit_sha)}><code>{deployment.commit_sha.slice(0, 8)}</code></Link></TextLink>
              {!!deployment.pipeline_id && <TextLink asChild><Link to={base + '/pipelines/' + deployment.pipeline_id}>{t('pipelines.title')} #{deployment.pipeline_id}</Link></TextLink>}
              {deployment.triggered_by_name && <span>{t('work.startedBy', { author: deployment.triggered_by_name })}</span>}
              {deployment.approved_by_name && <span>{t(deployment.state === 'rejected' ? 'deploy.rejectedBy' : 'deploy.approvedBy', { author: deployment.approved_by_name })}</span>}
              {deployment.log_url && /^https?:\/\//i.test(deployment.log_url) && <TextLink href={deployment.log_url} target="_blank" rel="noreferrer">{t('deploy.log')}</TextLink>}
            </div>
            <RelativeTime date={deployment.created_at} />
            {!latestIds.has(deployment.id) && approvalActions(deployment)}
          </li>)}
        </ol>
      </section>}
    </div>
  )
}

function DeploymentStatus({ state }: { state: Deployment['state'] }) {
  return <StatusBadge status={state === 'pending' ? 'awaiting_approval' : state} />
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
    <div className={styles.delivery}>
      <div className={styles.metadata}>
        <span className={styles.deliveryTitle}>Argo CD{delivery ? ` · ${delivery.application}` : ''}</span>
        {delivery?.ready && <span className={styles.ready}>{t('deploy.delivery.ready')}</span>}
      </div>
      <dl className={styles.details}>
        {desired && (
          <div className={styles.metadata}><dt>{t('deploy.delivery.desired')}</dt><dd><code title={desired}>{desired.slice(0, 12)}</code></dd></div>
        )}
        {delivery?.observed_revision && (
          <div className={styles.metadata}><dt>{t('deploy.delivery.observed')}</dt><dd><code title={delivery.observed_revision}>{delivery.observed_revision.slice(0, 12)}</code></dd></div>
        )}
        {delivery?.sync_status && <div className={styles.metadata}><dt>{t('deploy.delivery.syncStatus')}</dt><dd>{delivery.sync_status}</dd></div>}
        {delivery?.health_status && <div className={styles.metadata}><dt>{t('deploy.delivery.health')}</dt><dd>{delivery.health_status}</dd></div>}
        {delivery?.operation_phase && <div className={styles.metadata}><dt>{t('deploy.delivery.operation')}</dt><dd>{delivery.operation_phase}</dd></div>}
      </dl>
      {delivery?.sync_request && <p className="muted-copy">{t(`deploy.delivery.${delivery.sync_request}`)}</p>}
      {delivery?.observed_at && <RelativeTime date={delivery.observed_at} />}
      {error && <p className="validation-message" role="alert">{error}</p>}
      <div className={styles.metadata}>
        <Button variant="outline" color="neutral" size="small" type="button" disabled={busy} onClick={() => request(false)}>
          {busy ? t('common.loading') : t('deploy.delivery.refresh')}
        </Button>
        {delivery?.can_sync && (
          <Button variant="solid" size="small" type="button" disabled={busy} onClick={() => request(true)}>
            {t('deploy.delivery.sync')}
          </Button>
        )}
      </div>
    </div>
  )
}

function EnvironmentForm({ owner, name, existing, environments, onSaved, onCancel }: {
  owner: string; name: string; existing?: Environment; environments: EnvironmentRow[]; onSaved: () => void; onCancel?: () => void
}) {
  const t = useT()
  const [envName, setEnvName] = useState(existing?.name ?? '')
  const [url, setUrl] = useState(existing?.url ?? '')
  const [description, setDescription] = useState(existing?.description ?? '')
  const [branchPattern, setBranchPattern] = useState(existing?.branch_pattern ?? '')
  const [requireApproval, setRequireApproval] = useState(existing?.require_approval ?? false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  async function submit(event: FormEvent) {
    event.preventDefault()
    if (!existing && environments.some(({ environment }) => environment.name === envName.trim())) {
      setError(t('deploy.duplicate'))
      return
    }
    setError('')
    setBusy(true)
    try {
      await EnvAPI.upsert(owner, name, { name: existing?.name ?? envName.trim(), url, description, branch_pattern: branchPattern, require_approval: requireApproval })
      onSaved()
    } catch (err) { setError(err instanceof ApiError ? err.message : t('common.failed')) }
    finally { setBusy(false) }
  }
  return <form className={styles.form} onSubmit={submit} aria-label={t(existing ? 'deploy.editEnv' : 'deploy.newEnv')}>
    <FormField label={t('deploy.field.name')} required><Input size="small" required disabled={!!existing} placeholder="staging"
      value={envName} onChange={event => setEnvName(event.target.value)} /></FormField>
    <FormField label={t('deploy.field.branchPattern')}><Input size="small" placeholder="main" value={branchPattern} onChange={event => setBranchPattern(event.target.value)} /></FormField>
    <FormField label={t('deploy.field.url')}><Input size="small" type="url" placeholder="https://staging.example.com" value={url} onChange={event => setUrl(event.target.value)} /></FormField>
    <FormField label={t('deploy.field.desc')}><Input size="small" value={description} onChange={event => setDescription(event.target.value)} /></FormField>
    <div className={styles.formFooter}>
      <Checkbox checked={requireApproval} onChange={setRequireApproval}>{t('deploy.field.requireApproval')}</Checkbox>
      <div className={styles.actions}>
        {onCancel && <Button type="button" variant="ghost" color="neutral" size="small" onClick={onCancel}>{t('common.cancel')}</Button>}
        <Button type="submit" size="small" disabled={busy || !envName.trim()}>{t(busy ? 'common.saving' : existing ? 'common.save' : 'deploy.createEnv')}</Button>
      </div>
    </div>
    {error && <p role="alert" className="validation-message">{error}</p>}
  </form>
}
