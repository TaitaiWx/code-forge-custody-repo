import { Alert, Button, Checkbox, FormField, Input, LoadingState, TextLink } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { Catalog } from '../components/ArtifactCatalog'
import { ApiError, Builds, type BuildArtifact, Deployments as DeployAPI, Environments as EnvAPI, type Deployment, type Environment, type EnvironmentRow } from '../api'
import { confirm } from '../components/Confirm'
import { Icon } from '../components/Icon'
import RelativeTime from '../components/RelativeTime'
import StatusBadge from '../components/StatusBadge'
import { useToast } from '../components/Toast'
import { useLang, useT } from '../i18n'
import { useRepositoryAccess } from '../repoAccess'
import { repositoryPage } from '../repoPaths'
import styles from './Deployments.module.css'

const pageSize = 25

export default function DeploymentsView() {
  const { owner = '', name = '' } = useParams()
  return <RepositoryDeployments key={repositoryPage(owner, name)} owner={owner} name={name} />
}

function RepositoryDeployments({ owner, name }: { owner: string; name: string }) {
  const { canManageEnvironment } = useRepositoryAccess()
  const t = useT()
  const toast = useToast()
  const [lang] = useLang()
  const zh = lang === 'zh'
  const [target, setTarget] = useState('')
  const [selected, setSelected] = useState<BuildArtifact>()
  const navigate = useNavigate()
  const base = repositoryPage(owner, name)
  const [data, setData] = useState<{ environments: EnvironmentRow[]; history: Deployment[]; filter: string; before?: number }>()
  const [filter, setFilter] = useState('')
  const [cursors, setCursors] = useState<number[]>([])
  const before = cursors.at(-1)
  const [loading, setLoading] = useState(false)
  const [editor, setEditor] = useState<string | null>(null)
  const [revision, setRevision] = useState(0)
  const [pending, setPending] = useState<number | null>(null)
  const [error, setError] = useState('')
  const refresh = () => setRevision(value => value + 1)
  useEffect(() => {
    let active = true
    setError('')
    setLoading(true)
    Promise.all([EnvAPI.list(owner, name), DeployAPI.list(owner, name, filter, before, pageSize + 1)])
      .then(([environments, history]) => { if (active) setData({ environments: environments ?? [], history: history ?? [], filter, before }) })
      .catch(err => { if (active) setError(err instanceof ApiError ? err.message : t('common.failed')) })
      .finally(() => { if (active) setLoading(false) })
    return () => { active = false }
  }, [owner, name, revision, filter, before, t])

  useEffect(() => {
    if (loading || error || !data) return
    const running = (d?: Deployment) => d?.state === 'in_progress' || d?.state === 'pending'
    if (!data.history.some(running) && !data.environments.some(row => running(row.latest))) return
    const poll = () => { if (!document.hidden) setRevision(value => value + 1) }
    const timer = window.setInterval(poll, 10000)
    document.addEventListener('visibilitychange', poll)
    return () => {
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', poll)
    }
  }, [data, loading, error])

  function selectEnvironment(value: string) {
    setFilter(value)
    setCursors([])
  }

  async function decide(id: number, approved: boolean) {
    setPending(id)
    try {
      await (approved ? DeployAPI.approve : DeployAPI.reject)(owner, name, id)
      refresh()
    } catch (err) { toast.error(err instanceof ApiError ? err.message : t('common.failed')) }
    finally { setPending(null) }
  }

  async function redeploy(deployment: Deployment) {
    const job = deployment.redeploy_job
    if (!job || pending !== null) return
    const sha = deployment.commit_sha.slice(0, 8)
    const last = latest.get(deployment.environment_id)
    if (!last || !canRedeploy(deployment)) return
    if (!await confirm({
      title: t('deploy.redeploy'),
      body: t('deploy.redeployConfirm', { sha, environment: deployment.environment_name, job }),
      confirmLabel: t('deploy.redeploy'),
      danger: true,
      requireText: sha,
    })) return
    setPending(deployment.id)
    try {
      const { new_pipeline_id } = await DeployAPI.redeploy(owner, name, deployment.id, last)
      navigate(base + '/pipelines/' + new_pipeline_id)
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        refresh()
        toast.error(t('deploy.changed'))
      } else toast.error(err instanceof ApiError ? err.message : t('common.failed'))
    }
    finally { setPending(null) }
  }

  async function remove(environment: string) {
    if (!await confirm(t('deploy.deleteConfirm', { environment }))) return
    try {
      await EnvAPI.remove(owner, name, environment)
      if (environment === filter) selectEnvironment('')
      setEditor(null)
      refresh()
    } catch (err) { toast.error(err instanceof ApiError ? err.message : t('common.failed')) }
  }

  const environments = data?.environments ?? []
  const currentPage = data?.filter === filter && data.before === before
  const first = !!data && environments.length === 0
  const showCreate = canManageEnvironment && (first || editor === '')
  const latest = new Map(environments.map(row => [row.environment.id, row.latest]))
  function occupied(current?: Deployment) {
    return current?.state === 'pending' || current?.state === 'in_progress'
  }
  async function promote(env: string, current: Deployment | undefined, id: number, commit: string, rollback?: number) {
    if (pending !== null || occupied(current)) return
    const title = rollback ? (zh ? '回滚到此制品' : 'Roll back to artifact') : (zh ? '部署制品' : 'Deploy artifact')
    const sha = commit.slice(0, 8)
    if (!await confirm({
      title, confirmLabel: title, danger: true, requireText: sha,
      body: zh ? `将制品 #${id}（${sha}）交给 ${env} 环境的部署执行器。需要执行器回报结果。` :
        `Send artifact #${id} (${sha}) to the ${env} deployment executor. The executor must report the result.`,
    })) return
    setPending(current?.id ?? 0)
    try {
      await DeployAPI.create(owner, name, env, {
        artifact_id: id, commit_sha: commit, expected_latest_id: current?.id ?? 0, rollback_of: rollback,
      })
      setTarget('')
      setSelected(undefined)
      selectEnvironment(env)
    } catch (err) { toast.error(err instanceof ApiError ? err.message : t('common.failed')) }
    finally { setPending(null); refresh() }
  }
  function rollbackAction(d: Deployment) {
    const current = latest.get(d.environment_id)
    const id = d.artifact_id
    if (!id || !canManageEnvironment || d.state !== 'success' || !current || current.id <= d.id || occupied(current)
      || (current.state === 'success' && current.artifact_id === id)) return null
    return <Button size="small" variant="outline" disabled={pending !== null || loading}
      onClick={() => promote(d.environment_name, current, id, d.commit_sha, d.id)}>{zh ? '回滚到此制品' : 'Roll back to artifact'}</Button>
  }
  function canRedeploy(deployment: Deployment) {
    const current = latest.get(deployment.environment_id)
    return canManageEnvironment && !deployment.artifact_id && !!deployment.redeploy_job && deployment.state === 'success'
      && !!current && current.id > deployment.id && current.state !== 'pending' && current.state !== 'in_progress'
      && !(current.state === 'success' && current.commit_sha.toLowerCase() === deployment.commit_sha.toLowerCase())
  }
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
        <div className={styles.actions}>
          {data && <Button size="small" variant="ghost" disabled={loading} onClick={refresh}>{t('common.refresh')}</Button>}
          {data && canManageEnvironment && !showCreate &&
          <Button size="small" startIcon={<Icon name="plus" size={15} />} onClick={() => setEditor('')}>{t('deploy.newEnv')}</Button>}
        </div>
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
          {environments.map(({ environment: env, latest }) =>
            <li key={env.id} className={styles.item}>
              <div className={styles.itemHeader}>
                <div className={styles.name}><Icon name="deploy" size={16} /><strong>{env.name}</strong>
                  {latest && <DeploymentStatus state={latest.state} />}</div>
                {canManageEnvironment && editor !== env.name && <div className={styles.actions}>
                  <Button variant="outline" size="small" disabled={occupied(latest) || pending !== null}
                    onClick={() => { setTarget(target === env.name ? '' : env.name); setSelected(undefined) }}>
                    {target === env.name ? t('common.cancel') : zh ? '选择制品' : 'Select artifact'}
                  </Button>
                  <Button variant="ghost" color="neutral" size="small" onClick={() => { setTarget(''); setEditor(env.name) }}>{t('common.edit')}</Button>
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
                {!!latest.pipeline_id && <TextLink asChild><Link to={base + '/pipelines/' + latest.pipeline_id}>{t('pipelines.title')} #{latest.pipeline_id}</Link></TextLink>}
                <RelativeTime date={latest.created_at} />
                {latest.triggered_by_name && <span>{t('work.startedBy', { author: latest.triggered_by_name })}</span>}
              </div> : <p className={styles.muted}>{t('deploy.noDeploys')}</p>}
              {latest && approvalActions(latest)}
              {canManageEnvironment && target === env.name && !occupied(latest) && <>
                <p className={styles.muted}>{zh ? '仅可部署签名制品。请先配置部署执行器接收 Webhook 并回报状态。' : 'Signed artifacts only. Configure a deployment executor to receive webhooks and report status first.'}</p>
                <Catalog selection={selected ? [selected] : []} onSelect={b => setSelected(selected?.id === b.id ? undefined : b)} />
                {selected && <div className={styles.actions}>
                  <code>{selected.name} · {selected.commit_sha.slice(0, 8)}</code>
                  <Button size="small" disabled={pending !== null || loading} onClick={() => promote(env.name, latest, selected.id, selected.commit_sha)}>{zh ? '部署制品' : 'Deploy artifact'}</Button>
                </div>}
              </>}
            </li>
          )}
        </ul>
      </section>}
      {data && (!!data.history.length || filter || before) && <section className={styles.section} aria-labelledby="deployment-history-title">
        <h3 id="deployment-history-title">{t('deploy.history')}</h3>
        <div className={styles.history} aria-busy={loading}>
          <div className={styles.actions} role="group" aria-label={t('work.environments')}>
            {['', ...environments.map(row => row.environment.name)].map(value =>
              <Button key={value} size="small" variant={filter === value ? 'outline' : 'ghost'}
                aria-pressed={filter === value} disabled={loading} onClick={() => selectEnvironment(value)}>
                {value || t('deploy.allEnvs')}
              </Button>)}
          </div>
          {!currentPage && !error && <LoadingState size="small" label={t('common.loading')} />}
          {currentPage && !data.history.length && <span className={styles.muted}>{t('deploy.noDeploys')}</span>}
          {currentPage && <ol className={styles.list}>
            {data.history.slice(0, pageSize).map(deployment => <li key={deployment.id} className={styles.historyRow}>
              <div className={styles.name}><DeploymentStatus state={deployment.state} /><strong>{deployment.environment_name}</strong></div>
              <div className={styles.metadata}>
                {deployment.artifact_id && <TextLink href={Builds.download(deployment.artifact_id)}>{zh ? '制品' : 'Artifact'} #{deployment.artifact_id}</TextLink>}
                {deployment.signature_id && <TextLink href={Builds.download(deployment.signature_id)}>.sig</TextLink>}
                {deployment.artifact_sha256 && <code style={{ overflowWrap: 'anywhere' }}>SHA-256 {deployment.artifact_sha256}</code>}
                {deployment.rollback_of && <span>{zh ? '回滚至部署' : 'Restored deployment'} #{deployment.rollback_of}</span>}
                {deployment.description && <span className={styles.description}>{deployment.description}</span>}
                {deployment.branch && <span><Icon name="branch" size={13} />{deployment.branch}</span>}
                <TextLink asChild><Link to={base + '/commits/' + encodeURIComponent(deployment.commit_sha)}><code>{deployment.commit_sha.slice(0, 8)}</code></Link></TextLink>
                {!!deployment.pipeline_id && <TextLink asChild><Link to={base + '/pipelines/' + deployment.pipeline_id}>{t('pipelines.title')} #{deployment.pipeline_id}</Link></TextLink>}
                {deployment.triggered_by_name && <span>{t('work.startedBy', { author: deployment.triggered_by_name })}</span>}
                {deployment.approved_by_name && <span>{t(deployment.state === 'rejected' ? 'deploy.rejectedBy' : 'deploy.approvedBy', { author: deployment.approved_by_name })}</span>}
                {deployment.log_url && /^https?:\/\//i.test(deployment.log_url) && <TextLink href={deployment.log_url} target="_blank" rel="noreferrer">{t('deploy.log')}</TextLink>}
              </div>
              <div className={styles.revision}>
                <RelativeTime date={deployment.created_at} />
                {rollbackAction(deployment)}
                {canRedeploy(deployment) && <Button size="small" variant="outline" disabled={pending !== null}
                  onClick={() => redeploy(deployment)}>{t('deploy.redeploy')}</Button>}
              </div>
              {latest.get(deployment.environment_id)?.id !== deployment.id && approvalActions(deployment)}
            </li>)}
          </ol>}
          {(cursors.length > 0 || data.history.length > pageSize) && <div className={styles.actions}>
            <Button variant="ghost" size="small" disabled={!before || loading} onClick={() => setCursors(cursors.slice(0, -1))}>{t('common.prev')}</Button>
            <span className={styles.muted}>{cursors.length + 1}</span>
            <Button variant="ghost" size="small" disabled={!currentPage || data.history.length <= pageSize || loading} onClick={() => setCursors([...cursors, data.history[pageSize - 1].id])}>{t('common.next')}</Button>
          </div>}
        </div>
      </section>}
    </div>
  )
}

function DeploymentStatus({ state }: { state: Deployment['state'] }) {
  return <StatusBadge status={state === 'pending' ? 'awaiting_approval' : state} />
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
