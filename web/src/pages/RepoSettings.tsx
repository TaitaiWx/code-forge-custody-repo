import { AutoComplete, Button, Checkbox, FormField, Input, SegmentedControl, Select, SelectItem, TextLink } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useOutletContext, useParams } from 'react-router-dom'
import {
  ApiError,
  Collabs,
  FileOps,
  Labels,
  MergeQueue,
  Orgs as OrgsApi,
  Protections,
  TagProtections,
  Repos as RepoApi,
  RepoTransfer,
  Secrets,
  Webhooks,
  type Collaborator,
  type Label,
  type MergeQueueSetting,
  type Org,
  type Protection,
  type Repo,
  type TagCreateAccess,
  type TagProtection,
  type Secret,
  type Webhook,
  type WebhookTransformer,
} from '../api'
import { toast } from '../components/Toast'
import UserPicker from '../components/UserPicker'
import SecretProtectionSettings from '../components/SecretProtectionSettings'
import PagesSettings from '../components/PagesSettings'
import PushMirrorSettings from '../components/PushMirrorSettings'
import { confirm } from '../components/Confirm'
import { useT } from '../i18n'
import { repoSettingsCopy } from './repoSettingsCopy'
import viewStyles from './RepoSettings.module.css'

export default function RepoSettings() {
  const t = useT(repoSettingsCopy)
  const { owner = '', name = '' } = useParams<{ owner: string; name: string }>()
  const navigate = useNavigate()
  const { repo, setRepo } = useOutletContext<{ repo: Repo; setRepo: (repo: Repo) => void }>()
  const [error, setError] = useState<string | null>(null)
  const [description, setDescription] = useState(repo.description)
  const [isPrivate, setIsPrivate] = useState(repo.is_private)
  const [defaultBranch, setDefaultBranch] = useState(repo.default_branch)

  useEffect(() => {
    setDescription(repo.description)
    setIsPrivate(repo.is_private)
    setDefaultBranch(repo.default_branch)
  }, [repo.id, repo.description, repo.is_private, repo.default_branch])

  async function handleSave(e: FormEvent) {
    e.preventDefault()
    setError(null)
    try {
      const r = await RepoApi.update(owner, name, {
        description, is_private: isPrivate, default_branch: defaultBranch,
      })
      setRepo(r)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  async function handleDelete() {
    const confirmed = await confirm({
      title: t('repo.delete.title', { repo: `${owner}/${name}` }),
      body: t('repo.delete.warning'),
      confirmLabel: t('common.delete'),
      danger: true,
      requireText: name,
    })
    if (!confirmed) return
    try {
      await RepoApi.remove(owner, name)
      navigate('/repos')
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  return (
    <div className={viewStyles['section']}>
      <section aria-labelledby="repository-general-heading">
        <h2 id="repository-general-heading">{t('repoSettings.general')}</h2>
        <form onSubmit={handleSave} className={viewStyles.generalForm}>
          <FormField label={t('repoSettings.description')}>
            <Input value={description} onChange={(e) => setDescription(e.target.value)} />
          </FormField>
          <FormField label={t('insights.defaultBranch')}>
            <Input value={defaultBranch} onChange={(e) => setDefaultBranch(e.target.value)} className={viewStyles.field} />
          </FormField>
          <div>
            <span className="label" id="repository-visibility">{t('repos.field.visibility')}</span>
            <SegmentedControl size="small" aria-labelledby="repository-visibility" value={isPrivate ? 'private' : 'public'}
              onChange={(value) => setIsPrivate(value === 'private')}
              options={['private', 'public'].map(value => ({ value, label: t('repos.visibility.' + value) }))} />
          </div>
          <Button variant="solid" size="small" type="submit">{t('common.save')}</Button>
          {error && <p role="alert" className="validation-message">{error}</p>}
        </form>
      </section>

      <CollabsSection owner={owner} name={name} />
      <LabelsSection owner={owner} name={name} />
      <SecretsSection owner={owner} name={name} />
      <SecretProtectionSettings key={JSON.stringify([owner, name])} owner={owner} name={name} />
      <ProtectionsSection owner={owner} name={name} />
      <MergeQueueSettings owner={owner} name={name} defaultBranch={repo.default_branch} />
      <TagProtectionsSection owner={owner} name={name} />
      <PagesSettings key={repo.id} repo={repo} />
      <PushMirrorSettings key={repo.id} owner={owner} name={name} archived={repo.is_archived} />
      <WebhooksSection owner={owner} name={name} />
      <ArchiveSection owner={owner} name={name} repo={repo} onChange={(r) => setRepo(r)} />
      <TransferSection owner={owner} name={name} />

      <section aria-labelledby="repository-delete-heading">
        <h2 className={viewStyles['subheading-large']} id="repository-delete-heading">{t('repoSettings.danger')}</h2>
        <div className={viewStyles['toolbar']}>
          <div>
            <div className={viewStyles['detail']}>{t('repoSettings.deleteRepo')}</div>
            <div className={viewStyles['detail-compact']}>
              {t('repoSettings.delDetails')}
            </div>
          </div>
          <Button variant="outline" color="danger" size="small" onClick={handleDelete}>
            {t('common.delete')}
          </Button>
        </div>
      </section>
    </div>
  )
}

function MergeQueueSettings({ owner, name, defaultBranch }: { owner: string; name: string; defaultBranch: string }) {
  const t = useT(repoSettingsCopy)
  const [settings, setSettings] = useState<MergeQueueSetting[] | null>(null)
  const [branch, setBranch] = useState(defaultBranch)
  const [workflow, setWorkflow] = useState('.forge/workflow.yaml')
  const [dependencyScanJob, setDependencyScanJob] = useState('')
  const [sastScanJob, setSASTScanJob] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  async function refresh() {
    try {
      setSettings(await MergeQueue.settings(owner, name))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    }
  }
  useEffect(() => {
    let ignore = false
    setSettings(null)
    setError('')
    MergeQueue.settings(owner, name).then((rows) => {
      if (ignore) return
      const saved = rows.find((row) => row.branch === defaultBranch)
      setBranch(defaultBranch)
      setWorkflow(saved?.workflow ?? '.forge/workflow.yaml')
      setDependencyScanJob(saved?.dependency_scan_job ?? '')
      setSASTScanJob(saved?.sast_scan_job ?? '')
      setSettings(rows)
    }).catch((err: unknown) => {
      if (!ignore) setError(err instanceof ApiError ? err.message : t('common.failed'))
    })
    return () => { ignore = true }
  }, [owner, name, defaultBranch, t])

  function edit(setting: MergeQueueSetting) {
    setBranch(setting.branch)
    setWorkflow(setting.workflow)
    setDependencyScanJob(setting.dependency_scan_job ?? '')
    setSASTScanJob(setting.sast_scan_job ?? '')
  }

  async function save(setting: MergeQueueSetting) {
    setBusy(true)
    setError('')
    try {
      await MergeQueue.configure(owner, name, setting)
      await refresh()
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  async function disable(setting: MergeQueueSetting) {
    const accepted = await confirm(t('merge_queue.disable_confirm', { branch: setting.branch }))
    if (accepted) await save({ branch: setting.branch, workflow: '' })
  }

  return (
    <section aria-label={t('merge_queue.title')}>
      <h2>{t('merge_queue.title')}</h2>
      <p className="supporting-copy">{t('merge_queue.requirement')}</p>
      {settings === null && !error && <p role="status" className="supporting-copy">{t('common.loading')}</p>}
      {settings && (
        <form className={viewStyles['merge-queue-settings-form']} onSubmit={(e) => {
          e.preventDefault()
          void save({
            branch: branch.trim(),
            workflow: workflow.trim(),
            dependency_scan_job: dependencyScanJob.trim(),
            sast_scan_job: sastScanJob.trim(),
          })
        }}>
          <label>
            <span className="label">{t('merge_queue.branch')}</span>
            <Input className={viewStyles['field']} value={branch} onChange={(e) => setBranch(e.target.value)} required />
          </label>
          <label>
            <span className="label">{t('merge_queue.workflow')}</span>
            <Input className={viewStyles['field']} value={workflow} onChange={(e) => setWorkflow(e.target.value)} required />
          </label>
          <label>
            <span className="label">{t('merge_queue.dependency_scan_job')}</span>
            <Input className={viewStyles['field']} value={dependencyScanJob} onChange={(e) => setDependencyScanJob(e.target.value)} maxLength={128}
              placeholder={t('merge_queue.dependency_scan_job.placeholder')} />
          </label>
          <label>
            <span className="label">{t('merge_queue.sast_scan_job')}</span>
            <Input className={viewStyles['field']} value={sastScanJob} onChange={(e) => setSASTScanJob(e.target.value)} maxLength={128}
              placeholder={t('merge_queue.dependency_scan_job.placeholder')} />
          </label>
          <Button variant="solid" size="small" className={viewStyles['merge-queue-settings-action']} type="submit" disabled={busy || !branch.trim() || !workflow.trim()}>{t('common.save')}</Button>
        </form>
      )}
      {error && <p className="validation-message" role="alert">{error}</p>}
      {settings && settings.length > 0 && (
        <ul className={viewStyles.settingsList}>
          {settings.map((setting) => (
            <li className={viewStyles['merge-queue-settings-toolbar']} key={setting.branch}>
              <div className={viewStyles['merge-queue-settings-row']}>
                <span>{setting.branch}</span>
                <span className="muted-copy">{setting.workflow}</span>
                {setting.dependency_scan_job && (
                  <span className="muted-copy">{t('merge_queue.required_scan', { job: setting.dependency_scan_job })}</span>
                )}
                {setting.sast_scan_job && (
                  <span className="muted-copy">{t('merge_queue.required_sast', { job: setting.sast_scan_job })}</span>
                )}
              </div>
              <div className="inline-controls">
                <Button variant="ghost" color="neutral" size="small" disabled={busy} onClick={() => edit(setting)} type="button">{t('merge_queue.edit')}</Button>
                <Button variant="ghost" color="neutral" size="small" disabled={busy} onClick={() => disable(setting)} type="button">{t('merge_queue.disable')}</Button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}

function CollabsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const [list, setList] = useState<Collaborator[]>([])
  const [username, setUsername] = useState('')
  const [perm, setPerm] = useState<Collaborator['perm']>('write')
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      setList((await Collabs.list(owner, name)) ?? [])
    } catch {}
  }
  useEffect(() => {
    refresh()
  }, [owner, name])

  async function handleAdd(e: FormEvent) {
    e.preventDefault()
    setError(null)
    try {
      await Collabs.add(owner, name, username.trim(), perm)
      setUsername('')
      refresh()
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  return (
    <section aria-labelledby="repository-collaborators-heading">
      <h2 id="repository-collaborators-heading">{t('repoSettings.collabs')}</h2>
      <form onSubmit={handleAdd} className={viewStyles['collabs-section-form']}>
        <div className={viewStyles['collabs-section-content']}>
          <span className="label">{t('account.username')}</span>
          <UserPicker value={username} onChange={setUsername} />
        </div>
        <div>
          <span className="label" id="collaborator-permission">{t('repoSettings.permission')}</span>
          <SegmentedControl<Collaborator['perm']> size="small" aria-labelledby="collaborator-permission"
            value={perm} onChange={setPerm} options={(['read', 'write', 'admin'] as const)
              .map(value => ({ value, label: t('repoSettings.' + value) }))} />
        </div>
        <Button variant="solid" size="small" type="submit" disabled={!username.trim()}>
          {t('repoSettings.add')}
        </Button>
      </form>
      {error && <div className="validation-message">{error}</div>}
      <ul className={viewStyles.settingsList}>
        {list.length === 0 ? (
          <li className={viewStyles['collabs-section-detail']}>{t('repoSettings.emptyCollab')}</li>
        ) : (
          list.map((c) => (
            <li key={c.user_id} className={viewStyles['collabs-section-toolbar']}>
              <div>
                <strong className={viewStyles['collabs-section-emphasis']}>{c.username}</strong>{' '}
                <span className={viewStyles['collabs-section-caption']}>{t('repoSettings.' + c.perm)}</span>
              </div>
              <Button variant="ghost" color="neutral" size="small"
                className={viewStyles['collabs-section-action']}
                onClick={async () => {
                  if (!(await confirm(t('repoSettings.removeCollab', { name: c.username })))) return
                  await Collabs.remove(owner, name, c.user_id)
                  refresh()
                }}
              >
                {t('repoSettings.remove')}
              </Button>
            </li>
          ))
        )}
      </ul>
    </section>
  )
}

function LabelsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const [list, setList] = useState<Label[]>([])
  const [n, setN] = useState('')
  const [c, setC] = useState('#7aa2ff')
  const [d, setD] = useState('')
  async function refresh() { setList((await Labels.list(owner, name)) ?? []) }
  useEffect(() => { refresh() }, [owner, name])
  return (
    <section aria-labelledby="repository-labels-heading">
      <h2 id="repository-labels-heading">{t('repoSettings.labels')}</h2>
      <form onSubmit={async (e) => { e.preventDefault(); await Labels.create(owner, name, { name: n, color: c, description: d }); setN(''); setD(''); refresh() }} className={viewStyles['labels-section-form']}>
        <FormField label={t('repos.field.name')} className={viewStyles['collabs-section-content']} required>
          <Input value={n} onChange={(e) => setN(e.target.value)} required />
        </FormField>
        <FormField label={t('repoSettings.color')}>
          <Input type="color" value={c} onChange={(e) => setC(e.target.value)} className={viewStyles['labels-section-field']} />
        </FormField>
        <FormField label={t('repoSettings.description')} className={viewStyles['collabs-section-content']}>
          <Input value={d} onChange={(e) => setD(e.target.value)} />
        </FormField>
        <Button variant="solid" size="small" type="submit" disabled={!n.trim()}>{t('common.create')}</Button>
      </form>
      <ul className={viewStyles.settingsList}>
        {list.length === 0 ? <li className={viewStyles['collabs-section-detail']}>{t('repoSettings.emptyLabels')}</li> : list.map((l) => (
          <li key={l.id} className={viewStyles['collabs-section-toolbar']}>
            <div className="inline-controls">
              <span className={viewStyles['labels-section-caption']}><span aria-hidden="true" className={viewStyles.labelDot} style={{ backgroundColor: l.color }} />{l.name}</span>
              {l.description && <span className="supporting-caption">{l.description}</span>}
            </div>
            <Button variant="ghost" color="neutral" size="small" onClick={async () => { if (await confirm(t('repoSettings.deleteLabel', { name: l.name }))) { await Labels.remove(owner, name, l.id); refresh() } }} className="validation-caption">{t('common.delete')}</Button>
          </li>
        ))}
      </ul>
    </section>
  )
}

function SecretsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const [list, setList] = useState<Secret[]>([])
  const [n, setN] = useState('')
  const [v, setV] = useState('')
  const [error, setError] = useState<string | null>(null)
  async function refresh() {
    try { setList((await Secrets.list(owner, name)) ?? []) } catch (e) { setError(e instanceof ApiError ? e.message : t('common.failed')) }
  }
  useEffect(() => { refresh() }, [owner, name])
  return (
    <section aria-labelledby="repository-secrets-heading">
      <h2 id="repository-secrets-heading">{t('repoSettings.secrets')}</h2>
      <p className="supporting-copy">{t('repoSettings.secretHelp', { path: '.forge/workflow.yaml', expression: '${{ secrets.NAME }}' })}</p>
      <form onSubmit={async (e) => { e.preventDefault(); setError(null); try { await Secrets.put(owner, name, n, v); setN(''); setV(''); refresh() } catch (e) { setError(e instanceof ApiError ? e.message : t('common.failed')) } }} className={viewStyles['labels-section-form']}>
        <div className={viewStyles['collabs-section-content']}><label htmlFor="ci-secret-name" className="label">{t('repoSettings.secretName')}</label><Input id="ci-secret-name" value={n} onChange={(e) => setN(e.target.value.toUpperCase())} className={viewStyles['field']} pattern="[A-Z0-9_]+" required /></div>
        <div className={viewStyles['collabs-section-content']}><label htmlFor="ci-secret-value" className="label">{t('repoSettings.value')}</label><Input id="ci-secret-value" value={v} onChange={(e) => setV(e.target.value)} type="password" className={viewStyles['field']} required /></div>
        <Button variant="solid" size="small" type="submit">{t('common.save')}</Button>
      </form>
      {error && <div className="validation-message">{error}</div>}
      <ul className={viewStyles.settingsList}>
        {list.length === 0 ? <li className={viewStyles['collabs-section-detail']}>{t('repoSettings.emptySecrets')}</li> : list.map((s) => (
          <li key={s.id} className={viewStyles['secrets-section-toolbar']}>
            <span className={viewStyles['field']}>{s.name}</span>
            <div className="inline-controls-spaced">
              <span className="quiet-caption">{t('repo.updated')} {new Date(s.updated_at).toLocaleDateString()}</span>
              <Button variant="ghost" color="neutral" size="small" onClick={async () => { if (await confirm(t('repoSettings.deleteSecret', { name: s.name }))) { await Secrets.remove(owner, name, s.name); refresh() } }} className="validation-caption">{t('common.delete')}</Button>
            </div>
          </li>
        ))}
      </ul>
    </section>
  )
}

function ProtectionsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const [list, setList] = useState<Protection[]>([])
  const [pattern, setPattern] = useState('main')
  const [requirePR, setRequirePR] = useState(true)
  const [blockForce, setBlockForce] = useState(true)
  const [blockDel, setBlockDel] = useState(true)
  const [requireCodeowners, setRequireCodeowners] = useState(false)
  const [requiredApprovals, setRequiredApprovals] = useState('0')
  const [editing, setEditing] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      setList((await Protections.list(owner, name)) ?? [])
    } catch {}
  }
  useEffect(() => {
    refresh()
  }, [owner, name])

  function resetProtectionForm() {
    setPattern('main')
    setRequirePR(true)
    setBlockForce(true)
    setBlockDel(true)
    setRequireCodeowners(false)
    setRequiredApprovals('0')
    setEditing(false)
  }

  function editProtection(rule: Protection) {
    setPattern(rule.pattern)
    setRequirePR(rule.require_pr)
    setBlockForce(rule.block_force_push)
    setBlockDel(rule.block_deletion)
    setRequireCodeowners(rule.require_codeowner_review)
    setRequiredApprovals(String(rule.required_approvals ?? 0))
    setError(null)
    setEditing(true)
  }

  async function handleAdd(e: FormEvent) {
    e.preventDefault()
    setError(null)
    try {
      await Protections.create(owner, name, {
        pattern: pattern.trim(),
        require_pr: requirePR,
        block_force_push: blockForce,
        block_deletion: blockDel,
        require_codeowner_review: requireCodeowners,
        required_approvals: Number(requiredApprovals),
      })
      resetProtectionForm()
      refresh()
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  return (
    <section aria-labelledby="branch-protection-heading">
      <h2 id="branch-protection-heading">{t('repoSettings.protect')}</h2>
      <p className="supporting-copy">
        {t('repoSettings.branchHelp')}
      </p>
      <form onSubmit={handleAdd} className={viewStyles['protections-section-form']}>
        <div>
          <label className="label" htmlFor="protected-branch-pattern">{t('repoSettings.pattern')}</label>
          <Input id="protected-branch-pattern" value={pattern} onChange={(e) => setPattern(e.target.value)} className={viewStyles['field']} placeholder="main, release/*" required disabled={editing} />
        </div>
        <div className={viewStyles['protections-section-row']}>
          <div className="inline-controls"><Checkbox checked={requirePR || requireCodeowners || Number(requiredApprovals) > 0} disabled={requireCodeowners || Number(requiredApprovals) > 0} onChange={(checked) => setRequirePR(checked)}>{t('repoSettings.requirePR')}</Checkbox></div>
          <div className="inline-controls"><Checkbox checked={blockForce} onChange={(checked) => setBlockForce(checked)}>{t('repoSettings.forbidForce')}</Checkbox></div>
          <div className="inline-controls"><Checkbox checked={blockDel || requireCodeowners} disabled={requireCodeowners} onChange={(checked) => setBlockDel(checked)}>{t('repoSettings.forbidDelete')}</Checkbox></div>
          <div className="inline-controls"><Checkbox checked={requireCodeowners} onChange={(checked) => setRequireCodeowners(checked)}>{t('repoSettings.requireOwner')}</Checkbox></div>
        </div>
        <div>
          <label className="label" htmlFor="protected-branch-approvals">{t('branch_protection.required_approvals')}</label>
          <Input id="protected-branch-approvals" className={viewStyles['protections-section-protected-branch-approvals-field']} type="number" min={0} max={100} step={1}
            value={requiredApprovals} onChange={(e) => setRequiredApprovals(e.target.value)} required />
        </div>
        {requireCodeowners && <p className="supporting-caption">{t('repoSettings.needOwners')}</p>}
        {error && <div className="validation-message">{error}</div>}
        <div className={viewStyles['protections-section-row-spaced']}>
          {editing && <Button variant="outline" color="neutral" size="small" type="button" onClick={resetProtectionForm}>{t('common.cancel')}</Button>}
          <Button variant="solid" size="small" type="submit" disabled={!pattern.trim()}>{editing ? t('repoSettings.saveRule') : t('repoSettings.addRule')}</Button>
        </div>
      </form>
      <ul className={viewStyles.settingsList}>
        {list.length === 0 ? (
          <li className={viewStyles['collabs-section-detail']}>{t('repoSettings.emptyBranches')}</li>
        ) : (
          list.map((p) => (
            <li key={p.id} className={viewStyles['collabs-section-toolbar']}>
              <div className="inline-controls-spaced">
                <span className="code-copy">{p.pattern}</span>
                <span className="quiet-caption">
                  {[(p.require_pr || p.require_codeowner_review) && t('repoSettings.hasPR'), p.block_force_push && t('repoSettings.noForce'),
                    (p.block_deletion || p.require_codeowner_review) && t('repoSettings.noDelete'), p.require_codeowner_review && t('repoSettings.hasOwner'),
                    p.required_approvals > 0 && t('branch_protection.minimum', { count: p.required_approvals })].filter(Boolean).join(' · ')}
                </span>
              </div>
              <div className={viewStyles['protections-section-row-dense']}>
                <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => editProtection(p)}>{t('common.edit')}</Button>
                <Button variant="ghost" color="neutral" size="small"
                className={viewStyles['collabs-section-action']}
                onClick={async () => {
                  if (!(await confirm(t('repoSettings.removeProtection', { name: p.pattern })))) return
                  await Protections.remove(owner, name, p.id)
                  refresh()
                }}
                >
                  {t('repoSettings.remove')}
                </Button>
              </div>
            </li>
          ))
        )}
      </ul>
    </section>
  )
}

function TagProtectionsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const [rules, setRules] = useState<TagProtection[] | null>(null)
  const [error, setError] = useState('')
  const [pattern, setPattern] = useState('')
  const [access, setAccess] = useState<TagCreateAccess>('administrators')
  const [busy, setBusy] = useState(false)

  async function refresh() {
    try {
      setRules(await TagProtections.list(owner, name))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }

  useEffect(() => {
    setRules(null)
    setError('')
    void refresh()
  }, [owner, name])

  async function save(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    setBusy(true)
    setError('')
    try {
      await TagProtections.save(owner, name, pattern.trim(), access)
      setPattern('')
      await refresh()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  async function remove(rule: TagProtection) {
    if (!(await confirm(t('tags.remove_rule', { pattern: rule.pattern })))) return
    setBusy(true)
    setError('')
    try {
      await TagProtections.remove(owner, name, rule.id)
      await refresh()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section aria-label={t('tags.protection')}>
      <h2>{t('tags.protection')}</h2>
      {error && <div role="alert" className="validation-message">{error}</div>}
      {rules === null && !error && <p className="supporting-copy">{t('common.loading')}</p>}
      {error && rules === null && <TextLink asChild><Link to="../branches?tab=tags">{t('tags.view')}</Link></TextLink>}
      {rules && (
        <>
          <form onSubmit={save} className={viewStyles['tag-protections-section-form']}>
            <label className={viewStyles['tag-protections-section-field-label']}>
              <span className="label">{t('tags.pattern')}</span>
              <Input className={viewStyles['field']} placeholder="release/*" value={pattern}
                onChange={(e) => setPattern(e.target.value)} required disabled={busy} />
            </label>
            <label className={viewStyles['tag-protections-section-field-label']}>
              <span className="label">{t('tags.allowed_to_create')}</span>
              <Select size="small" value={access} onChange={(value) => setAccess(value as TagCreateAccess)} disabled={busy}>
                <SelectItem value="administrators">{t('tags.access.administrators')}</SelectItem>
                <SelectItem value="writers">{t('tags.access.writers')}</SelectItem>
                <SelectItem value="nobody">{t('tags.access.nobody')}</SelectItem>
              </Select>
            </label>
            <Button type="submit" variant="solid" size="small" disabled={busy || !pattern.trim()}>{t('common.save')}</Button>
            <TextLink asChild><Link to="../branches?tab=tags">{t('tags.view')}</Link></TextLink>
          </form>
          {rules.length > 0 && (
            <ul className={viewStyles.settingsList}>
              {rules.map((rule) => (
                <li key={rule.id} className={viewStyles['tag-protections-section-toolbar-spaced']}>
                  <div className={viewStyles['tag-protections-section-row']}>
                    <code>{rule.pattern}</code>
                    <span className="supporting-caption">{t(`tags.access.${rule.allowed_to_create}`)}</span>
                  </div>
                  <Button variant="ghost" color="neutral" size="small" className="validation-caption" onClick={() => void remove(rule)} disabled={busy}>
                    {t('common.delete')}
                  </Button>
                </li>
              ))}
            </ul>
          )}
        </>
      )}
    </section>
  )
}

function ArchiveSection({ owner, name, repo, onChange }: { owner: string; name: string; repo: Repo; onChange: (r: Repo) => void }) {
  const t = useT(repoSettingsCopy)
  const [busy, setBusy] = useState(false)
  async function toggle() {
    setBusy(true)
    try {
      const r = await FileOps.archive(owner, name, !repo.is_archived)
      onChange(r)
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <section aria-labelledby="repository-archive-heading">
      <h2 id="repository-archive-heading">{t('repoSettings.archive')}</h2>
      <div className={viewStyles['archive-section-toolbar']}>
        <div>
          <div className={viewStyles['detail']}>
            {repo.is_archived ? t('repoSettings.archived') : t('repoSettings.archiveRepo')}
          </div>
          <div className={viewStyles['detail-compact']}>
            {t('repoSettings.archiveDetails')}
          </div>
        </div>
        <Button variant="outline" color="neutral" size="small" onClick={toggle} disabled={busy}>
          {repo.is_archived ? t('repoSettings.unarchive') : t('repoSettings.archive')}
        </Button>
      </div>
    </section>
  )
}

function TransferSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const navigate = useNavigate()
  const [orgs, setOrgs] = useState<Org[]>([])
  const [target, setTarget] = useState('')
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    OrgsApi.mine().then(setOrgs).catch(() => setOrgs([]))
  }, [])

  async function submit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    if (confirm !== `${owner}/${name}`) {
      setError(t('repoSettings.confirmTransfer', { repo: `${owner}/${name}` }))
      return
    }
    if (!target.trim()) {
      setError(t('repoSettings.pickOwner'))
      return
    }
    setBusy(true)
    try {
      const r = await RepoTransfer.transfer(owner, name, target.trim())
      navigate(`/${r.owner}/${r.name}/settings`, { replace: true })
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section aria-labelledby="repository-transfer-heading">
      <h2 id="repository-transfer-heading">{t('repoSettings.transferTitle')}</h2>
      <form onSubmit={submit} className={viewStyles['transfer-section-form']}>
        <p className="supporting-copy">
          {t('repoSettings.transferHelp')}
        </p>
        <div className={viewStyles['transfer-section-grid']}>
          <div>
            <label htmlFor="transfer-target" className="label">{t('repoSettings.owner')}</label>
            <AutoComplete
              value={target}
              onChange={setTarget}
              options={orgs.map((o) => ({ label: o.name, value: o.name }))}
              inputProps={{
                id: 'transfer-target',
                className: viewStyles['field'],
                placeholder: t('repoSettings.ownerPlaceholder'),
                required: true,
              }}
            />
            {orgs.length > 0 && (
              <div className={viewStyles['transfer-section-detail']}>
                {t('repoSettings.yourOrgs', { names: orgs.map((o) => o.name).join(', ') })}
              </div>
            )}
          </div>
          <div>
            <label htmlFor="confirm-transfer" className="label">{t('repoSettings.confirmTransfer', { repo: `${owner}/${name}` })}</label>
            <Input
              id="confirm-transfer"
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              className={viewStyles['field']}
              required
            />
          </div>
        </div>
        {error && <div className="validation-message">{error}</div>}
        <div className={viewStyles['content']}>
          <Button variant="outline" color="neutral" size="small" type="submit" className={viewStyles['transfer-section-action']} disabled={busy}>
            {busy ? t('repoSettings.transferring') : t('repoSettings.transfer')}
          </Button>
        </div>
      </form>
    </section>
  )
}

function WebhooksSection({ owner, name }: { owner: string; name: string }) {
  const t = useT(repoSettingsCopy)
  const [list, setList] = useState<Webhook[]>([])
  const [url, setUrl] = useState('')
  const [secret, setSecret] = useState('')
  const [events, setEvents] = useState('push,pr,issue,pipeline')
  const [transformer, setTransformer] = useState<WebhookTransformer>('raw')
  const [error, setError] = useState<string | null>(null)

  async function refresh() {
    try {
      setList((await Webhooks.list(owner, name)) ?? [])
    } catch {}
  }
  useEffect(() => {
    refresh()
  }, [owner, name])

  async function handleAdd(e: FormEvent) {
    e.preventDefault()
    setError(null)
    try {
      await Webhooks.create(owner, name, { url: url.trim(), secret: secret.trim(), events, transformer })
      setUrl('')
      setSecret('')
      setTransformer('raw')
      refresh()
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    }
  }

  return (
    <section aria-labelledby="repository-webhook-heading">
      <h2 id="repository-webhook-heading">{t('repoSettings.webhooks')}</h2>
      <form onSubmit={handleAdd} className={viewStyles['protections-section-form']}>
        <div>
          <label htmlFor="webhook-url" className="label">{t('repoSettings.webhookURL')}</label>
          <Input id="webhook-url" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://example.com/hook" required />
        </div>
        <div className={viewStyles['webhooks-section-grid']}>
          <div>
            <label htmlFor="webhook-secret" className="label">{t('repoSettings.webhookSecret')}</label>
            <Input id="webhook-secret" value={secret} onChange={(e) => setSecret(e.target.value)} className={viewStyles['field']} />
          </div>
          <div>
            <label htmlFor="webhook-events" className="label">{t('repoSettings.events')}</label>
            <Input id="webhook-events" value={events} onChange={(e) => setEvents(e.target.value)} className={viewStyles['field']} />
          </div>
        </div>
        <div>
          <label htmlFor="webhook-transformer" className="label">{t('webhook.transformer')}</label>
          <Select id="webhook-transformer" size="small" value={transformer} onChange={(value) => setTransformer(value as WebhookTransformer)}>
            <SelectItem value="raw">{t('webhook.transformer.raw')}</SelectItem>
            <SelectItem value="slack">{t('webhook.transformer.slack')}</SelectItem>
            <SelectItem value="dingtalk">{t('webhook.transformer.dingtalk')}</SelectItem>
            <SelectItem value="feishu">{t('webhook.transformer.feishu')}</SelectItem>
          </Select>
          <div className={viewStyles['transfer-section-detail']}>{t('webhook.transformer.help')}</div>
        </div>
        {error && <div className="validation-message">{error}</div>}
        <div className={viewStyles['content']}>
          <Button variant="solid" size="small" type="submit" disabled={!url.trim()}>
            {t('repoSettings.addWebhook')}
          </Button>
        </div>
      </form>
      <ul className={viewStyles.settingsList}>
        {list.length === 0 ? (
          <li className={viewStyles['collabs-section-detail']}>{t('repoSettings.emptyWebhooks')}</li>
        ) : (
          list.map((w) => (
            <li key={w.id} className={viewStyles['webhooks-section-toolbar']}>
              <div className="flexible-content">
                <div className={viewStyles['webhooks-section-title']}>{w.url}</div>
                <div className={viewStyles['transfer-section-detail']}>
                  {w.events} · {(w.transformer || 'raw') !== 'raw' && <span className={viewStyles['webhooks-section-detail']}>{w.transformer}</span>}
                  {(w.transformer || 'raw') !== 'raw' && ' · '}
                  {t('app.status')} {w.last_status || '—'}
                  {w.last_at && <> · {new Date(w.last_at).toLocaleString()}</>}
                </div>
              </div>
              <Button variant="ghost" color="neutral" size="small"
                className={viewStyles['collabs-section-action']}
                onClick={async () => {
                  if (!(await confirm(t('repoSettings.delWebhook')))) return
                  await Webhooks.remove(owner, name, w.id)
                  refresh()
                }}
              >
                {t('common.delete')}
              </Button>
            </li>
          ))
        )}
      </ul>
    </section>
  )
}
