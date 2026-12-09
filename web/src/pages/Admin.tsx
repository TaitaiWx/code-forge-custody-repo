import { Alert, Button, Card, Checkbox, Input, Select, SelectItem, Tab as MinervaTab, TabList, Tabs, TextLink } from 'minerva-design'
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
import viewStyles from './Admin.module.css'

type Tab = 'overview' | 'users' | 'repos' | 'activity' | 'system'

export default function AdminPanel() {
  const t = useT()
  useDocumentTitle(t('admin.title'))
  const [tab, setTab] = useState<Tab>('overview')
  const tabLabel = (k: Tab) => t(`admin.tab.${k}`)
  return (
    <div className={viewStyles['admin-panel-section']}>
      <header className={viewStyles['admin-panel-split']}>
        <div>
          <h1 className={viewStyles['admin-panel-heading']}>{t('admin.title')}</h1>
          <p className="quiet-caption">{t('admin.scopeNotice')}</p>
        </div>
        <div className={viewStyles['admin-panel-row']}>
          <Link to="/admin/storage" className={viewStyles['admin-panel-link']}>{t('storage.title')}</Link>
          <Link to="/admin/audit" className={viewStyles['admin-panel-link']}>{t('audit.title')}</Link>
          <Link to="/admin/sso" className={viewStyles['admin-panel-link']}>SSO</Link>
          <Link to="/admin/alerts" className={viewStyles['admin-panel-link']}>{t('admin.alerts')}</Link>
        </div>
      </header>
      <Tabs value={tab} onChange={(value) => setTab(value as Tab)} variant="soft" color="primary" className={viewStyles['admin-panel-nav']}>
        <TabList>
          {(['overview', 'users', 'repos', 'activity', 'system'] as const).map((k) => (
            <MinervaTab key={k} value={k}>
              {tabLabel(k)}
            </MinervaTab>
          ))}
        </TabList>
      </Tabs>
      {tab === 'overview' && <Overview />}
      {tab === 'system' && <SystemConsole />}
      {tab === 'users' && <UsersList />}
      {tab === 'repos' && <ReposList />}
      {tab === 'activity' && <ActivityFeed />}
    </div>
  )
}

function Overview() {
  const t = useT()
  const [health, setHealth] = useState<Awaited<ReturnType<typeof Health>> | null>(null)
  const [userCount, setUserCount] = useState(0)
  const [repoCount, setRepoCount] = useState(0)
  useEffect(() => {
    Health().then(setHealth).catch(() => {})
    Admin.users(1, 0).then((p) => setUserCount(p.total)).catch(() => {})
    Admin.repos(1, 0).then((p) => setRepoCount(p.total)).catch(() => {})
  }, [])
  return (
    <div className={viewStyles['overview-grid']}>
      <Stat label={t('admin.tab.users')} value={userCount} />
      <Stat label={t('admin.tab.repos')} value={repoCount} />
      {health && (
        <>
          <Stat
            label={t('admin.overview.status')}
            value={health.status === 'ok' ? t('admin.status.ok') : health.status}
            sub={health.db ? t('admin.overview.db_ok') : t('admin.overview.db_err')}
          />
          <Stat
            label={t('admin.overview.resources')}
            value={`${health.num_cpu} CPU`}
            sub={health.git_present ? 'Git OK' : 'Git missing'}
          />
        </>
      )}
    </div>
  )
}

function Stat({ label, value, sub }: { label: string; value: string | number; sub?: string }) {
  return (
    <Card padding="none" className={viewStyles['stat-content']}>
      <div className={viewStyles['stat-detail']}>{label}</div>
      <div className={viewStyles['stat-content-flow']}>{value}</div>
      {sub && <div className={viewStyles['stat-detail-compact']}>{sub}</div>}
    </Card>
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
    <div className={viewStyles['users-list-section']}>
      <SiteSettingsPanel />
      <div className="split-header">
        <span className="quiet-caption">{page.total} users</span>
        <Button variant="outline" color="neutral" size="small" onClick={() => setShowForm((v) => !v)} className={viewStyles['users-list-action']}>
          {showForm ? t('common.cancel') : `+ ${t('adminuser.create')}`}
        </Button>
      </div>
      {showForm && (
        <CreateUserForm
          onCreated={(r) => { setCreated(r); setShowForm(false); refresh() }}
        />
      )}
      {created?.generated_password && (
        <GeneratedPasswordCard resp={created} onClose={() => setCreated(null)} />
      )}
      <Card padding="none" className="rows">
        {page.items.map((u) => (
          <div key={u.id} className={viewStyles['users-list-toolbar']}>
            <div className="flexible-content">
              <div className={viewStyles['users-list-row']}>
                <Link to={`/users/${u.username}`} className={viewStyles['users-list-link']}>{u.username}</Link>
                <span className={viewStyles['users-list-title']}>{u.email}</span>
                {u.is_admin && <span className={viewStyles['users-list-status']}>admin</span>}
              </div>
              <div className={viewStyles['users-list-detail']}>
                {t('adminuser.last_login')}:{' '}
                {u.last_login_at ? new Date(u.last_login_at).toLocaleString() : <span className={viewStyles['users-list-detail-2']}>{t('adminuser.never')}</span>}
              </div>
            </div>
            <UserActionsMenu user={u} onChange={() => refresh()} onResetPW={(pw) => setCreated({ id: u.id, username: u.username, email: u.email, is_admin: u.is_admin, generated_password: pw })} />
          </div>
        ))}
      </Card>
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
    <form onSubmit={submit} className={`panel ${viewStyles['create-user-form-form']}`}>
      <div className={viewStyles['create-user-form-grid']}>
        <div>
          <label className="label">{t('adminuser.username')}</label>
          <Input value={username} onChange={(e) => setUsername(e.target.value)} className={viewStyles['create-user-form-field']} required pattern="[A-Za-z][\w-]*" />
        </div>
        <div>
          <label className="label">{t('adminuser.email')}</label>
          <Input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required />
        </div>
      </div>
      <div>
        <label className="label">{t('adminuser.password')}</label>
        <Input type="text" value={password} onChange={(e) => setPassword(e.target.value)} className={viewStyles['create-user-form-field']} placeholder="(leave empty to auto-generate)" />
      </div>
      <div className={viewStyles['create-user-form-field-label']}><Checkbox checked={admin} onChange={(checked) => setAdmin(checked)}>{t('adminuser.is_admin')}</Checkbox></div>
      <div className={viewStyles['create-user-form-content']}>
        <Button variant="solid" size="small" type="submit" disabled={busy}>
          {busy ? t('adminuser.creating') : t('common.create')}
        </Button>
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
    <div className={viewStyles['user-actions-menu-content']}>
      <Button variant="ghost" color="neutral" size="small" onClick={() => setOpen((v) => !v)} className={viewStyles['user-actions-menu-action']}>
        {t('adminuser.menu')} ▾
      </Button>
      {open && (
        <>
          <div className={viewStyles['user-actions-menu-content-2']} onClick={() => setOpen(false)} />
          <Card padding="none" className={viewStyles['user-actions-menu-detail']}>
            <Button variant="ghost" color="neutral" size="small" onClick={resetPW} className={viewStyles['user-actions-menu-action-wide']}>
              {t('adminuser.reset_pw')}
            </Button>
            <Button variant="ghost" color="neutral" size="small" onClick={toggleAdmin} className={viewStyles['user-actions-menu-action-wide']}>
              {user.is_admin ? t('adminuser.demote') : t('adminuser.promote')}
            </Button>
            <Button variant="ghost" color="neutral" size="small" onClick={disableTOTP} className={viewStyles['user-actions-menu-action-wide']}>
              {t('adminuser.disable_totp')}
            </Button>
            <Button variant="ghost" color="neutral" size="small" onClick={revokePasskeys} className={viewStyles['user-actions-menu-action-wide']}>
              {t('adminuser.revoke_passkeys')}
            </Button>
            <div className={viewStyles['user-actions-menu-content-3']} aria-hidden="true" />
            <Button variant="ghost" color="neutral" size="small" onClick={del} className={viewStyles['user-actions-menu-action-error']}>
              {t('common.delete')}
            </Button>
          </Card>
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
    <Card padding="none" className={viewStyles['generated-password-card-section']}>
      <div className={viewStyles['users-list-action']}>{t('adminuser.created')}</div>
      <div className="inline-controls">
        <code className={viewStyles['generated-password-card-code']}>
          {resp.generated_password}
        </code>
        <Button variant="outline" color="neutral" size="small" onClick={copy} className={viewStyles['user-actions-menu-action']}>{t('adminuser.copy_pw')}</Button>
        <Button variant="ghost" color="neutral" size="small" onClick={onClose} className={viewStyles['generated-password-card-action']}>{t('common.close')}</Button>
      </div>
      <div className="quiet-caption">
        {resp.username} · {resp.email}{resp.is_admin && ' · admin'}
      </div>
    </Card>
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
    <details className={`panel ${viewStyles['create-user-form-form']}`}>
      <summary className={viewStyles['site-settings-panel-expander']}>{t('sitesettings.title')}</summary>
      <div className={viewStyles['site-settings-panel-section']}>
        <div className={viewStyles['create-user-form-grid']}>
          <div>
            <label className="label">{t('sitesettings.site_name')}</label>
            <Input
              defaultValue={s.site_name}
              onBlur={(e) => { if (e.target.value !== s.site_name) save({ site_name: e.target.value }) }}
              placeholder="forged"
            />
          </div>
          <div>
            <label className="label">{t('sitesettings.allow_register')}</label>
            <Select
              size="small"
              value={String(s.allow_registration)}
              onChange={(value) => save({ allow_registration: value === 'true' })}
              disabled={busy}
            >
              <SelectItem value="false">关闭 / off</SelectItem>
              <SelectItem value="true">开启 / on</SelectItem>
            </Select>
            <div className={viewStyles['site-settings-panel-detail']}>{t('sitesettings.allow_register.help')}</div>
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
    <div className={viewStyles['users-list-section']}>
      <Card padding="none" className="rows">
        {page.items.map((r) => (
          <Link key={r.id} to={`/${r.owner}/${r.name}`} className={`row-hover ${viewStyles['repos-list-link']}`}>
            <div className="inline-controls">
              <span className={viewStyles['repos-list-detail']}>{r.owner}/<span className={viewStyles['repos-list-detail-2']}>{r.name}</span></span>
              {r.is_private && <span className={viewStyles['repos-list-caption']}>private</span>}
              {r.is_archived && <span className={viewStyles['users-list-status']}>archived</span>}
            </div>
            {r.description && <div className={viewStyles['repos-list-detail-small']}>{r.description}</div>}
          </Link>
        ))}
      </Card>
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
    <div className={viewStyles['users-list-section']}>
      <Card padding="none" className="rows">
        {page.items.map((a) => (
          <div key={a.id} className={viewStyles['activity-feed-split']}>
            <span><strong className={viewStyles['activity-feed-emphasis']}>{a.actor || 'system'}</strong> <span className="muted-copy">{a.kind}</span></span>
            <span className="quiet-caption"><RelativeTime date={a.created_at} /></span>
          </div>
        ))}
      </Card>
      <Pager total={page.total} limit={page.limit} offset={page.offset} onChange={refresh} />
    </div>
  )
}

function Pager({ total, limit, offset, onChange }: { total: number; limit: number; offset: number; onChange: (offset: number) => void }) {
  if (total <= limit) return <div className="quiet-caption">{total} total</div>
  const last = Math.max(0, Math.floor((total - 1) / limit) * limit)
  return (
    <div className={viewStyles['pager-toolbar']}>
      <span className="secondary-copy">{offset + 1}–{Math.min(offset + limit, total)} of {total}</span>
      <div className={viewStyles['pager-row']}>
        <Button variant="ghost" color="neutral" size="small" disabled={offset <= 0} onClick={() => onChange(0)}>« First</Button>
        <Button variant="ghost" color="neutral" size="small" disabled={offset <= 0} onClick={() => onChange(Math.max(0, offset - limit))}>‹ Prev</Button>
        <Button variant="ghost" color="neutral" size="small" disabled={offset + limit >= total} onClick={() => onChange(offset + limit)}>Next ›</Button>
        <Button variant="ghost" color="neutral" size="small" disabled={offset + limit >= total} onClick={() => onChange(last)}>Last »</Button>
      </div>
    </div>
  )
}

function SystemConsole() {
  const t = useT()
  return (
    <div className={viewStyles['system-console-section']}>
      <Alert color="warning" variant="subtle" size="small">{t('admin.ops.notice')}</Alert>
      <SystemStatsPanel />
      <div className={viewStyles['system-console-grid']}>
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
  if (err) return <div className="validation-message">{err}</div>
  if (!s) return <div className="quiet-copy">Loading…</div>
  const uptime = formatDuration(s.uptime_sec)
  const { disk, load_avg: load } = s
  const diskPercent = disk && disk.total_bytes > 0
    ? `${(100 * disk.used_bytes / disk.total_bytes).toFixed(1)} %`
    : '—'
  return (
    <section className={viewStyles['users-list-section']}>
      <h2 className={viewStyles['system-stats-panel-subheading']}>Live runtime</h2>
      <div className={viewStyles['system-stats-panel-grid']}>
        <Stat label="Uptime" value={uptime} sub={`since ${new Date(s.started_at).toLocaleString()}`} />
        <Stat label="Threads" value={s.threads ?? '—'} sub={`${s.num_cpu} CPU`} />
        <Stat label="Resident memory" value={s.resident_bytes === null ? '—' : fmtBytes(s.resident_bytes)} />
        <Stat label="Peak resident memory" value={s.peak_resident_bytes === null ? '—' : fmtBytes(s.peak_resident_bytes)} />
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
    <section className={viewStyles['services-panel-section']}>
      <h2 className={viewStyles['system-stats-panel-subheading']}>Services</h2>
      <Card padding="none" className={viewStyles['services-panel-section-small']}>
        {svc ? (
          <>
            <Row label="HTTP" value={String(svc.http_addr)} ok />
            <Row label="SSH" value={String(svc.ssh_addr)} ok />
            <Row label="Git binary" value={svc.git ? 'present' : 'missing'} ok={!!svc.git} />
            <Row label="Docker" value={svc.docker ? 'present' : 'fallback to exec'} ok={!!svc.docker} muted={!svc.docker} />
            <Row label="Database" value={svc.db_open ? 'open' : 'closed'} ok={!!svc.db_open} />
            <div className="split-header">
              <span className="muted-copy">AI provider</span>
              <span className="inline-controls">
                <span className={svc.ai_enabled ? viewStyles['services-panel-success'] : 'secondary-copy'}>
                  {svc.ai_enabled ? `enabled · ${svc.ai_model}` : t('system.test.disabled')}
                </span>
                {svc.ai_enabled && (
                  <Button variant="ghost" color="neutral" size="small" onClick={testAI} disabled={aiBusy} className={viewStyles['generated-password-card-action']}>
                    {aiBusy ? t('system.test.ai.calling') : t('system.test.ai')}
                  </Button>
                )}
              </span>
            </div>
            <div className="split-header">
              <span className="muted-copy">SMTP</span>
              <span className="inline-controls">
                <span className={svc.smtp_enabled ? viewStyles['services-panel-success'] : 'secondary-copy'}>
                  {svc.smtp_enabled ? 'configured' : t('system.test.disabled')}
                </span>
                {svc.smtp_enabled && (
                  <Button variant="ghost" color="neutral" size="small" onClick={testSMTP} disabled={smtpBusy} className={viewStyles['generated-password-card-action']}>
                    {smtpBusy ? t('system.test.smtp.sending') : t('system.test.smtp')}
                  </Button>
                )}
              </span>
            </div>
          </>
        ) : <span className="secondary-copy">…</span>}
      </Card>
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
    <section className={viewStyles['services-panel-section']}>
      <h2 className={viewStyles['system-stats-panel-subheading']}>Background workers</h2>
      <Card padding="none" className={viewStyles['services-panel-section-small']}>
        {q ? (
          <>
            {q.ci && (
              <>
                <Row label="Online CI runners" value={String(q.ci.online_runners)} ok={q.ci.online_runners > 0} />
                <Row label="CI queue depth" value={String(q.ci.queue_depth)} ok />
                <Row label="CI active jobs" value={String(q.ci.running_jobs)} ok />
              </>
            )}
            {q.webhooks && (
              <Row label="Webhooks" value={`${q.webhooks.pending} active · ${q.webhooks.recent_failed} failing`} ok={q.webhooks.recent_failed === 0} muted={q.webhooks.recent_failed > 0} />
            )}
            {q.imports && (
              <Row label="Active imports" value={String(q.imports.active)} ok={q.imports.active === 0} />
            )}
          </>
        ) : <span className="secondary-copy">…</span>}
      </Card>
    </section>
  )
}

function StoragePanel() {
  const [data, setData] = useState<{ top_repos: RepoSize[]; refreshed_at: string } | null>(null)
  useEffect(() => { SystemAPI.storage().then(setData).catch(() => {}) }, [])
  return (
    <section className={viewStyles['services-panel-section']}>
      <div className={viewStyles['admin-panel-split']}>
        <h2 className={viewStyles['system-stats-panel-subheading']}>Top repositories by disk size</h2>
        <Button variant="ghost" color="neutral" size="small" className={viewStyles['generated-password-card-action']} onClick={() => SystemAPI.storage().then(setData)}>Refresh</Button>
      </div>
      <Card padding="none" className="rows">
        {!data ? (
          <div className={viewStyles['storage-panel-detail']}>Loading…</div>
        ) : data.top_repos.length === 0 ? (
          <div className={viewStyles['storage-panel-detail']}>No repos on disk yet.</div>
        ) : (
          data.top_repos.map((r) => (
            <Link to={`/${r.owner}/${r.name}`} key={`${r.owner}/${r.name}`} className={`row-hover ${viewStyles['storage-panel-toolbar']}`}>
              <span className="code-copy">{r.owner}/<span className={viewStyles['repos-list-detail-2']}>{r.name}</span></span>
              <span className={viewStyles['storage-panel-identifier']}>{fmtBytes(r.bytes)}</span>
            </Link>
          ))
        )}
      </Card>
      {data && <div className={viewStyles['storage-panel-detail-muted']}>Refreshed {new Date(data.refreshed_at).toLocaleTimeString()} · 30s cache</div>}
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
    <section className={viewStyles['services-panel-section']}>
      <div className={viewStyles['admin-panel-split']}>
        <h2 className={viewStyles['system-stats-panel-subheading']}>Backups</h2>
        <div className="inline-controls">
          <div className={viewStyles['backups-panel-field-label']}><Checkbox checked={verify} onChange={(checked) => setVerify(checked)}>Verify integrity</Checkbox></div>
          <span className="quiet-caption">Keep:</span>
          <Input
            type="number" min={1} max={365}
            value={keep} onChange={(e) => setKeep(parseInt(e.target.value, 10) || 1)}
            className={viewStyles['backups-panel-field']}
          />
          <Button variant="ghost" color="neutral" size="small" className={viewStyles['generated-password-card-action']} onClick={prune}>Prune older</Button>
          <Button variant="outline" color="neutral" size="small" className={viewStyles['generated-password-card-action']} disabled={busy} onClick={create}>
            {busy ? 'Creating…' : 'Create backup now'}
          </Button>
        </div>
      </div>
      {err && <div className="validation-message">{err}</div>}
      <Card padding="none" className="rows">
        {list === null ? (
          <div className={viewStyles['storage-panel-detail']}>Loading…</div>
        ) : list.length === 0 ? (
          <div className={viewStyles['storage-panel-detail']}>
            No backups yet. Click <span className={viewStyles['activity-feed-emphasis']}>Create backup now</span> to snapshot the data dir.
            Or set <code className={viewStyles['create-user-form-field']}>FORGED_BACKUP_SCHEDULE_HOURS</code> to enable auto-backups.
          </div>
        ) : (
          list.map((b) => (
            <div key={b.name} className={viewStyles['backups-panel-toolbar']}>
              <div className="flexible-content">
                <div className={viewStyles['create-user-form-field']}>{b.name}</div>
                <div className="quiet-caption">
                  {fmtBytes(b.bytes)} · <RelativeTime date={b.created_at} />
                  {verify && b.entries !== undefined && <> · {b.entries} entries</>}
                  {verify && b.healthy === false && <span className={viewStyles['backups-panel-status']}>· corrupt: {b.error}</span>}
                  {verify && b.healthy && <span className={viewStyles['backups-panel-status-2']}>· healthy</span>}
                </div>
              </div>
              <TextLink className={viewStyles['generated-password-card-action']} href={SystemAPI.backupDownloadURL(b.name)} download>Download</TextLink>
              <Button variant="ghost" color="neutral" size="small" className="validation-caption" onClick={() => del(b.name)}>Delete</Button>
            </div>
          ))
        )}
      </Card>
    </section>
  )
}

function LogsPanel() {
  const t = useT()
  const [revealed, setRevealed] = useState(false)
  const [lines, setLines] = useState<SystemLog[]>([])
  const [paused, setPaused] = useState(false)
  const lastSeq = useRef(0)
  const boxRef = useRef<HTMLDivElement | null>(null)

  useEffect(() => {
    if (!revealed) return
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
  }, [paused, revealed])

  useEffect(() => {
    if (revealed && !paused && boxRef.current) {
      boxRef.current.scrollTop = boxRef.current.scrollHeight
    }
  }, [lines, paused, revealed])

  return (
    <section className={viewStyles['services-panel-section']}>
      <div className={viewStyles['admin-panel-split']}>
        <h2 className={viewStyles['system-stats-panel-subheading']}>Recent logs (live tail)</h2>
        <div className={viewStyles['logs-panel-row']}>
          <Button variant="outline" color="neutral" size="small" onClick={() => setRevealed((r) => !r)}>
            {revealed ? t('admin.ops.hideLogs') : t('admin.ops.revealLogs')}
          </Button>
          {revealed && (
            <>
              <Button variant="ghost" color="neutral" size="small" onClick={() => setPaused((p) => !p)}>{paused ? 'Resume' : 'Pause'}</Button>
              <Button variant="ghost" color="neutral" size="small" onClick={() => setLines([])}>Clear</Button>
            </>
          )}
        </div>
      </div>
      {revealed && (
      <Card padding="none" ref={boxRef} className={viewStyles['logs-panel-viewport']}>
        {lines.length === 0 ? (
          <div className="secondary-copy">No log lines yet.</div>
        ) : (
          lines.map((l) => (
            <div key={l.seq} className={viewStyles['logs-panel-content']}>
              <span className="secondary-copy">{new Date(l.time).toISOString().slice(11, 23)}</span>{' '}
              <span className={
                l.level === 'ERROR' ? viewStyles['logs-panel-error'] :
                l.level === 'WARN' ? viewStyles['logs-panel-warning'] :
                l.level === 'DEBUG' ? 'secondary-copy' : viewStyles['services-panel-success']
              }>{l.level}</span>{' '}
              <span className={viewStyles['activity-feed-emphasis']}>{l.msg}</span>
              {l.attrs && <span className="muted-copy">  {l.attrs}</span>}
            </div>
          ))
        )}
      </Card>
      )}
    </section>
  )
}

function ConfigPanel() {
  const [cfg, setCfg] = useState<SystemConfig | null>(null)
  useEffect(() => { SystemAPI.config().then(setCfg).catch(() => {}) }, [])
  return (
    <section className={viewStyles['services-panel-section']}>
      <h2 className={viewStyles['system-stats-panel-subheading']}>Configuration (read-only)</h2>
      <Card padding="none" className={viewStyles['config-panel-detail']}>
        {!cfg ? <span className="secondary-copy">…</span> : (
          <table className={viewStyles['config-panel-table']}>
            <tbody className="rows-table">
              {Object.keys(cfg).sort().map((k) => (
                <tr key={k}>
                  <td className={viewStyles['config-panel-cell']}>{k}</td>
                  <td className={viewStyles['config-panel-cell-2']}>{String(cfg[k])}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>
    </section>
  )
}

function Row({ label, value, ok, muted }: { label: string; value: string; ok?: boolean; muted?: boolean }) {
  return (
    <div className="split-header">
      <span className="muted-copy">{label}</span>
      <span className={
        muted ? 'secondary-copy' :
        ok ? viewStyles['services-panel-success'] : viewStyles['logs-panel-error']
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
