import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useParams } from 'react-router-dom'
import { ApiError, Orgs, type Org, type OrgMember, type Repo } from '../api'
import RelativeTime from '../components/RelativeTime'
import { toast } from '../components/Toast'
import UserPicker from '../components/UserPicker'
import { confirm } from '../components/Confirm'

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

export function OrgPage() {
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

  return (
    <div className="space-y-6">
      <header className="space-y-2">
        <div className="flex items-baseline gap-3">
          <h1 className="text-xl font-semibold">{data.org.name}</h1>
          <span className="text-[10px] uppercase tracking-wider text-fg-subtle border border-line rounded px-1.5 py-0.5">organization</span>
        </div>
        {data.org.description && <p className="text-sm text-fg-muted">{data.org.description}</p>}
        <div className="text-xs text-fg-subtle">Created <RelativeTime date={data.org.created_at} /></div>
      </header>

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
              <Link key={r.id} to={`/${r.owner}/${r.name}`} className="block p-3 row-hover">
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
