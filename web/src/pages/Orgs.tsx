import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Orgs, secretProtectionModes, type GroupMergeApprovals, type Org, type OrgCICapacity, type OrgMember, type Repo, type SecretProtectionMode, type SecretProtectionPolicy, type User } from '../api'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import UserPicker from '../components/UserPicker'
import { confirm } from '../components/Confirm'
import { SecretProtectionStatus } from '../components/SecretProtectionSettings'
import { useT } from '../i18n'
import { OrgStoragePanel } from './OrgStorage'

export function NewOrgPage() {
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const navigate = useNavigate()
  async function submit(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const o = await Orgs.create(name.trim(), description.trim())
      navigate(`/orgs/${o.name}`)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Create failed')
      setSubmitting(false)
    }
  }
  return (
    <form onSubmit={submit} className="space-y-4 max-w-xl">
      <h1 className="text-xl font-semibold">Create organization</h1>
      <div>
        <label className="label">Name</label>
        <input value={name} onChange={(e) => setName(e.target.value)} className="input font-mono" placeholder="acme" required pattern="[A-Za-z][\w-]*" />
        <div className="text-[11px] text-fg-subtle mt-1">Letters, digits, _ and -. Max 39 chars. Must not collide with existing user/org.</div>
      </div>
      <div>
        <label className="label">Description (optional)</label>
        <input value={description} onChange={(e) => setDescription(e.target.value)} className="input" />
      </div>
      {error && <div className="text-sm text-red-400">{error}</div>}
      <div className="flex justify-end">
        <button type="submit" className="btn-primary" disabled={submitting || !name.trim()}>{submitting ? 'Creating…' : 'Create'}</button>
      </div>
    </form>
  )
}

export function OrgPage({ user }: { user: User }) {
  const t = useT()
  const { name = '' } = useParams<{ name: string }>()
  const [data, setData] = useState<{ org: Org; members: OrgMember[]; repos: Repo[] } | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [showInvite, setShowInvite] = useState(false)
  const [inviteUsername, setInviteUsername] = useState('')
  const [inviteRole, setInviteRole] = useState<'owner' | 'admin' | 'member'>('member')

  async function refresh() {
    try { setData(await Orgs.get(name)) } catch (e) { setError(e instanceof ApiError ? e.message : 'Failed') }
  }
  useEffect(() => { refresh() }, [name])

  async function invite(e: FormEvent) {
    e.preventDefault()
    try { await Orgs.addMember(name, inviteUsername.trim(), inviteRole); setInviteUsername(''); setShowInvite(false); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'invite failed') }
  }

  if (error) return <div className="text-sm text-red-400">{error}</div>
  if (!data) return <div className="text-sm text-fg-subtle">Loading…</div>
  const role = data.members.find((m) => m.username === user.username)?.role
  const showCapacity = !data.org.parent_id && (user.is_admin || role === 'owner' || role === 'admin')

  return (
    <div className="space-y-6">
      <header className="space-y-2">
        <div className="flex items-baseline gap-3">
          <h1 className="text-xl font-semibold">{data.org.name}</h1>
          <span className="text-[10px] uppercase tracking-wider text-fg-subtle border border-line rounded px-1.5 py-0.5">organization</span>
        </div>
        {data.org.description && <p className="text-sm text-fg-muted">{data.org.description}</p>}
        <div className="text-xs text-fg-subtle">Created <RelativeTime date={data.org.created_at} /></div>
        <Link className="btn-ghost text-xs" to={`/packages?owner=${encodeURIComponent(data.org.name)}`}>{t('packages.title')}</Link>
      </header>

      {showCapacity && <CICapacityPanel key={data.org.id} name={data.org.name} editable={user.is_admin} />}
      {showCapacity && <OrgStoragePanel key={data.org.name} name={data.org.name} editable={user.is_admin} />}
      <GroupSecretProtectionPanel key={data.org.id} name={data.org.name} />
      <GroupMergeApprovalPanel key={`approvals-${data.org.id}`} name={data.org.name} />

      <section className="space-y-2">
        <h2 className="text-sm font-medium text-fg-muted uppercase tracking-wider">Repositories ({data.repos.length})</h2>
        {data.repos.length === 0 ? (
          <div className="panel p-6 text-center text-sm text-fg-muted">
            No repos in this org yet.
            <div className="text-xs text-fg-subtle mt-2">
              Create one from <Link to="/repos" className="text-accent">Repositories</Link> with owner = <code className="font-mono">{data.org.name}</code>.
            </div>
          </div>
        ) : (
          <div className="panel rows">
            {data.repos.map((r) => (
              <Link key={r.id} to={`/${encodeURIComponent(r.owner)}/${r.name}`} className="block p-3 row-hover">
                <span className="font-medium text-fg">{r.owner}/<span className="text-accent">{r.name}</span></span>
                {r.description && <div className="text-sm text-fg-muted mt-0.5">{r.description}</div>}
              </Link>
            ))}
          </div>
        )}
      </section>

      <section className="space-y-2">
        <div className="flex items-baseline justify-between">
          <h2 className="text-sm font-medium text-fg-muted uppercase tracking-wider">Members ({data.members.length})</h2>
          <button className="btn-ghost text-xs" onClick={() => setShowInvite((v) => !v)}>{showInvite ? 'Cancel' : '+ Add member'}</button>
        </div>
        {showInvite && (
          <form onSubmit={invite} className="panel p-3 flex items-end gap-2">
            <div className="flex-1"><label className="label">Username</label><UserPicker value={inviteUsername} onChange={setInviteUsername} /></div>
            <div><label className="label">Role</label>
              <select value={inviteRole} onChange={(e) => setInviteRole(e.target.value as 'owner' | 'admin' | 'member')} className="input">
                <option value="member">Member</option>
                <option value="admin">Admin</option>
                <option value="owner">Owner</option>
              </select>
            </div>
            <button type="submit" className="btn-primary">Add</button>
          </form>
        )}
        <div className="panel rows">
          {data.members.map((m) => (
            <div key={m.username} className="p-3 flex items-center justify-between">
              <div>
                <Link to={`/users/${m.username}`} className="text-fg hover:text-accent">{m.username}</Link>
                <span className="ml-2 text-[10px] uppercase tracking-wider text-fg-subtle">{m.role}</span>
              </div>
              <button onClick={async () => { if (await confirm(`Remove ${m.username}?`)) { try { await Orgs.removeMember(name, m.username); refresh() } catch (e) { toast.error(e instanceof Error ? e.message : String(e)) } } }} className="btn-ghost text-red-400 text-xs">Remove</button>
            </div>
          ))}
        </div>
      </section>
    </div>
  )
}

function GroupMergeApprovalPanel({ name }: { name: string }) {
  const t = useT()
  const [policy, setPolicy] = useState<GroupMergeApprovals | null>(null)
  const [branch, setBranch] = useState('')
  const [minimum, setMinimum] = useState('1')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let active = true
    Orgs.mergeApprovals(name).then((result) => {
      if (active) setPolicy(result)
    }).catch((err: unknown) => {
      if (active && !(err instanceof ApiError && err.status === 403)) {
        setError(err instanceof ApiError ? err.message : t('common.failed'))
      }
    })
    return () => { active = false }
  }, [name, t])

  async function update(target: string, count: number) {
    setError('')
    setBusy(true)
    try {
      setPolicy(await Orgs.setMergeApproval(name, target, count))
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  if (!policy && !error) return null
  return (
    <section className="panel space-y-4 p-4" aria-label={t('group_approvals.title')}>
      <h2 className="text-lg font-semibold">{t('group_approvals.title')}</h2>
      <p className="text-sm text-fg-muted">{t('group_approvals.description')}</p>
      {error && <p className="text-sm text-red-400" role="alert">{error}</p>}
      {policy?.editable && (
        <form className="flex flex-wrap items-end gap-3" onSubmit={(e) => {
          e.preventDefault()
          void update(branch.trim(), Number(minimum))
        }}>
          <label>
            <span className="label">{t('group_approvals.branch')}</span>
            <input className="input font-mono" value={branch} onChange={(e) => setBranch(e.target.value)}
              placeholder={t('group_approvals.default_branch')} disabled={busy} />
          </label>
          <label>
            <span className="label">{t('group_approvals.minimum')}</span>
            <input className="input max-w-36" type="number" min={1} max={100} required value={minimum}
              onChange={(e) => setMinimum(e.target.value)} disabled={busy} />
          </label>
          <button className="btn-primary" type="submit" disabled={busy}>{t('common.save')}</button>
        </form>
      )}
      {policy && (policy.rules.length ? (
        <ul className="rows text-sm">
          {policy.rules.map((rule) => (
            <li key={`${rule.group_id}/${rule.branch}`} className="flex flex-wrap items-center justify-between gap-2 py-2">
              <span>
                <strong className={rule.branch ? 'font-mono' : ''}>{rule.branch || t('group_approvals.default_branch')}</strong>
                <span className="ml-2 text-fg-muted">{t('group_approvals.floor', { count: rule.required_approvals })}</span>
              </span>
              {rule.group_id !== policy.group_id ? (
                <Link className="link" to={`/orgs/${encodeURIComponent(rule.group)}`}>
                  {t('group_approvals.inherited', { group: rule.group })}
                </Link>
              ) : policy.editable && (
                <button className="btn-ghost text-xs" type="button" disabled={busy} onClick={() => update(rule.branch, 0)}>
                  {t('group_approvals.remove')}
                </button>
              )}
            </li>
          ))}
        </ul>
      ) : <p className="text-sm text-fg-muted">{t('group_approvals.empty')}</p>)}
    </section>
  )
}

function GroupSecretProtectionPanel({ name }: { name: string }) {
  const t = useT()
  const [policy, setPolicy] = useState<(SecretProtectionPolicy & { editable: boolean }) | null>(null)
  const [mode, setMode] = useState<SecretProtectionMode>('disabled')
  const [subgroups, setSubgroups] = useState<Org[]>([])
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    let active = true
    Orgs.secretProtection(name).then((next) => {
      if (!active) return
      setPolicy(next)
      setMode(next.mode)
      return Orgs.subgroups(name).then((groups) => {
        if (active) setSubgroups(groups)
      })
    }).catch((err: unknown) => {
      if (active && !(err instanceof ApiError && err.status === 403)) {
        setError(err instanceof ApiError ? err.message : t('common.failed'))
      }
    })
    return () => { active = false }
  }, [name, t])

  async function save(event: FormEvent) {
    event.preventDefault()
    setBusy(true)
    setError('')
    try {
      const next = await Orgs.setSecretProtection(name, mode)
      setPolicy(next)
      setMode(next.mode)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  if (!policy && !error) return null
  return (
    <section className="panel space-y-4 p-4" aria-label={t('secret_protection.group_title')}>
      <h2 className="text-lg font-semibold">{t('secret_protection.group_title')}</h2>
      {error && <p className="text-sm text-red-400" role="alert">{error}</p>}
      {policy && (
        <>
          <p className="text-sm text-fg-muted">{t('secret_protection.group_description')}</p>
          <SecretProtectionStatus policy={policy} />
          {policy.editable && (
            <form onSubmit={save} className="flex flex-wrap items-end gap-3">
              <label className="min-w-40">
                <span className="label">{t('secret_protection.group_mode')}</span>
                <select className="input" value={mode} disabled={busy} onChange={(e) => setMode(e.target.value as SecretProtectionMode)}>
                  {secretProtectionModes.map((value) => <option key={value} value={value}>{t(`secret_protection.mode.${value}`)}</option>)}
                </select>
              </label>
              <button type="submit" className="btn-primary" disabled={busy || policy.mode === mode}>{t('common.save')}</button>
            </form>
          )}
          {subgroups.length > 0 && (
            <div className="space-y-2">
              <h3 className="text-sm font-semibold">{t('secret_protection.subgroups')}</h3>
              <ul className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
                {subgroups.map((group) => (
                  <li key={group.id}><Link className="text-accent hover:underline" to={`/orgs/${encodeURIComponent(group.name)}`}>{group.name}</Link></li>
                ))}
              </ul>
            </div>
          )}
        </>
      )}
    </section>
  )
}

function CICapacityPanel({ name, editable }: { name: string; editable: boolean }) {
  const t = useT()
  const [capacity, setCapacity] = useState<OrgCICapacity | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(true)
  const [reload, setReload] = useState(0)

  useEffect(() => {
    let active = true
    setBusy(true)
    setError('')
    Orgs.ciCapacity(name).then((next) => {
      if (active) setCapacity(next)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : String(err))
    }).finally(() => {
      if (active) setBusy(false)
    })
    return () => { active = false }
  }, [name, reload])

  async function saveLimits(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    const form = new FormData(e.currentTarget)
    setBusy(true)
    setError('')
    try {
      await Orgs.setCILimits(name, {
        pipeline_limit: Number(form.get('pipeline_limit')),
        runner_job_limit: Number(form.get('runner_job_limit')),
      })
      setReload((value) => value + 1)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      setBusy(false)
    }
  }

  return (
    <section aria-label={t('org.ci_capacity')} className="panel space-y-3 p-4">
      <div className="flex items-center justify-between gap-3">
        <h2 className="text-sm font-medium text-fg">{t('org.ci_capacity')}</h2>
        <button type="button" className="btn-ghost text-xs" disabled={busy} onClick={() => setReload((value) => value + 1)}>{t('common.refresh')}</button>
      </div>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {!capacity && busy && <p role="status" className="text-sm text-fg-subtle">{t('common.loading')}</p>}
      {capacity && (
        <>
          <dl className="grid grid-cols-2 gap-3 sm:grid-cols-4 text-sm">
            <div><dt className="text-fg-muted">{t('org.ci_reserved')}</dt><dd>{capacity.reserved_pipelines} / {capacity.pipeline_limit}</dd></div>
            <div><dt className="text-fg-muted">{t('org.ci_queued')}</dt><dd>{capacity.queued_pipelines}</dd></div>
            <div><dt className="text-fg-muted">{t('org.ci_runner_running')}</dt><dd>{capacity.running_runner_jobs} / {capacity.runner_job_limit}</dd></div>
            <div><dt className="text-fg-muted">{t('org.ci_runner_queued')}</dt><dd>{capacity.queued_runner_jobs}</dd></div>
          </dl>
          {editable && (
            <form key={`${capacity.pipeline_limit}:${capacity.runner_job_limit}`} onSubmit={saveLimits} className="flex flex-wrap items-end gap-3">
              <label className="space-y-1">
                <span className="label">{t('org.ci_pipeline_limit')}</span>
                <input className="input" type="number" min={1} max={1024} name="pipeline_limit" defaultValue={capacity.pipeline_limit} required disabled={busy} />
              </label>
              <label className="space-y-1">
                <span className="label">{t('org.ci_runner_limit')}</span>
                <input className="input" type="number" min={1} max={4096} name="runner_job_limit" defaultValue={capacity.runner_job_limit} required disabled={busy} />
              </label>
              <button className="btn-primary" type="submit" disabled={busy}>{t('common.save')}</button>
            </form>
          )}
        </>
      )}
    </section>
  )
}
