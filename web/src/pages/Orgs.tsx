import { Button, Card, Input, Select, SelectItem } from 'minerva-design'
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
import viewStyles from './Orgs.module.css'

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
    <form onSubmit={submit} className={viewStyles['new-org-page-form']}>
      <h1 className={viewStyles['new-org-page-heading']}>Create organization</h1>
      <div>
        <label className="label">Name</label>
        <Input value={name} onChange={(e) => setName(e.target.value)} className={viewStyles['new-org-page-field']} placeholder="acme" required pattern="[A-Za-z][\w-]*" />
        <div className={viewStyles['new-org-page-detail']}>Letters, digits, _ and -. Max 39 chars. Must not collide with existing user/org.</div>
      </div>
      <div>
        <label className="label">Description (optional)</label>
        <Input value={description} onChange={(e) => setDescription(e.target.value)}  />
      </div>
      {error && <div className="validation-message">{error}</div>}
      <div className={viewStyles['new-org-page-content']}>
        <Button variant="solid" size="small" type="submit"  disabled={submitting || !name.trim()}>{submitting ? 'Creating…' : 'Create'}</Button>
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

  if (error) return <div className="validation-message">{error}</div>
  if (!data) return <div className="quiet-copy">Loading…</div>
  const role = data.members.find((m) => m.username === user.username)?.role
  const showCapacity = !data.org.parent_id && (user.is_admin || role === 'owner' || role === 'admin')

  return (
    <div className={viewStyles['org-page-section']}>
      <header className={viewStyles['org-page-header']}>
        <div className={viewStyles['org-page-row']}>
          <h1 className={viewStyles['new-org-page-heading']}>{data.org.name}</h1>
          <span className={viewStyles['org-page-caption']}>organization</span>
        </div>
        {data.org.description && <p className="supporting-copy">{data.org.description}</p>}
        <div className="quiet-caption">Created <RelativeTime date={data.org.created_at} /></div>
        <Link className={`btn-ghost ${viewStyles['org-page-link']}`} to={`/packages?owner=${encodeURIComponent(data.org.name)}`}>{t('packages.title')}</Link>
      </header>

      {showCapacity && <CICapacityPanel key={data.org.id} name={data.org.name} editable={user.is_admin} />}
      {showCapacity && <OrgStoragePanel key={data.org.name} name={data.org.name} editable={user.is_admin} />}
      <GroupSecretProtectionPanel key={data.org.id} name={data.org.name} />
      <GroupMergeApprovalPanel key={`approvals-${data.org.id}`} name={data.org.name} />

      <section className={viewStyles['org-page-header']}>
        <h2 className={viewStyles['org-page-subheading']}>Repositories ({data.repos.length})</h2>
        {data.repos.length === 0 ? (
          <Card padding="none" className={viewStyles['org-page-detail']}>
            No repos in this org yet.
            <div className={viewStyles['org-page-detail-compact']}>
              Create one from <Link to="/repos" className={viewStyles['org-page-link-2']}>Repositories</Link> with owner = <code className={viewStyles['new-org-page-field']}>{data.org.name}</code>.
            </div>
          </Card>
        ) : (
          <Card padding="none" className="rows">
            {data.repos.map((r) => (
              <Link key={r.id} to={`/${encodeURIComponent(r.owner)}/${r.name}`} className={`row-hover ${viewStyles['org-page-link-3']}`}>
                <span className={viewStyles['org-page-detail-2']}>{r.owner}/<span className={viewStyles['org-page-link-2']}>{r.name}</span></span>
                {r.description && <div className={viewStyles['org-page-detail-small']}>{r.description}</div>}
              </Link>
            ))}
          </Card>
        )}
      </section>

      <section className={viewStyles['org-page-header']}>
        <div className={viewStyles['org-page-split']}>
          <h2 className={viewStyles['org-page-subheading']}>Members ({data.members.length})</h2>
          <Button variant="ghost" color="neutral" size="small" className={viewStyles['org-page-link']} onClick={() => setShowInvite((v) => !v)}>{showInvite ? 'Cancel' : '+ Add member'}</Button>
        </div>
        {showInvite && (
          <form onSubmit={invite} className={`panel ${viewStyles['org-page-form']}`}>
            <div className={viewStyles['org-page-content']}><label className="label">Username</label><UserPicker value={inviteUsername} onChange={setInviteUsername} /></div>
            <div><label className="label">Role</label>
              <Select size="small" value={inviteRole} onChange={(value) => setInviteRole(value as 'owner' | 'admin' | 'member')} >
                <SelectItem value="member">Member</SelectItem>
                <SelectItem value="admin">Admin</SelectItem>
                <SelectItem value="owner">Owner</SelectItem>
              </Select>
            </div>
            <Button variant="solid" size="small" type="submit" >Add</Button>
          </form>
        )}
        <Card padding="none" className="rows">
          {data.members.map((m) => (
            <div key={m.username} className={viewStyles['org-page-toolbar']}>
              <div>
                <Link to={`/users/${m.username}`} className={viewStyles['org-page-link-4']}>{m.username}</Link>
                <span className={viewStyles['org-page-caption-muted']}>{m.role}</span>
              </div>
              <Button variant="ghost" color="neutral" size="small" onClick={async () => { if (await confirm(`Remove ${m.username}?`)) { try { await Orgs.removeMember(name, m.username); refresh() } catch (e) { toast.error(e instanceof Error ? e.message : String(e)) } } }} className="validation-caption">Remove</Button>
            </div>
          ))}
        </Card>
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
    <Card as="section" padding="none" className={viewStyles['group-merge-approval-panel-title-section']} aria-label={t('group_approvals.title')}>
      <h2 className={viewStyles['group-merge-approval-panel-subheading']}>{t('group_approvals.title')}</h2>
      <p className="supporting-copy">{t('group_approvals.description')}</p>
      {error && <p className="validation-message" role="alert">{error}</p>}
      {policy?.editable && (
        <form className={viewStyles['group-merge-approval-panel-form']} onSubmit={(e) => {
          e.preventDefault()
          void update(branch.trim(), Number(minimum))
        }}>
          <label>
            <span className="label">{t('group_approvals.branch')}</span>
            <Input className={viewStyles['new-org-page-field']} value={branch} onChange={(e) => setBranch(e.target.value)}
              placeholder={t('group_approvals.default_branch')} disabled={busy} />
          </label>
          <label>
            <span className="label">{t('group_approvals.minimum')}</span>
            <Input className={viewStyles['group-merge-approval-panel-field']} type="number" min={1} max={100} required value={minimum}
              onChange={(e) => setMinimum(e.target.value)} disabled={busy} />
          </label>
          <Button variant="solid" size="small"  type="submit" disabled={busy}>{t('common.save')}</Button>
        </form>
      )}
      {policy && (policy.rules.length ? (
        <ul className={`rows ${viewStyles['group-merge-approval-panel-list']}`}>
          {policy.rules.map((rule) => (
            <li key={`${rule.group_id}/${rule.branch}`} className={viewStyles['group-merge-approval-panel-toolbar']}>
              <span>
                <strong className={rule.branch ? viewStyles['new-org-page-field'] : ''}>{rule.branch || t('group_approvals.default_branch')}</strong>
                <span className={viewStyles['group-merge-approval-panel-caption']}>{t('group_approvals.floor', { count: rule.required_approvals })}</span>
              </span>
              {rule.group_id !== policy.group_id ? (
                <Link className="link" to={`/orgs/${encodeURIComponent(rule.group)}`}>
                  {t('group_approvals.inherited', { group: rule.group })}
                </Link>
              ) : policy.editable && (
                <Button variant="ghost" color="neutral" size="small" className={viewStyles['org-page-link']} type="button" disabled={busy} onClick={() => update(rule.branch, 0)}>
                  {t('group_approvals.remove')}
                </Button>
              )}
            </li>
          ))}
        </ul>
      ) : <p className="supporting-copy">{t('group_approvals.empty')}</p>)}
    </Card>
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
    <Card as="section" padding="none" className={viewStyles['group-merge-approval-panel-title-section']} aria-label={t('secret_protection.group_title')}>
      <h2 className={viewStyles['group-merge-approval-panel-subheading']}>{t('secret_protection.group_title')}</h2>
      {error && <p className="validation-message" role="alert">{error}</p>}
      {policy && (
        <>
          <p className="supporting-copy">{t('secret_protection.group_description')}</p>
          <SecretProtectionStatus policy={policy} />
          {policy.editable && (
            <form onSubmit={save} className={viewStyles['group-merge-approval-panel-form']}>
              <label className={viewStyles['group-secret-protection-panel-field-label']}>
                <span className="label">{t('secret_protection.group_mode')}</span>
                <Select size="small"  value={mode} disabled={busy} onChange={(value) => setMode(value as SecretProtectionMode)}>
                  {secretProtectionModes.map((value) => <SelectItem key={value} value={value}>{t(`secret_protection.mode.${value}`)}</SelectItem>)}
                </Select>
              </label>
              <Button variant="solid" size="small" type="submit"  disabled={busy || policy.mode === mode}>{t('common.save')}</Button>
            </form>
          )}
          {subgroups.length > 0 && (
            <div className={viewStyles['org-page-header']}>
              <h3 className={viewStyles['group-secret-protection-panel-group-heading']}>{t('secret_protection.subgroups')}</h3>
              <ul className={viewStyles['group-secret-protection-panel-list']}>
                {subgroups.map((group) => (
                  <li key={group.id}><Link className="accent-link" to={`/orgs/${encodeURIComponent(group.name)}`}>{group.name}</Link></li>
                ))}
              </ul>
            </div>
          )}
        </>
      )}
    </Card>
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
    <Card as="section" padding="none" aria-label={t('org.ci_capacity')} className={viewStyles['ci-capacity-panel-ci-capacity-section']}>
      <div className={viewStyles['ci-capacity-panel-toolbar']}>
        <h2 className={viewStyles['ci-capacity-panel-subheading']}>{t('org.ci_capacity')}</h2>
        <Button variant="ghost" color="neutral" size="small" type="button" className={viewStyles['org-page-link']} disabled={busy} onClick={() => setReload((value) => value + 1)}>{t('common.refresh')}</Button>
      </div>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {!capacity && busy && <p role="status" className="quiet-copy">{t('common.loading')}</p>}
      {capacity && (
        <>
          <dl className={viewStyles['ci-capacity-panel-dl']}>
            <div><dt className="muted-copy">{t('org.ci_reserved')}</dt><dd>{capacity.reserved_pipelines} / {capacity.pipeline_limit}</dd></div>
            <div><dt className="muted-copy">{t('org.ci_queued')}</dt><dd>{capacity.queued_pipelines}</dd></div>
            <div><dt className="muted-copy">{t('org.ci_runner_running')}</dt><dd>{capacity.running_runner_jobs} / {capacity.runner_job_limit}</dd></div>
            <div><dt className="muted-copy">{t('org.ci_runner_queued')}</dt><dd>{capacity.queued_runner_jobs}</dd></div>
          </dl>
          {editable && (
            <form key={`${capacity.pipeline_limit}:${capacity.runner_job_limit}`} onSubmit={saveLimits} className={viewStyles['group-merge-approval-panel-form']}>
              <label className={viewStyles['ci-capacity-panel-field-label']}>
                <span className="label">{t('org.ci_pipeline_limit')}</span>
                <Input  type="number" min={1} max={1024} name="pipeline_limit" defaultValue={capacity.pipeline_limit} required disabled={busy} />
              </label>
              <label className={viewStyles['ci-capacity-panel-field-label']}>
                <span className="label">{t('org.ci_runner_limit')}</span>
                <Input  type="number" min={1} max={4096} name="runner_job_limit" defaultValue={capacity.runner_job_limit} required disabled={busy} />
              </label>
              <Button variant="solid" size="small"  type="submit" disabled={busy}>{t('common.save')}</Button>
            </form>
          )}
        </>
      )}
    </Card>
  )
}
