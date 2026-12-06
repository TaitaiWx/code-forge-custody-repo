import { FormEvent, useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import {
  Admin,
  AdminTest,
  ApiError,
  Health,
  SystemAPI,
  type AdminActivity,
  type AdminCreateUserResp,
  type AdminUser,
  type BackupFile,
  type Repo,
  type RepoSize,
  type SystemConfig,
  type SystemQueues,
  type SystemServices,
  type SiteSettings,
  type SystemLog,
  type SystemStats,
} from '../api'
import RelativeTime from '../components/RelativeTime'
import { useT } from '../i18n'
import { useToast } from '../components/Toast'
import { useDocumentTitle } from '../hooks'
import { confirm } from '../components/Confirm'

type Tab = 'overview' | 'users' | 'repos' | 'activity' | 'system'

export default function AdminPanel() {
  const t = useT()
  useDocumentTitle(t('admin.title'))
  const [tab, setTab] = useState<Tab>('overview')
  const tabLabel = (k: Tab) => t(`admin.tab.${k}`)
  return (
    <div className="space-y-5">
      <header className="flex items-baseline justify-between">
        <h1 className="text-xl font-semibold">{t('admin.title')}</h1>
        <div className="flex gap-3 text-xs">
          <Link to="/admin/storage" className="text-fg-muted hover:text-fg">{t('storage.title')}</Link>
          <Link to="/admin/audit" className="text-fg-muted hover:text-fg">{t('audit.title')}</Link>
          <Link to="/admin/sso" className="text-fg-muted hover:text-fg">SSO</Link>
          <Link to="/admin/alerts" className="text-fg-muted hover:text-fg">Alerts</Link>
        </div>
      </header>
      <nav className="tabs overflow-x-auto">
        {(['overview', 'system', 'users', 'repos', 'activity'] as const).map((k) => (
          <button
            key={k}
            onClick={() => setTab(k)}
            className={
              'tab' + (tab === k ? ' tab-active' : '')
            }
          >
            {tabLabel(k)}
          </button>
        ))}
      </nav>
      {tab === 'overview' && <Overview />}
      {tab === 'system' && <SystemConsole />}
      {tab === 'users' && <UsersList />}
      {tab === 'repos' && <ReposList />}
      {tab === 'activity' && <ActivityFeed />}
    </div>
  )
}

function Overview() {
  const [health, setHealth] = useState<Awaited<ReturnType<typeof Health>> | null>(null)
  const [userCount, setUserCount] = useState(0)
  const [repoCount, setRepoCount] = useState(0)
  useEffect(() => {
    Health().then(setHealth).catch(() => {})
    Admin.users(1, 0).then((p) => setUserCount(p.total)).catch(() => {})
    Admin.repos(1, 0).then((p) => setRepoCount(p.total)).catch(() => {})
  }, [])
  return (
    <div className="grid grid-cols-2 gap-4">
      <Stat label="Users" value={userCount} />
      <Stat label="Repositories" value={repoCount} />
      {health && (
        <>
          {health.runtime === 'rust'
            ? <Stat label="Runtime" value="Rust" sub={health.version} />
            : <Stat label="Goroutines" value={health.goroutines} />}
          <Stat label="Status" value={health.status} sub={`${health.runtime === 'rust' ? 'Rust' : `Go ${health.go_version}`} on ${health.num_cpu} CPU`} />
        </>
      )}
    </div>
  )
}

function Stat({ label, value, sub }: { label: string; value: string | number; sub?: string }) {
  return (
    <div className="panel p-5">
      <div className="text-xs text-fg-subtle uppercase tracking-wider">{label}</div>
      <div className="text-2xl font-semibold mt-1 text-fg">{value}</div>
      {sub && <div className="text-xs text-fg-muted mt-1">{sub}</div>}
    </div>
  )
}

function UsersList() {
  const t = useT()
  const toast = useToast()
  const [page, setPage] = useState({ items: [] as AdminUser[], total: 0, limit: 50, offset: 0 })
  const [showForm, setShowForm] = useState(false)
  const [created, setCreated] = useState<AdminCreateUserResp | null>(null)

  async function refresh(offset = page.offset) {
    setPage(await Admin.users(50, offset))
  }
  useEffect(() => { refresh(0) }, [])
  async function del(username: string) {
    if (!(await confirm(`Delete user ${username}? This removes their repos and data.`))) return
    try { await Admin.deleteUser(username); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  return (
    <div className="space-y-3">
      <SiteSettingsPanel />
      <div className="flex items-center justify-between">
        <span className="text-xs text-fg-subtle">{page.total} users</span>
        <button onClick={() => setShowForm((v) => !v)} className="btn-secondary text-sm">
          {showForm ? t('common.cancel') : `+ ${t('adminuser.create')}`}
        </button>
      </div>
      {showForm && (
        <CreateUserForm
          onCreated={(r) => { setCreated(r); setShowForm(false); refresh() }}
        />
      )}
      {created?.generated_password && (
        <GeneratedPasswordCard resp={created} onClose={() => setCreated(null)} />
      )}
      <div className="panel rows">
        {page.items.map((u) => (
          <div key={u.id} className="p-3 flex items-center justify-between gap-3">
            <div className="min-w-0 flex-1">
              <div className="flex items-baseline gap-3 flex-wrap">
                <Link to={`/users/${u.username}`} className="font-medium text-fg hover:text-accent">{u.username}</Link>
                <span className="text-xs text-fg-muted truncate">{u.email}</span>
                {u.is_admin && <span className="text-[10px] uppercase tracking-wider text-amber-400">admin</span>}
              </div>
              <div className="text-[11px] text-fg-subtle mt-0.5">
                {t('adminuser.last_login')}:{' '}
                {u.last_login_at ? new Date(u.last_login_at).toLocaleString() : <span className="italic">{t('adminuser.never')}</span>}
              </div>
            </div>
            <UserActionsMenu user={u} onChange={() => refresh()} onResetPW={(pw) => setCreated({ id: u.id, username: u.username, email: u.email, is_admin: u.is_admin, generated_password: pw })} />
          </div>
        ))}
      </div>
      <Pager total={page.total} limit={page.limit} offset={page.offset} onChange={refresh} />
    </div>
  )
}

function CreateUserForm({ onCreated }: { onCreated: (r: AdminCreateUserResp) => void }) {
  const t = useT()
  const toast = useToast()
  const [username, setUsername] = useState('')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [admin, setAdmin] = useState(false)
  const [busy, setBusy] = useState(false)
  async function submit(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    try {
      const r = await Admin.createUser({ username: username.trim(), email: email.trim(), password: password || undefined, admin })
      onCreated(r)
      setUsername(''); setEmail(''); setPassword(''); setAdmin(false)
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally { setBusy(false) }
  }
  return (
    <form onSubmit={submit} className="panel p-4 space-y-3">
      <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div>
          <label className="label">{t('adminuser.username')}</label>
          <input value={username} onChange={(e) => setUsername(e.target.value)} className="input font-mono" required pattern="[A-Za-z][\w-]*" />
        </div>
        <div>
          <label className="label">{t('adminuser.email')}</label>
          <input type="email" value={email} onChange={(e) => setEmail(e.target.value)} className="input" required />
        </div>
      </div>
      <div>
        <label className="label">{t('adminuser.password')}</label>
        <input type="text" value={password} onChange={(e) => setPassword(e.target.value)} className="input font-mono" placeholder="(leave empty to auto-generate)" />
      </div>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={admin} onChange={(e) => setAdmin(e.target.checked)} />
        {t('adminuser.is_admin')}
      </label>
      <div className="flex justify-end">
        <button type="submit" disabled={busy} className="btn-primary">
          {busy ? t('adminuser.creating') : t('common.create')}
        </button>
      </div>
    </form>
  )
}

function UserActionsMenu({ user, onChange, onResetPW }: { user: AdminUser; onChange: () => void; onResetPW: (pw: string) => void }) {
  const t = useT()
  const toast = useToast()
  const [open, setOpen] = useState(false)

  async function resetPW() {
    setOpen(false)
    if (!(await confirm(t('adminuser.reset_pw.confirm', { user: user.username })))) return
    try {
      const r = await Admin.resetPassword(user.username)
      onResetPW(r.generated_password)
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  async function toggleAdmin() {
    setOpen(false)
    try {
      await Admin.toggleAdmin(user.username, !user.is_admin)
      toast.success('updated')
      onChange()
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  async function disableTOTP() {
    setOpen(false)
    if (!(await confirm(t('adminuser.disable_totp.confirm', { user: user.username })))) return
    try {
      await Admin.disableTOTP(user.username)
      toast.success('2FA disabled')
      onChange()
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  async function revokePasskeys() {
    setOpen(false)
    if (!(await confirm(t('adminuser.revoke_passkeys.confirm', { user: user.username })))) return
    try {
      await Admin.revokePasskeys(user.username)
      toast.success(t('adminuser.revoke_passkeys.done'))
    } catch (e) { toast.error(e instanceof ApiError ? e.message : t('common.failed')) }
  }
  async function del() {
    setOpen(false)
    if (!(await confirm(`Delete user ${user.username}? This removes their repos and data.`))) return
    try { await Admin.deleteUser(user.username); toast.success('deleted'); onChange() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }

  return (
    <div className="relative">
      <button onClick={() => setOpen((v) => !v)} className="btn-ghost text-xs whitespace-nowrap">
        {t('adminuser.menu')} ▾
      </button>
      {open && (
        <>
          <div className="fixed inset-0 z-40" onClick={() => setOpen(false)} />
          <div className="absolute right-0 mt-1 panel py-1 z-50 min-w-[180px] text-sm">
            <button onClick={resetPW} className="block w-full text-left px-3 py-1.5 hover:bg-bg-hover">
              {t('adminuser.reset_pw')}
            </button>
            <button onClick={toggleAdmin} className="block w-full text-left px-3 py-1.5 hover:bg-bg-hover">
              {user.is_admin ? t('adminuser.demote') : t('adminuser.promote')}
            </button>
            <button onClick={disableTOTP} className="block w-full text-left px-3 py-1.5 hover:bg-bg-hover">
              {t('adminuser.disable_totp')}
            </button>
            <button onClick={revokePasskeys} className="block w-full text-left px-3 py-1.5 hover:bg-bg-hover">
              {t('adminuser.revoke_passkeys')}
            </button>
            <div className="h-2" aria-hidden="true" />
            <button onClick={del} className="block w-full text-left px-3 py-1.5 text-red-400 hover:bg-bg-hover">
              {t('common.delete')}
            </button>
          </div>
        </>
      )}
    </div>
  )
}

function GeneratedPasswordCard({ resp, onClose }: { resp: AdminCreateUserResp; onClose: () => void }) {
  const t = useT()
  const toast = useToast()
  function copy() {
    navigator.clipboard.writeText(resp.generated_password!)
    toast.success(t('common.copied'))
  }
  return (
    <div className="panel p-4 border-amber-900/50 bg-amber-950/20 space-y-3">
      <div className="text-sm">{t('adminuser.created')}</div>
      <div className="flex items-center gap-2">
        <code className="font-mono text-base bg-bg-subtle border border-line rounded px-3 py-1.5 flex-1 break-all">
          {resp.generated_password}
        </code>
        <button onClick={copy} className="btn-secondary text-xs whitespace-nowrap">{t('adminuser.copy_pw')}</button>
        <button onClick={onClose} className="btn-ghost text-xs">{t('common.close')}</button>
      </div>
      <div className="text-xs text-fg-subtle">
        {resp.username} · {resp.email}{resp.is_admin && ' · admin'}
      </div>
    </div>
  )
}

function SiteSettingsPanel() {
  const t = useT()
  const toast = useToast()
  const [s, setS] = useState<SiteSettings | null>(null)
  const [busy, setBusy] = useState(false)
  useEffect(() => { Admin.siteSettings().then(setS).catch(() => {}) }, [])
  async function save(patch: Partial<SiteSettings>) {
    setBusy(true)
    try {
      const next = await Admin.updateSiteSettings(patch)
      setS(next)
      toast.success('saved')
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
    finally { setBusy(false) }
  }
  if (!s) return null
  return (
    <details className="panel p-4 space-y-3">
      <summary className="cursor-pointer text-sm font-medium text-fg-muted">{t('sitesettings.title')}</summary>
      <div className="pt-3 space-y-3">
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div>
            <label className="label">{t('sitesettings.site_name')}</label>
            <input
              defaultValue={s.site_name}
              onBlur={(e) => { if (e.target.value !== s.site_name) save({ site_name: e.target.value }) }}
              className="input"
              placeholder="forged"
            />
          </div>
          <div>
            <label className="label">{t('sitesettings.allow_register')}</label>
            <select
              value={String(s.allow_registration)}
              onChange={(e) => save({ allow_registration: e.target.value === 'true' })}
              disabled={busy}
              className="input"
            >
              <option value="false">关闭 / off</option>
              <option value="true">开启 / on</option>
            </select>
            <div className="text-[11px] text-fg-subtle mt-1">{t('sitesettings.allow_register.help')}</div>
          </div>
        </div>
      </div>
    </details>
  )
}

function ReposList() {
  const [page, setPage] = useState({ items: [] as Repo[], total: 0, limit: 50, offset: 0 })
  async function refresh(offset = page.offset) {
    setPage(await Admin.repos(50, offset))
  }
  useEffect(() => { refresh(0) }, [])
  return (
    <div className="space-y-3">
      <div className="panel rows">
        {page.items.map((r) => (
          <Link key={r.id} to={`/${r.owner}/${r.name}`} className="block p-3 row-hover">
            <div className="flex items-center gap-2">
              <span className="font-medium text-fg">{r.owner}/<span className="text-accent">{r.name}</span></span>
              {r.is_private && <span className="text-[10px] uppercase tracking-wider text-fg-subtle">private</span>}
              {r.is_archived && <span className="text-[10px] uppercase tracking-wider text-amber-400">archived</span>}
            </div>
            {r.description && <div className="text-sm text-fg-muted mt-0.5">{r.description}</div>}
          </Link>
        ))}
      </div>
      <Pager total={page.total} limit={page.limit} offset={page.offset} onChange={refresh} />
    </div>
  )
}

function ActivityFeed() {
  const [page, setPage] = useState({ items: [] as AdminActivity[], total: 0, limit: 100, offset: 0 })
  async function refresh(offset = page.offset) {
    setPage(await Admin.activity(100, offset))
  }
  useEffect(() => { refresh(0) }, [])
  return (
    <div className="space-y-3">
      <div className="panel rows">
        {page.items.map((a) => (
          <div key={a.id} className="p-3 text-sm flex items-baseline justify-between gap-3">
            <span><strong className="text-fg">{a.actor || 'system'}</strong> <span className="text-fg-muted">{a.kind}</span></span>
            <span className="text-xs text-fg-subtle"><RelativeTime date={a.created_at} /></span>
          </div>
        ))}
      </div>
      <Pager total={page.total} limit={page.limit} offset={page.offset} onChange={refresh} />
    </div>
  )
}

function Pager({ total, limit, offset, onChange }: { total: number; limit: number; offset: number; onChange: (offset: number) => void }) {
  if (total <= limit) return <div className="text-xs text-fg-subtle">{total} total</div>
  const last = Math.max(0, Math.floor((total - 1) / limit) * limit)
  return (
    <div className="flex items-center justify-between text-xs">
      <span className="text-fg-subtle">{offset + 1}–{Math.min(offset + limit, total)} of {total}</span>
      <div className="flex gap-1">
        <button className="btn-ghost" disabled={offset <= 0} onClick={() => onChange(0)}>« First</button>
        <button className="btn-ghost" disabled={offset <= 0} onClick={() => onChange(Math.max(0, offset - limit))}>‹ Prev</button>
        <button className="btn-ghost" disabled={offset + limit >= total} onClick={() => onChange(offset + limit)}>Next ›</button>
        <button className="btn-ghost" disabled={offset + limit >= total} onClick={() => onChange(last)}>Last »</button>
      </div>
    </div>
  )
}

// --- System Console (Round 9) ---

function SystemConsole() {
  return (
    <div className="space-y-6">
      <SystemStatsPanel />
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
        <ServicesPanel />
        <QueuesPanel />
      </div>
      <StoragePanel />
      <BackupsPanel />
      <LogsPanel />
      <ConfigPanel />
    </div>
  )
}

function SystemStatsPanel() {
  const [s, setS] = useState<SystemStats | null>(null)
  const [err, setErr] = useState<string | null>(null)
  useEffect(() => {
    let alive = true
    async function tick() {
      try {
        const v = await SystemAPI.stats()
        if (alive) {
          setS(v)
          setErr(null)
        }
      } catch (e) {
        if (alive) setErr(e instanceof ApiError ? e.message : 'Failed')
      }
    }
    tick()
    const id = setInterval(tick, 5000)
    return () => { alive = false; clearInterval(id) }
  }, [])
  if (err) return <div className="text-sm text-red-400">{err}</div>
  if (!s) return <div className="text-sm text-fg-subtle">Loading…</div>
  const uptime = formatDuration(s.uptime_sec)
  const load = s.runtime === 'rust' ? s.load_avg : [s.load_avg_1, s.load_avg_5, s.load_avg_15]
  const disk = s.runtime === 'rust' ? s.disk : {
    used_bytes: s.disk_used_bytes,
    total_bytes: s.disk_total_bytes,
  }
  const diskPercent = disk && disk.total_bytes > 0
    ? `${(100 * disk.used_bytes / disk.total_bytes).toFixed(1)} %`
    : '—'
  return (
    <section className="space-y-3">
      <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Live runtime</h2>
      <div className="grid grid-cols-2 sm:grid-cols-2 lg:grid-cols-4 gap-3">
        <Stat label="Uptime" value={uptime} sub={`since ${new Date(s.started_at).toLocaleString()}`} />
        {s.runtime === 'rust' ? (
          <>
            <Stat label="Threads" value={s.threads ?? '—'} sub={`Rust · ${s.num_cpu} CPU`} />
            <Stat label="Resident memory" value={s.resident_bytes === null ? '—' : fmtBytes(s.resident_bytes)} />
            <Stat label="Peak resident memory" value={s.peak_resident_bytes === null ? '—' : fmtBytes(s.peak_resident_bytes)} />
          </>
        ) : (
          <>
            <Stat label="Goroutines" value={s.goroutines} sub={`Go ${s.go_version} · ${s.num_cpu} CPU`} />
            <Stat label="Heap in use" value={fmtBytes(s.heap_inuse_bytes)} sub={`alloc ${fmtBytes(s.heap_alloc_bytes)} · stack ${fmtBytes(s.stack_inuse_bytes)}`} />
            <Stat label="GC" value={s.num_gc.toLocaleString()} sub={`recent pause ${s.gc_pause_ms_recent.toFixed(2)} ms`} />
          </>
        )}
        <Stat label="Load avg" value={load?.map((value) => value.toFixed(2)).join(' / ') ?? '—'} sub="1m / 5m / 15m" />
        <Stat label="Disk" value={diskPercent} sub={disk ? `${fmtBytes(disk.used_bytes)} of ${fmtBytes(disk.total_bytes)}` : undefined} />
        <Stat label="DB size" value={s.db_size_bytes === null ? '—' : fmtBytes(s.db_size_bytes)} sub={s.hostname ?? undefined} />
        <Stat label="Repos size" value={fmtBytes(s.repos_bytes)} sub={`assets ${fmtBytes(s.assets_bytes)} · artifacts ${fmtBytes(s.artifacts_bytes)}`} />
      </div>
    </section>
  )
}

function ServicesPanel() {
  const t = useT()
  const toast = useToast()
  const [svc, setSvc] = useState<SystemServices | null>(null)
  const [smtpBusy, setSmtpBusy] = useState(false)
  const [aiBusy, setAiBusy] = useState(false)
  useEffect(() => { SystemAPI.services().then(setSvc).catch(() => {}) }, [])
  async function testSMTP() {
    setSmtpBusy(true)
    try {
      const r = await AdminTest.smtp()
      toast.success(t('system.test.smtp.ok', { to: r.to }))
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
    finally { setSmtpBusy(false) }
  }
  async function testAI() {
    setAiBusy(true)
    try {
      const r = await AdminTest.ai()
      toast.success(t('system.test.ai.ok', { reply: r.reply.slice(0, 80) }))
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
    finally { setAiBusy(false) }
  }
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Services</h2>
      <div className="panel p-4 text-sm space-y-1.5">
        {svc ? (
          <>
            <Row label="HTTP" value={String(svc.http_addr)} ok />
            <Row label="SSH"  value={String(svc.ssh_addr)} ok />
            <Row label="Git binary" value={svc.git ? 'present' : 'missing'} ok={!!svc.git} />
            <Row label="Docker" value={svc.docker ? 'present' : 'fallback to exec'} ok={!!svc.docker} muted={!svc.docker} />
            <Row label="Database" value={svc.db_open ? 'open' : 'closed'} ok={!!svc.db_open} />
            <div className="flex items-center justify-between">
              <span className="text-fg-muted">AI provider</span>
              <span className="flex items-center gap-2">
                <span className={svc.ai_enabled ? 'text-emerald-400' : 'text-fg-subtle'}>
                  {svc.ai_enabled ? `enabled · ${svc.ai_model}` : t('system.test.disabled')}
                </span>
                {svc.ai_enabled && (
                  <button onClick={testAI} disabled={aiBusy} className="btn-ghost text-xs">
                    {aiBusy ? t('system.test.ai.calling') : t('system.test.ai')}
                  </button>
                )}
              </span>
            </div>
            <div className="flex items-center justify-between">
              <span className="text-fg-muted">SMTP</span>
              <span className="flex items-center gap-2">
                <span className={svc.smtp_enabled ? 'text-emerald-400' : 'text-fg-subtle'}>
                  {svc.smtp_enabled ? 'configured' : t('system.test.disabled')}
                </span>
                {svc.smtp_enabled && (
                  <button onClick={testSMTP} disabled={smtpBusy} className="btn-ghost text-xs">
                    {smtpBusy ? t('system.test.smtp.sending') : t('system.test.smtp')}
                  </button>
                )}
              </span>
            </div>
          </>
        ) : <span className="text-fg-subtle">…</span>}
      </div>
    </section>
  )
}

function QueuesPanel() {
  const [q, setQ] = useState<SystemQueues | null>(null)
  useEffect(() => {
    let alive = true
    async function tick() { try { const v = await SystemAPI.queues(); if (alive) setQ(v) } catch {} }
    tick()
    const id = setInterval(tick, 5000)
    return () => { alive = false; clearInterval(id) }
  }, [])
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Background workers</h2>
      <div className="panel p-4 text-sm space-y-1.5">
        {q ? (
          <>
            {q.ci?.runtime === 'rust' ? (
              <>
                <Row label="Online CI runners" value={String(q.ci.online_runners)} ok={q.ci.online_runners > 0} />
                <Row label="CI queue depth" value={String(q.ci.queue_depth)} ok />
                <Row label="CI active jobs" value={String(q.ci.running_jobs)} ok />
              </>
            ) : q.ci && (
              <>
                <Row label="CI workers" value={`${q.ci.workers} (${q.ci.use_docker ? 'docker' : 'exec'})`} ok />
                <Row label="CI queue depth" value={q.ci.queue_cap > 0 ? `${q.ci.queue_depth} / ${q.ci.queue_cap}` : String(q.ci.queue_depth)} ok={q.ci.queue_cap === 0 || q.ci.queue_depth < q.ci.queue_cap * 0.8} />
                <Row label="CI active jobs" value={String(q.ci.issued_tokens)} ok />
                <Row label="CI active cancels" value={String(q.ci.active_cancels)} ok />
              </>
            )}
            {q.webhooks && (
              <Row label="Webhooks" value={`${q.webhooks.pending} active · ${q.webhooks.recent_failed} failing`} ok={q.webhooks.recent_failed === 0} muted={q.webhooks.recent_failed > 0} />
            )}
            {q.imports && (
              <Row label="Active imports" value={String(q.imports.active)} ok={q.imports.active === 0} />
            )}
          </>
        ) : <span className="text-fg-subtle">…</span>}
      </div>
    </section>
  )
}

function StoragePanel() {
  const [data, setData] = useState<{ top_repos: RepoSize[]; refreshed_at: string } | null>(null)
  useEffect(() => { SystemAPI.storage().then(setData).catch(() => {}) }, [])
  return (
    <section className="space-y-2">
      <div className="flex items-baseline justify-between">
        <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Top repositories by disk size</h2>
        <button className="btn-ghost text-xs" onClick={() => SystemAPI.storage().then(setData)}>Refresh</button>
      </div>
      <div className="panel rows">
        {!data ? (
          <div className="p-4 text-sm text-fg-subtle">Loading…</div>
        ) : data.top_repos.length === 0 ? (
          <div className="p-4 text-sm text-fg-subtle">No repos on disk yet.</div>
        ) : (
          data.top_repos.map((r) => (
            <Link to={`/${r.owner}/${r.name}`} key={`${r.owner}/${r.name}`} className="flex items-center justify-between p-3 row-hover">
              <span className="font-mono text-sm">{r.owner}/<span className="text-accent">{r.name}</span></span>
              <span className="text-fg-muted text-sm font-mono">{fmtBytes(r.bytes)}</span>
            </Link>
          ))
        )}
      </div>
      {data && <div className="text-[11px] text-fg-subtle">Refreshed {new Date(data.refreshed_at).toLocaleTimeString()} · 30s cache</div>}
    </section>
  )
}

function BackupsPanel() {
  const t = useT()
  const toast = useToast()
  const [list, setList] = useState<BackupFile[] | null>(null)
  const [verify, setVerify] = useState(false)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)
  const [keep, setKeep] = useState(7)

  async function refresh() {
    try { setList((await SystemAPI.backupList(verify)) ?? []) } catch (e) { setErr(e instanceof ApiError ? e.message : 'Failed') }
  }
  useEffect(() => { refresh() }, [verify])
  async function create() {
    setBusy(true); setErr(null)
    try { await SystemAPI.backupCreate(); toast.success(t('system.backup.create')); refresh() }
    catch (e) { setErr(e instanceof ApiError ? e.message : 'Backup failed') }
    finally { setBusy(false) }
  }
  async function del(name: string) {
    if (!(await confirm(`${t('common.delete')} ${name}?`))) return
    try { await SystemAPI.backupDelete(name); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  async function prune() {
    if (!(await confirm(`${t('system.backup.prune')}? keep=${keep}`))) return
    try {
      const r = await SystemAPI.backupPrune(keep)
      if (r.removed && r.removed.length > 0) {
        toast.success(`Removed ${r.removed.length}`)
      } else {
        toast.info('Nothing to prune')
      }
      refresh()
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  return (
    <section className="space-y-2">
      <div className="flex items-baseline justify-between">
        <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Backups</h2>
        <div className="flex items-center gap-2">
          <label className="text-xs text-fg-subtle inline-flex items-center gap-1">
            <input type="checkbox" checked={verify} onChange={(e) => setVerify(e.target.checked)} />
            Verify integrity
          </label>
          <span className="text-xs text-fg-subtle">Keep:</span>
          <input
            type="number" min={1} max={365}
            value={keep} onChange={(e) => setKeep(parseInt(e.target.value, 10) || 1)}
            className="input py-1 text-xs w-16"
          />
          <button className="btn-ghost text-xs" onClick={prune}>Prune older</button>
          <button className="btn-secondary text-xs" disabled={busy} onClick={create}>
            {busy ? 'Creating…' : 'Create backup now'}
          </button>
        </div>
      </div>
      {err && <div className="text-sm text-red-400">{err}</div>}
      <div className="panel rows">
        {list === null ? (
          <div className="p-4 text-sm text-fg-subtle">Loading…</div>
        ) : list.length === 0 ? (
          <div className="p-4 text-sm text-fg-subtle">
            No backups yet. Click <span className="text-fg">Create backup now</span> to snapshot the data dir.
            Or set <code className="font-mono">FORGED_BACKUP_SCHEDULE_HOURS</code> to enable auto-backups.
          </div>
        ) : (
          list.map((b) => (
            <div key={b.name} className="p-3 flex items-center justify-between text-sm gap-3">
              <div className="min-w-0 flex-1">
                <div className="font-mono">{b.name}</div>
                <div className="text-xs text-fg-subtle">
                  {fmtBytes(b.bytes)} · <RelativeTime date={b.created_at} />
                  {verify && b.entries !== undefined && <> · {b.entries} entries</>}
                  {verify && b.healthy === false && <span className="text-red-400 ml-1">· corrupt: {b.error}</span>}
                  {verify && b.healthy && <span className="text-emerald-400 ml-1">· healthy</span>}
                </div>
              </div>
              <a className="btn-ghost text-xs" href={SystemAPI.backupDownloadURL(b.name)} download>Download</a>
              <button className="btn-ghost text-red-400 text-xs" onClick={() => del(b.name)}>Delete</button>
            </div>
          ))
        )}
      </div>
    </section>
  )
}

function LogsPanel() {
  const [lines, setLines] = useState<SystemLog[]>([])
  const [paused, setPaused] = useState(false)
  const lastSeq = useRef(0)
  const boxRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    let alive = true
    async function bootstrap() {
      try {
        const xs = await SystemAPI.logs(200)
        if (!alive) return
        setLines(xs)
        lastSeq.current = xs.length ? xs[xs.length - 1].seq : 0
      } catch {}
    }
    async function tick() {
      if (paused) return
      try {
        const xs = await SystemAPI.logsSince(lastSeq.current)
        if (!alive || xs.length === 0) return
        setLines((prev) => [...prev, ...xs].slice(-500))
        lastSeq.current = xs[xs.length - 1].seq
      } catch {}
    }
    bootstrap()
    const id = setInterval(tick, 2000)
    return () => { alive = false; clearInterval(id) }
  }, [paused])

  useEffect(() => {
    if (!paused && boxRef.current) {
      boxRef.current.scrollTop = boxRef.current.scrollHeight
    }
  }, [lines, paused])

  return (
    <section className="space-y-2">
      <div className="flex items-baseline justify-between">
        <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Recent logs (live tail)</h2>
        <div className="flex items-center gap-2 text-xs">
          <button className="btn-ghost" onClick={() => setPaused((p) => !p)}>{paused ? 'Resume' : 'Pause'}</button>
          <button className="btn-ghost" onClick={() => setLines([])}>Clear</button>
        </div>
      </div>
      <div ref={boxRef} className="panel p-3 font-mono text-[11px] leading-snug max-h-80 overflow-auto bg-bg-subtle">
        {lines.length === 0 ? (
          <div className="text-fg-subtle">No log lines yet.</div>
        ) : (
          lines.map((l) => (
            <div key={l.seq} className="whitespace-pre-wrap">
              <span className="text-fg-subtle">{new Date(l.time).toISOString().slice(11, 23)}</span>{' '}
              <span className={
                l.level === 'ERROR' ? 'text-red-400' :
                l.level === 'WARN' ? 'text-amber-400' :
                l.level === 'DEBUG' ? 'text-fg-subtle' : 'text-emerald-400'
              }>{l.level}</span>{' '}
              <span className="text-fg">{l.msg}</span>
              {l.attrs && <span className="text-fg-muted">  {l.attrs}</span>}
            </div>
          ))
        )}
      </div>
    </section>
  )
}

function ConfigPanel() {
  const [cfg, setCfg] = useState<SystemConfig | null>(null)
  useEffect(() => { SystemAPI.config().then(setCfg).catch(() => {}) }, [])
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-medium uppercase tracking-wider text-fg-muted">Configuration (read-only)</h2>
      <div className="panel p-4 text-xs font-mono">
        {!cfg ? <span className="text-fg-subtle">…</span> : (
          <table className="w-full">
            <tbody className="rows-table">
              {Object.keys(cfg).sort().map((k) => (
                <tr key={k}>
                  <td className="py-1 pl-2 pr-4 text-fg-muted">{k}</td>
                  <td className="py-1 text-fg break-all">{String(cfg[k])}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>
    </section>
  )
}

function Row({ label, value, ok, muted }: { label: string; value: string; ok?: boolean; muted?: boolean }) {
  return (
    <div className="flex items-center justify-between">
      <span className="text-fg-muted">{label}</span>
      <span className={
        muted ? 'text-fg-subtle' :
        ok ? 'text-emerald-400' : 'text-red-400'
      }>{value}</span>
    </div>
  )
}

function fmtBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return '—'
  const u = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  let v = n
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++ }
  return `${v < 10 && i > 0 ? v.toFixed(2) : v.toFixed(0)} ${u[i]}`
}

function formatDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs < 0) return '—'
  const d = Math.floor(secs / 86400)
  const h = Math.floor((secs % 86400) / 3600)
  const m = Math.floor((secs % 3600) / 60)
  const s = Math.floor(secs % 60)
  if (d > 0) return `${d}d ${h}h`
  if (h > 0) return `${h}h ${m}m`
  if (m > 0) return `${m}m ${s}s`
  return `${s}s`
}
