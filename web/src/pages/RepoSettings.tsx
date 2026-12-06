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
import PushMirrorSettings from '../components/PushMirrorSettings'
import { confirm } from '../components/Confirm'
import { useT } from '../i18n'

export default function RepoSettings() {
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
      setError(e instanceof ApiError ? e.message : 'Save failed')
    }
  }

  async function handleDelete() {
    if (!(await confirm(`Delete ${owner}/${name}? This removes all data and the on-disk git repo. Cannot be undone.`))) return
    if (prompt(`Type ${name} to confirm`) !== name) return
    try {
      await RepoApi.remove(owner, name)
      navigate('/repos')
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Delete failed')
    }
  }

  return (
    <div className="space-y-10">
      <section className="space-y-4">
        <h2 className="text-lg font-semibold">General</h2>
        <form onSubmit={handleSave} className="panel p-5 space-y-4">
          <div>
            <label className="label">Description</label>
            <input value={description} onChange={(e) => setDescription(e.target.value)} className="input" />
          </div>
          <div>
            <label className="label">Default branch</label>
            <input value={defaultBranch} onChange={(e) => setDefaultBranch(e.target.value)} className="input font-mono" />
          </div>
          <div>
            <label className="label">Visibility</label>
            <select
              value={isPrivate ? 'private' : 'public'}
              onChange={(e) => setIsPrivate(e.target.value === 'private')}
              className="input"
            >
              <option value="private">Private</option>
              <option value="public">Public</option>
            </select>
          </div>
          {error && (
            <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">{error}</div>
          )}
          <div className="flex justify-end">
            <button type="submit" className="btn-primary">
              Save
            </button>
          </div>
        </form>
      </section>

      <CollabsSection owner={owner} name={name} />
      <LabelsSection owner={owner} name={name} />
      <SecretsSection owner={owner} name={name} />
      <SecretProtectionSettings key={JSON.stringify([owner, name])} owner={owner} name={name} />
      <ProtectionsSection owner={owner} name={name} />
      <MergeQueueSettings owner={owner} name={name} defaultBranch={repo.default_branch} />
      <TagProtectionsSection owner={owner} name={name} />
      <PushMirrorSettings key={repo.id} owner={owner} name={name} archived={repo.is_archived} />
      <WebhooksSection owner={owner} name={name} />
      <ArchiveSection owner={owner} name={name} repo={repo} onChange={(r) => setRepo(r)} />
      <TransferSection owner={owner} name={name} />

      <section className="space-y-4">
        <h2 className="text-lg font-semibold text-red-400">Danger zone</h2>
        <div className="panel p-5 border-red-900/50 bg-red-950/10 flex items-center justify-between">
          <div>
            <div className="text-sm font-medium">Delete this repository</div>
            <div className="text-xs text-fg-muted mt-1">
              Removes all git data, PRs, issues, pipelines, webhooks, and collaborators.
            </div>
          </div>
          <button onClick={handleDelete} className="btn-secondary text-red-400 border-red-900/50">
            Delete
          </button>
        </div>
      </section>
    </div>
  )
}

function MergeQueueSettings({ owner, name, defaultBranch }: { owner: string; name: string; defaultBranch: string }) {
  const t = useT()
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
    <section className="space-y-4" aria-label={t('merge_queue.title')}>
      <h2 className="text-lg font-semibold">{t('merge_queue.title')}</h2>
      <p className="text-sm text-fg-muted">{t('merge_queue.requirement')}</p>
      {settings === null && !error && <p role="status" className="text-sm text-fg-muted">{t('common.loading')}</p>}
      {settings && (
        <form className="panel grid gap-3 p-5 sm:grid-cols-2 sm:items-end xl:grid-cols-[1fr_2fr_1fr_1fr_auto]" onSubmit={(e) => {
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
            <input className="input font-mono" value={branch} onChange={(e) => setBranch(e.target.value)} required />
          </label>
          <label>
            <span className="label">{t('merge_queue.workflow')}</span>
            <input className="input font-mono" value={workflow} onChange={(e) => setWorkflow(e.target.value)} required />
          </label>
          <label>
            <span className="label">{t('merge_queue.dependency_scan_job')}</span>
            <input className="input font-mono" value={dependencyScanJob} onChange={(e) => setDependencyScanJob(e.target.value)} maxLength={128}
              placeholder={t('merge_queue.dependency_scan_job.placeholder')} />
          </label>
          <label>
            <span className="label">{t('merge_queue.sast_scan_job')}</span>
            <input className="input font-mono" value={sastScanJob} onChange={(e) => setSASTScanJob(e.target.value)} maxLength={128}
              placeholder={t('merge_queue.dependency_scan_job.placeholder')} />
          </label>
          <button className="btn-primary justify-self-start" type="submit" disabled={busy || !branch.trim() || !workflow.trim()}>{t('common.save')}</button>
        </form>
      )}
      {error && <p className="text-sm text-red-400" role="alert">{error}</p>}
      {settings && settings.length > 0 && (
        <ul className="panel rows">
          {settings.map((setting) => (
            <li className="flex flex-wrap items-center justify-between gap-3 p-3" key={setting.branch}>
              <div className="flex flex-wrap gap-3 font-mono text-sm">
                <span>{setting.branch}</span>
                <span className="text-fg-muted">{setting.workflow}</span>
                {setting.dependency_scan_job && (
                  <span className="text-fg-muted">{t('merge_queue.required_scan', { job: setting.dependency_scan_job })}</span>
                )}
                {setting.sast_scan_job && (
                  <span className="text-fg-muted">{t('merge_queue.required_sast', { job: setting.sast_scan_job })}</span>
                )}
              </div>
              <div className="flex items-center gap-2">
                <button className="btn-ghost" disabled={busy} onClick={() => edit(setting)} type="button">{t('merge_queue.edit')}</button>
                <button className="btn-ghost" disabled={busy} onClick={() => disable(setting)} type="button">{t('merge_queue.disable')}</button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}

function CollabsSection({ owner, name }: { owner: string; name: string }) {
  const [list, setList] = useState<Collaborator[]>([])
  const [username, setUsername] = useState('')
  const [perm, setPerm] = useState('write')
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
      setError(e instanceof ApiError ? e.message : 'Add failed')
    }
  }

  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">Collaborators</h2>
      <form onSubmit={handleAdd} className="panel p-5 flex gap-3 items-end">
        <div className="flex-1">
          <label className="label">Username</label>
          <UserPicker value={username} onChange={setUsername} />
        </div>
        <div>
          <label className="label">Permission</label>
          <select value={perm} onChange={(e) => setPerm(e.target.value)} className="input">
            <option value="read">Read</option>
            <option value="write">Write</option>
            <option value="admin">Admin</option>
          </select>
        </div>
        <button type="submit" className="btn-primary" disabled={!username.trim()}>
          Add
        </button>
      </form>
      {error && <div className="text-sm text-red-400">{error}</div>}
      <div className="panel rows">
        {list.length === 0 ? (
          <div className="p-4 text-sm text-fg-subtle">No collaborators (only the owner has access).</div>
        ) : (
          list.map((c) => (
            <div key={c.user_id} className="p-3 flex items-center justify-between">
              <div className="text-sm">
                <strong className="text-fg">{c.username}</strong>{' '}
                <span className="text-fg-muted text-xs ml-2">{c.perm}</span>
              </div>
              <button
                className="btn-ghost text-red-400"
                onClick={async () => {
                  if (!(await confirm(`Remove ${c.username}?`))) return
                  await Collabs.remove(owner, name, c.user_id)
                  refresh()
                }}
              >
                Remove
              </button>
            </div>
          ))
        )}
      </div>
    </section>
  )
}

function LabelsSection({ owner, name }: { owner: string; name: string }) {
  const [list, setList] = useState<Label[]>([])
  const [n, setN] = useState('')
  const [c, setC] = useState('#7aa2ff')
  const [d, setD] = useState('')
  async function refresh() { setList((await Labels.list(owner, name)) ?? []) }
  useEffect(() => { refresh() }, [owner, name])
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">Labels</h2>
      <form onSubmit={async (e) => { e.preventDefault(); await Labels.create(owner, name, { name: n, color: c, description: d }); setN(''); setD(''); refresh() }} className="panel p-4 flex items-end gap-2">
        <div className="flex-1"><label className="label">Name</label><input value={n} onChange={(e) => setN(e.target.value)} className="input" required /></div>
        <div><label className="label">Color</label><input value={c} onChange={(e) => setC(e.target.value)} type="color" className="input w-16 h-9 p-1" /></div>
        <div className="flex-1"><label className="label">Description</label><input value={d} onChange={(e) => setD(e.target.value)} className="input" /></div>
        <button type="submit" className="btn-primary" disabled={!n.trim()}>Create</button>
      </form>
      <div className="panel rows">
        {list.length === 0 ? <div className="p-4 text-sm text-fg-subtle">No labels.</div> : list.map((l) => (
          <div key={l.id} className="p-3 flex items-center justify-between">
            <div className="flex items-center gap-2">
              <span style={{ backgroundColor: l.color + '33', color: l.color, border: `1px solid ${l.color}66` }} className="px-2 py-0.5 rounded text-xs font-medium">{l.name}</span>
              {l.description && <span className="text-xs text-fg-muted">{l.description}</span>}
            </div>
            <button onClick={async () => { if (await confirm(`Delete label "${l.name}"?`)) { await Labels.remove(owner, name, l.id); refresh() } }} className="btn-ghost text-red-400 text-xs">Delete</button>
          </div>
        ))}
      </div>
    </section>
  )
}

function SecretsSection({ owner, name }: { owner: string; name: string }) {
  const [list, setList] = useState<Secret[]>([])
  const [n, setN] = useState('')
  const [v, setV] = useState('')
  const [error, setError] = useState<string | null>(null)
  async function refresh() {
    try { setList((await Secrets.list(owner, name)) ?? []) } catch (e) { setError(e instanceof ApiError ? e.message : 'Failed') }
  }
  useEffect(() => { refresh() }, [owner, name])
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">CI secrets</h2>
      <p className="text-sm text-fg-muted">Encrypted at rest. Reference in <code className="font-mono text-xs">.forge/workflow.yaml</code> as <code className="font-mono text-xs">${"${{ secrets.NAME }}"}</code>.</p>
      <form onSubmit={async (e) => { e.preventDefault(); setError(null); try { await Secrets.put(owner, name, n, v); setN(''); setV(''); refresh() } catch (e) { setError(e instanceof ApiError ? e.message : 'Failed') } }} className="panel p-4 flex items-end gap-2">
        <div className="flex-1"><label className="label">Name (UPPER_SNAKE)</label><input value={n} onChange={(e) => setN(e.target.value.toUpperCase())} className="input font-mono" pattern="[A-Z0-9_]+" required /></div>
        <div className="flex-1"><label className="label">Value</label><input value={v} onChange={(e) => setV(e.target.value)} type="password" className="input font-mono" required /></div>
        <button type="submit" className="btn-primary">Save</button>
      </form>
      {error && <div className="text-sm text-red-400">{error}</div>}
      <div className="panel rows">
        {list.length === 0 ? <div className="p-4 text-sm text-fg-subtle">No secrets.</div> : list.map((s) => (
          <div key={s.id} className="p-3 flex items-center justify-between text-sm">
            <span className="font-mono">{s.name}</span>
            <div className="flex items-center gap-3">
              <span className="text-xs text-fg-subtle">updated {new Date(s.updated_at).toLocaleDateString()}</span>
              <button onClick={async () => { if (await confirm(`Delete secret ${s.name}?`)) { await Secrets.remove(owner, name, s.name); refresh() } }} className="btn-ghost text-red-400 text-xs">Delete</button>
            </div>
          </div>
        ))}
      </div>
    </section>
  )
}

function ProtectionsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT()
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
      setError(e instanceof ApiError ? e.message : 'Add failed')
    }
  }

  return (
    <section className="space-y-4" aria-labelledby="branch-protection-heading">
      <h2 className="text-lg font-semibold" id="branch-protection-heading">Branch protection</h2>
      <p className="text-sm text-fg-muted">
        Limit direct changes to matching branches and require approvals for paths listed in CODEOWNERS.
      </p>
      <form onSubmit={handleAdd} className="panel p-5 space-y-3">
        <div>
          <label className="label" htmlFor="protected-branch-pattern">Branch pattern (glob)</label>
          <input id="protected-branch-pattern" value={pattern} onChange={(e) => setPattern(e.target.value)} className="input font-mono" placeholder="main, release/*" required disabled={editing} />
        </div>
        <div className="flex flex-wrap gap-4 text-sm">
          <label className="flex items-center gap-2"><input type="checkbox" checked={requirePR || requireCodeowners || Number(requiredApprovals) > 0} disabled={requireCodeowners || Number(requiredApprovals) > 0} onChange={(e) => setRequirePR(e.target.checked)} /> Require pull request</label>
          <label className="flex items-center gap-2"><input type="checkbox" checked={blockForce} onChange={(e) => setBlockForce(e.target.checked)} /> Block force push</label>
          <label className="flex items-center gap-2"><input type="checkbox" checked={blockDel || requireCodeowners} disabled={requireCodeowners} onChange={(e) => setBlockDel(e.target.checked)} /> Block deletion</label>
          <label className="flex items-center gap-2"><input type="checkbox" checked={requireCodeowners} onChange={(e) => setRequireCodeowners(e.target.checked)} /> Require code owner approval</label>
        </div>
        <div>
          <label className="label" htmlFor="protected-branch-approvals">{t('branch_protection.required_approvals')}</label>
          <input id="protected-branch-approvals" className="input max-w-28" type="number" min={0} max={100} step={1}
            value={requiredApprovals} onChange={(e) => setRequiredApprovals(e.target.value)} required />
        </div>
        {requireCodeowners && <p className="text-xs text-fg-muted">Add a CODEOWNERS file to the target branch before enabling this rule.</p>}
        {error && <div className="text-sm text-red-400">{error}</div>}
        <div className="flex justify-end gap-2">
          {editing && <button type="button" className="btn-secondary" onClick={resetProtectionForm}>Cancel</button>}
          <button type="submit" className="btn-primary" disabled={!pattern.trim()}>{editing ? 'Save rule' : 'Add rule'}</button>
        </div>
      </form>
      <div className="panel rows">
        {list.length === 0 ? (
          <div className="p-4 text-sm text-fg-subtle">No protected branches.</div>
        ) : (
          list.map((p) => (
            <div key={p.id} className="p-3 flex items-center justify-between">
              <div className="flex items-center gap-3">
                <span className="font-mono text-sm">{p.pattern}</span>
                <span className="text-xs text-fg-subtle">
                  {[(p.require_pr || p.require_codeowner_review) && 'PR required', p.block_force_push && 'no force-push',
                    (p.block_deletion || p.require_codeowner_review) && 'no delete', p.require_codeowner_review && 'code owner approval',
                    p.required_approvals > 0 && t('branch_protection.minimum', { count: p.required_approvals })].filter(Boolean).join(' · ')}
                </span>
              </div>
              <div className="flex gap-1">
                <button type="button" className="btn-ghost text-xs" onClick={() => editProtection(p)}>Edit</button>
                <button
                className="btn-ghost text-red-400"
                onClick={async () => {
                  if (!(await confirm(`Remove protection for ${p.pattern}?`))) return
                  await Protections.remove(owner, name, p.id)
                  refresh()
                }}
                >
                  Remove
                </button>
              </div>
            </div>
          ))
        )}
      </div>
    </section>
  )
}

function TagProtectionsSection({ owner, name }: { owner: string; name: string }) {
  const t = useT()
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
    <section aria-label={t('tags.protection')} className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="text-lg font-semibold">{t('tags.protection')}</h2>
        <Link className="btn-ghost text-sm" to="../branches?tab=tags">{t('tags.view')}</Link>
      </div>
      {error && <div role="alert" className="text-sm text-red-400">{error}</div>}
      {rules === null && !error && <p className="text-sm text-fg-muted">{t('common.loading')}</p>}
      {rules && (
        <>
          <form onSubmit={save} className="panel flex flex-wrap items-end gap-3 p-4">
            <label className="space-y-1">
              <span className="label">{t('tags.pattern')}</span>
              <input className="input font-mono" placeholder="release/*" value={pattern}
                onChange={(e) => setPattern(e.target.value)} required disabled={busy} />
            </label>
            <label className="space-y-1">
              <span className="label">{t('tags.allowed_to_create')}</span>
              <select className="input" value={access} onChange={(e) => setAccess(e.target.value as TagCreateAccess)} disabled={busy}>
                <option value="administrators">{t('tags.access.administrators')}</option>
                <option value="writers">{t('tags.access.writers')}</option>
                <option value="nobody">{t('tags.access.nobody')}</option>
              </select>
            </label>
            <button className="btn-primary" disabled={busy || !pattern.trim()}>{t('common.save')}</button>
          </form>
          {rules.length > 0 && (
            <ul className="panel rows">
              {rules.map((rule) => (
                <li key={rule.id} className="flex flex-wrap items-center justify-between gap-2 p-3">
                  <div className="flex flex-wrap items-center gap-3">
                    <code className="text-sm">{rule.pattern}</code>
                    <span className="text-xs text-fg-muted">{t(`tags.access.${rule.allowed_to_create}`)}</span>
                  </div>
                  <button className="btn-ghost text-xs text-red-400" onClick={() => void remove(rule)} disabled={busy}>
                    {t('common.delete')}
                  </button>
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
  const [busy, setBusy] = useState(false)
  async function toggle() {
    setBusy(true)
    try {
      const r = await FileOps.archive(owner, name, !repo.is_archived)
      onChange(r)
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally {
      setBusy(false)
    }
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">Archive</h2>
      <div className="panel p-5 flex items-center justify-between">
        <div>
          <div className="text-sm font-medium">
            {repo.is_archived ? 'This repository is archived (read-only).' : 'Archive this repository'}
          </div>
          <div className="text-xs text-fg-muted mt-1">
            Archiving makes the repository read-only: no pushes, no PR merges, no issue/PR creation.
          </div>
        </div>
        <button onClick={toggle} className="btn-secondary" disabled={busy}>
          {repo.is_archived ? 'Unarchive' : 'Archive'}
        </button>
      </div>
    </section>
  )
}

function TransferSection({ owner, name }: { owner: string; name: string }) {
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
      setError(`Type "${owner}/${name}" exactly to confirm`)
      return
    }
    if (!target.trim()) {
      setError('Pick a destination namespace')
      return
    }
    setBusy(true)
    try {
      const r = await RepoTransfer.transfer(owner, name, target.trim())
      navigate(`/${r.owner}/${r.name}/settings`, { replace: true })
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Transfer failed')
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">Transfer ownership</h2>
      <form onSubmit={submit} className="panel p-5 space-y-3 border-amber-900/40 bg-amber-950/10">
        <p className="text-sm text-fg-muted">
          Move this repo to another user or to one of your organizations. The on-disk path
          changes to <code className="font-mono text-xs">&lt;new-owner&gt;/{name}.git</code>;
          existing clone URLs will need to be updated.
        </p>
        <div className="grid grid-cols-2 gap-3">
          <div>
            <label className="label">New owner (username or org)</label>
            <input
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              className="input font-mono"
              placeholder="username or org-name"
              list="transfer-orgs"
              required
            />
            <datalist id="transfer-orgs">
              {orgs.map((o) => <option key={o.id} value={o.name} />)}
            </datalist>
            {orgs.length > 0 && (
              <div className="text-[11px] text-fg-subtle mt-1">
                Your orgs: {orgs.map((o) => o.name).join(', ')}
              </div>
            )}
          </div>
          <div>
            <label className="label">Type <span className="font-mono text-fg">{owner}/{name}</span> to confirm</label>
            <input
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              className="input font-mono"
              required
            />
          </div>
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        <div className="flex justify-end">
          <button type="submit" className="btn-secondary text-amber-400 border-amber-900/50" disabled={busy}>
            {busy ? 'Transferring…' : 'Transfer'}
          </button>
        </div>
      </form>
    </section>
  )
}

function WebhooksSection({ owner, name }: { owner: string; name: string }) {
  const t = useT()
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
      setError(e instanceof ApiError ? e.message : 'Add failed')
    }
  }

  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">Webhooks</h2>
      <form onSubmit={handleAdd} className="panel p-5 space-y-3">
        <div>
          <label className="label">Payload URL</label>
          <input value={url} onChange={(e) => setUrl(e.target.value)} className="input" placeholder="https://example.com/hook" required />
        </div>
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div>
            <label className="label">Secret (optional)</label>
            <input value={secret} onChange={(e) => setSecret(e.target.value)} className="input font-mono" />
          </div>
          <div>
            <label className="label">Events</label>
            <input value={events} onChange={(e) => setEvents(e.target.value)} className="input font-mono" />
          </div>
        </div>
        <div>
          <label className="label">{t('webhook.transformer')}</label>
          <select value={transformer} onChange={(e) => setTransformer(e.target.value as WebhookTransformer)} className="input">
            <option value="raw">{t('webhook.transformer.raw')}</option>
            <option value="slack">{t('webhook.transformer.slack')}</option>
            <option value="dingtalk">{t('webhook.transformer.dingtalk')}</option>
            <option value="feishu">{t('webhook.transformer.feishu')}</option>
          </select>
          <div className="text-[11px] text-fg-subtle mt-1">{t('webhook.transformer.help')}</div>
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        <div className="flex justify-end">
          <button type="submit" className="btn-primary" disabled={!url.trim()}>
            Add webhook
          </button>
        </div>
      </form>
      <div className="panel rows">
        {list.length === 0 ? (
          <div className="p-4 text-sm text-fg-subtle">No webhooks.</div>
        ) : (
          list.map((w) => (
            <div key={w.id} className="p-3 flex items-center justify-between gap-3">
              <div className="min-w-0 flex-1">
                <div className="text-sm font-mono truncate">{w.url}</div>
                <div className="text-[11px] text-fg-subtle mt-1">
                  {w.events} · {(w.transformer || 'raw') !== 'raw' && <span className="text-accent">{w.transformer}</span>}
                  {(w.transformer || 'raw') !== 'raw' && ' · '}
                  status {w.last_status || '—'}
                  {w.last_at && <> · {new Date(w.last_at).toLocaleString()}</>}
                </div>
              </div>
              <button
                className="btn-ghost text-red-400"
                onClick={async () => {
                  if (!(await confirm('Delete this webhook?'))) return
                  await Webhooks.remove(owner, name, w.id)
                  refresh()
                }}
              >
                Delete
              </button>
            </div>
          ))
        )}
      </div>
    </section>
  )
}
