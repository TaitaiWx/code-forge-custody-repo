import { FormEvent, useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import {
  Account as AccountAPI,
  ApiError,
  Auth,
  EmailVerify,
  GPG,
  LoginHistory,
  NotifPrefsAPI,
  RecoveryCodes,
  SavedReplies,
  Sessions,
  TOTP,
  type ActiveSession,
  type LoginRecord,
  type NotifPrefs,
  type SavedReply,
  type User,
} from '../api'
import { useToast } from '../components/Toast'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import { confirm } from '../components/Confirm'
import PasskeySettings from '../components/PasskeySettings'
import IdentitySettings from '../components/IdentitySettings'

export default function AccountPage() {
  const [me, setMe] = useState<User | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => {
    Auth.me().then(setMe).catch(() => setMe(null))
  }, [])

  if (!me) return <div className="text-sm text-fg-subtle">Loading…</div>

  return (
    <div className="space-y-10 max-w-2xl">
      <AccountHeader />
      <ProfileForm me={me} onUpdate={setMe} />
      <PasswordForm />
      <TOTPSection />
      <PasskeySettings />
      <IdentitySettings />
      <RecoveryCodesSection />
      <SessionsSection />
      <NotifPrefsSection />
      <LoginHistorySection />
      <GPGSection />
      <SavedRepliesSection />
      <DeleteAccountForm me={me} />
      {error && <div className="text-sm text-red-400">{error}</div>}
    </div>
  )
}

function AccountHeader() {
  const t = useT()
  useDocumentTitle(t('account.title'))
  return <h1 className="text-xl font-semibold">{t('account.title')}</h1>
}

function TOTPSection() {
  const t = useT()
  const [enabled, setEnabled] = useState<boolean | null>(null)
  const [secret, setSecret] = useState<string | null>(null)
  const [otpauth, setOtpauth] = useState<string>('')
  const [code, setCode] = useState('')
  const [msg, setMsg] = useState<string | null>(null)
  async function refresh() {
    try { const r = await TOTP.status(); setEnabled(r.enabled) } catch {}
  }
  useEffect(() => { refresh() }, [])
  async function enroll() {
    setMsg(null)
    try { const r = await TOTP.enroll(); setSecret(r.secret); setOtpauth(r.otpauth_url) }
    catch (e) { setMsg(e instanceof ApiError ? e.message : 'failed') }
  }
  async function verify() {
    setMsg(null)
    try { await TOTP.verify(code); setSecret(null); setCode(''); refresh(); setMsg('2FA enabled.') }
    catch (e) { setMsg(e instanceof ApiError ? e.message : 'verify failed') }
  }
  async function disable() {
    setMsg(null)
    try { await TOTP.disable(code); setCode(''); refresh(); setMsg('2FA disabled.') }
    catch (e) { setMsg(e instanceof ApiError ? e.message : 'disable failed') }
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">{t('account.totp.title')}</h2>
      <div className="panel p-5 space-y-4">
        {enabled === null ? <div className="text-sm text-fg-subtle">…</div> : enabled ? (
          <>
            <div className="text-sm text-emerald-400">{t('account.totp.enabled')}</div>
            <div>
              <label className="label">{t('account.totp.code')}</label>
              <input value={code} onChange={(e) => setCode(e.target.value)} className="input font-mono w-32" placeholder="123456" />
            </div>
            <button onClick={disable} className="btn-secondary text-red-400 border-red-900/50">{t('account.totp.disable')}</button>
          </>
        ) : secret ? (
          <>
            <div className="text-sm text-fg-muted">{t('account.totp.scan')}</div>
            <code className="block bg-bg-subtle border border-line p-2 rounded font-mono text-xs break-all">{otpauth}</code>
            <div className="text-xs text-fg-subtle font-mono">{secret}</div>
            <div>
              <label className="label">{t('account.totp.code')}</label>
              <input value={code} onChange={(e) => setCode(e.target.value)} className="input font-mono w-32" placeholder="123456" />
            </div>
            <button onClick={verify} className="btn-primary" disabled={!code}>{t('account.totp.confirm')}</button>
          </>
        ) : (
          <>
            <button onClick={enroll} className="btn-primary">{t('account.totp.enroll')}</button>
          </>
        )}
        {msg && <div className="text-sm text-fg">{msg}</div>}
      </div>
    </section>
  )
}

function GPGSection() {
  const t = useT()
  const [list, setList] = useState<{ id: number; key_id: string; fingerprint: string; emails: string }[]>([])
  const [armored, setArmored] = useState('')
  const [msg, setMsg] = useState<string | null>(null)
  async function refresh() { try { setList((await GPG.list()) ?? []) } catch {} }
  useEffect(() => { refresh() }, [])
  async function add() {
    setMsg(null)
    try { const r = await GPG.add(armored); setMsg(`Added: ${r.fingerprint}`); setArmored(''); refresh() }
    catch (e) { setMsg(e instanceof ApiError ? e.message : 'add failed') }
  }
  async function del(id: number) {
    if (!(await confirm(t('common.delete') + '?'))) return
    await GPG.remove(id); refresh()
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">{t('account.gpg.title')}</h2>
      <div className="panel p-5 space-y-3">
        <textarea value={armored} onChange={(e) => setArmored(e.target.value)} className="input font-mono text-xs h-32" placeholder="-----BEGIN PGP PUBLIC KEY BLOCK-----..." />
        <button onClick={add} className="btn-primary" disabled={!armored.trim()}>{t('common.create')}</button>
        {msg && <div className="text-sm text-fg-muted">{msg}</div>}
      </div>
      <div className="panel rows">
        {list.length === 0 ? <div className="p-4 text-sm text-fg-subtle">—</div> : list.map((k) => (
          <div key={k.id} className="p-3 flex items-center justify-between text-sm">
            <div>
              <div className="font-mono">{k.key_id}</div>
              <div className="text-xs text-fg-subtle font-mono">{k.fingerprint}</div>
              {k.emails && <div className="text-xs text-fg-muted">{k.emails}</div>}
            </div>
            <button onClick={() => del(k.id)} className="btn-ghost text-red-400 text-xs">{t('common.delete')}</button>
          </div>
        ))}
      </div>
    </section>
  )
}

function ProfileForm({ me, onUpdate }: { me: User; onUpdate: (u: User) => void }) {
  const t = useT()
  const toast = useToast()
  const [email, setEmail] = useState(me.email)
  const [error, setError] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)
  const [sending, setSending] = useState(false)
  async function save(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSaved(false)
    try {
      const u = await AccountAPI.updateEmail(email.trim())
      onUpdate(u)
      setSaved(true)
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  async function sendVerify() {
    setSending(true)
    try {
      const r = await EmailVerify.send()
      if (r.sent) {
        toast.success(t('account.email.send'))
      } else if (r.link) {
        // SMTP not configured — show the link
        toast.info('Dev mode: ' + r.link)
      }
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally { setSending(false) }
  }
  const verified = me.email_verified === true
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">{t('account.profile')}</h2>
      <form onSubmit={save} className="panel p-5 space-y-3">
        <div>
          <label className="label">{t('account.username')}</label>
          <input value={me.username} disabled className="input opacity-60 cursor-not-allowed" />
        </div>
        <div>
          <label className="label">
            {t('account.email')}
            {verified ? (
              <span className="ml-2 text-[10px] uppercase tracking-wider text-emerald-400">{t('account.email.verified')}</span>
            ) : (
              <span className="ml-2 text-[10px] uppercase tracking-wider text-amber-400">{t('account.email.unverified')}</span>
            )}
          </label>
          <input value={email} onChange={(e) => setEmail(e.target.value)} className="input" type="email" required />
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        {saved && <div className="text-sm text-emerald-400">{t('common.save')}d.</div>}
        <div className="flex justify-between items-center">
          {!verified ? (
            <button type="button" onClick={sendVerify} disabled={sending} className="btn-ghost text-xs">
              {t('account.email.send')}
            </button>
          ) : <span />}
          <button type="submit" className="btn-primary">{t('common.save')}</button>
        </div>
      </form>
    </section>
  )
}

function PasswordForm() {
  const t = useT()
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [confirm, setConfirm] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)
  async function save(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSaved(false)
    if (next !== confirm) {
      setError(t('reset.mismatch'))
      return
    }
    try {
      await AccountAPI.changePassword(current, next)
      setSaved(true)
      setCurrent('')
      setNext('')
      setConfirm('')
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">{t('account.password.title')}</h2>
      <form onSubmit={save} className="panel p-5 space-y-3">
        <div>
          <label className="label">{t('account.password.current')}</label>
          <input value={current} onChange={(e) => setCurrent(e.target.value)} className="input" type="password" required />
        </div>
        <div>
          <label className="label">{t('account.password.new')}</label>
          <input value={next} onChange={(e) => setNext(e.target.value)} className="input" type="password" minLength={8} required />
        </div>
        <div>
          <label className="label">{t('account.password.confirm')}</label>
          <input value={confirm} onChange={(e) => setConfirm(e.target.value)} className="input" type="password" minLength={8} required />
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        {saved && <div className="text-sm text-emerald-400">{t('common.save')}</div>}
        <div className="flex justify-end">
          <button type="submit" className="btn-primary">{t('account.password.change')}</button>
        </div>
      </form>
    </section>
  )
}

function SavedRepliesSection() {
  const t = useT()
  const [list, setList] = useState<SavedReply[]>([])
  const [title, setTitle] = useState('')
  const [body, setBody] = useState('')
  const [error, setError] = useState<string | null>(null)
  async function refresh() {
    try { setList((await SavedReplies.list()) ?? []) } catch {}
  }
  useEffect(() => { refresh() }, [])
  async function add(e: FormEvent) {
    e.preventDefault()
    setError(null)
    try { await SavedReplies.create(title.trim(), body); setTitle(''); setBody(''); refresh() }
    catch (e) { setError(e instanceof ApiError ? e.message : 'Failed') }
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">{t('account.replies.title')}</h2>
      <form onSubmit={add} className="panel p-5 space-y-3">
        <div>
          <label className="label">{t('common.create')}</label>
          <input value={title} onChange={(e) => setTitle(e.target.value)} className="input font-mono" placeholder="lgtm" required />
        </div>
        <div>
          <label className="label">Markdown</label>
          <textarea value={body} onChange={(e) => setBody(e.target.value)} className="input font-mono text-xs h-24" required />
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        <div className="flex justify-end">
          <button type="submit" className="btn-primary" disabled={!title.trim() || !body.trim()}>{t('common.create')}</button>
        </div>
      </form>
      <div className="panel rows">
        {list.length === 0 ? <div className="p-4 text-sm text-fg-subtle">—</div> : list.map((r) => (
          <div key={r.id} className="p-3 flex items-start justify-between gap-3">
            <div className="flex-1 min-w-0">
              <div className="text-sm font-medium font-mono">{r.title}</div>
              <div className="text-xs text-fg-muted mt-1 whitespace-pre-wrap break-words">{r.body}</div>
            </div>
            <button
              onClick={async () => { if (await confirm(t('common.delete') + '?')) { await SavedReplies.remove(r.id); refresh() } }}
              className="btn-ghost text-red-400 text-xs"
            >
              {t('common.delete')}
            </button>
          </div>
        ))}
      </div>
    </section>
  )
}

function DeleteAccountForm({ me }: { me: User }) {
  const t = useT()
  const [pw, setPw] = useState('')
  const [error, setError] = useState<string | null>(null)
  const navigate = useNavigate()
  async function del(e: FormEvent) {
    e.preventDefault()
    setError(null)
    if (!(await confirm(`${t('account.delete.title')} "${me.username}"?`))) return
    try {
      await AccountAPI.deleteAccount(pw)
      navigate('/login', { replace: true })
      window.location.reload()
    } catch (e) {
      setError(e instanceof ApiError ? e.message : 'Failed')
    }
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold text-red-400">{t('account.delete.title')}</h2>
      <form onSubmit={del} className="panel p-5 border-red-900/40 bg-red-950/10 space-y-3">
        <div className="text-xs text-fg-muted">{t('account.delete.warning')}</div>
        <div>
          <label className="label">{t('login.password')}</label>
          <input value={pw} onChange={(e) => setPw(e.target.value)} className="input" type="password" required />
        </div>
        {error && <div className="text-sm text-red-400">{error}</div>}
        <div className="flex justify-end">
          <button type="submit" className="btn-secondary text-red-400 border-red-900/50">{t('account.delete.title')}</button>
        </div>
      </form>
    </section>
  )
}

function RecoveryCodesSection() {
  const t = useT()
  const toast = useToast()
  const [status, setStatus] = useState<{ unused: number; total: number } | null>(null)
  const [codes, setCodes] = useState<string[] | null>(null)
  const [busy, setBusy] = useState(false)
  async function refresh() {
    try { setStatus(await RecoveryCodes.status()) } catch {}
  }
  useEffect(() => { refresh() }, [])
  async function generate() {
    if (!(await confirm(t('account.totp.recovery.regen') + '?'))) return
    setBusy(true)
    try {
      const r = await RecoveryCodes.generate()
      setCodes(r.codes)
      toast.success(`已生成 ${r.codes.length} 个新恢复码`)
      refresh()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally { setBusy(false) }
  }
  function copyAll() {
    if (!codes) return
    navigator.clipboard.writeText(codes.join('\n'))
    toast.success(t('common.copied'))
  }
  return (
    <section className="space-y-4">
      <h2 className="text-lg font-semibold">{t('account.totp.recovery')}</h2>
      <div className="panel p-5 space-y-3">
        <p className="text-xs text-fg-muted">{t('account.totp.recovery.help')}</p>
        {status && (
          <div className="text-sm">{t('account.totp.recovery.status', { unused: status.unused, total: status.total })}</div>
        )}
        {codes && (
          <div className="bg-bg-subtle border border-line rounded p-3 font-mono text-xs grid grid-cols-2 gap-2">
            {codes.map((c) => <div key={c}>{c}</div>)}
          </div>
        )}
        <div className="flex gap-2">
          <button onClick={generate} className="btn-secondary text-xs" disabled={busy}>{t('account.totp.recovery.regen')}</button>
          {codes && <button onClick={copyAll} className="btn-ghost text-xs">{t('common.copied').replace('已', '')}</button>}
        </div>
      </div>
    </section>
  )
}

function SessionsSection() {
  const t = useT()
  const toast = useToast()
  const [list, setList] = useState<ActiveSession[] | null>(null)
  async function refresh() {
    try { setList(await Sessions.list()) } catch {}
  }
  useEffect(() => { refresh() }, [])
  async function revoke(id: string) {
    if (!(await confirm(t('account.sessions.revoke') + '?'))) return
    try { await Sessions.revoke(id); toast.success('Revoked'); refresh() }
    catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  async function revokeOthers() {
    if (!(await confirm(t('account.sessions.revokeOthers') + '?'))) return
    try {
      const r = await Sessions.revokeOthers()
      toast.success(`Revoked ${r.revoked} session(s)`)
      refresh()
    } catch (e) { toast.error(e instanceof ApiError ? e.message : 'Failed') }
  }
  return (
    <section className="space-y-4">
      <div className="flex items-baseline justify-between">
        <h2 className="text-lg font-semibold">{t('account.sessions.title')}</h2>
        <button onClick={revokeOthers} className="btn-ghost text-xs text-red-400">{t('account.sessions.revokeOthers')}</button>
      </div>
      <p className="text-xs text-fg-muted">{t('account.sessions.help')}</p>
      <div className="panel rows">
        {list === null ? (
          <div className="p-4 text-sm text-fg-subtle">{t('common.loading')}</div>
        ) : list.length === 0 ? (
          <div className="p-4 text-sm text-fg-subtle">—</div>
        ) : list.map((s) => (
          <div key={s.id} className="p-3 flex items-center justify-between gap-3 text-sm">
            <div className="min-w-0 flex-1">
              <div className="font-mono text-xs">
                {s.id}
                {s.current && <span className="ml-2 text-emerald-400 text-[10px] uppercase tracking-wider">{t('account.sessions.current')}</span>}
              </div>
              <div className="text-xs text-fg-subtle">
                {s.ip || '—'} · {s.user_agent ? truncate(s.user_agent, 60) : '—'}
              </div>
              <div className="text-[11px] text-fg-subtle">
                last seen {new Date(s.last_seen_at).toLocaleString()}
              </div>
            </div>
            {!s.current && (
              <button onClick={() => revoke(s.id)} className="btn-ghost text-red-400 text-xs">{t('account.sessions.revoke')}</button>
            )}
          </div>
        ))}
      </div>
    </section>
  )
}

function truncate(s: string, n: number): string {
  return s.length > n ? s.slice(0, n) + '…' : s
}

// Round 26: per-user notification preferences. Granular event toggles +
// digest cadence (off / daily / weekly).
function NotifPrefsSection() {
  const t = useT()
  const toast = useToast()
  const [p, setP] = useState<NotifPrefs | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => { NotifPrefsAPI.get().then(setP).catch(() => {}) }, [])

  if (!p) return null

  function toggle<K extends keyof NotifPrefs>(key: K, val: NotifPrefs[K]) {
    setP({ ...p!, [key]: val })
  }
  async function save() {
    if (!p) return
    setBusy(true)
    try {
      await NotifPrefsAPI.set(p)
      toast.success(t('common.saved'))
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'save failed')
    } finally { setBusy(false) }
  }

  const events: Array<{ key: Exclude<keyof NotifPrefs, 'user_id' | 'digest_cadence'>; label: string }> = [
    { key: 'pr_review_request', label: t('notif.prReviewRequest') },
    { key: 'pr_assigned',       label: t('notif.prAssigned') },
    { key: 'pr_comment',        label: t('notif.prComment') },
    { key: 'pr_merged',         label: t('notif.prMerged') },
    { key: 'issue_assigned',    label: t('notif.issueAssigned') },
    { key: 'issue_comment',     label: t('notif.issueComment') },
    { key: 'issue_closed',      label: t('notif.issueClosed') },
    { key: 'push',              label: t('notif.push') },
    { key: 'ci_failed',         label: t('notif.ciFailed') },
    { key: 'ci_succeeded',      label: t('notif.ciSucceeded') },
  ]

  return (
    <section>
      <h2 className="text-base font-semibold mb-2">{t('notifprefs.title')}</h2>
      <p className="text-xs text-fg-muted mb-3">{t('notif.help')}</p>
      <div className="panel p-4 space-y-3">
        <div className="grid grid-cols-2 gap-y-2 gap-x-6 text-sm">
          {events.map((e) => (
            <label key={e.key} className="flex items-center gap-2 cursor-pointer">
              <input type="checkbox"
                checked={Boolean(p[e.key])}
                onChange={(ev) => toggle(e.key, ev.target.checked)} />
              <span>{e.label}</span>
            </label>
          ))}
        </div>
        <div className="rounded-md bg-bg-subtle p-3 flex items-center gap-3 text-sm">
          <span>{t('notif.digestCadence')}:</span>
          <select className="input py-1 text-sm w-auto"
            value={p.digest_cadence}
            onChange={(e) => toggle('digest_cadence', e.target.value as NotifPrefs['digest_cadence'])}>
            <option value="off">{t('notif.digestOff')}</option>
            <option value="daily">{t('notif.digestDaily')}</option>
            <option value="weekly">{t('notif.digestWeekly')}</option>
          </select>
        </div>
        <button onClick={save} disabled={busy} className="btn-primary text-sm">
          {busy ? t('common.saving') : t('common.save')}
        </button>
      </div>
    </section>
  )
}

// Round 25: per-user login history with success / failure + IP / UA / method.
function LoginHistorySection() {
  const t = useT()
  const [rows, setRows] = useState<LoginRecord[] | null>(null)
  useEffect(() => { LoginHistory.list(50).then(setRows).catch(() => setRows([])) }, [])
  if (rows === null) return <div className="text-xs text-fg-subtle">{t('common.loading')}</div>
  return (
    <section>
      <h2 className="text-base font-semibold mb-2">{t('account.loginHistory')}</h2>
      <p className="text-xs text-fg-muted mb-3">{t('account.loginHistoryHelp')}</p>
      {rows.length === 0 ? (
        <div className="text-xs text-fg-subtle">{t('account.loginHistoryEmpty')}</div>
      ) : (
        <div className="panel rows text-sm">
          {rows.map((r) => (
            <div key={r.id} className="px-3 py-2 grid grid-cols-12 gap-2 text-[12px]">
              <div className="col-span-3 font-mono text-fg-subtle">{new Date(r.ts).toLocaleString()}</div>
              <div className={'col-span-1 ' + (r.success ? 'text-emerald-400' : 'text-red-400')}>
                {r.success ? '✓' : '✗'}
              </div>
              <div className="col-span-2 font-mono text-xs">{r.method}</div>
              <div className="col-span-3 text-fg-muted">{r.ip}</div>
              <div className="col-span-3 text-fg-subtle truncate" title={r.user_agent || r.fail_reason}>
                {r.fail_reason || truncate(r.user_agent, 40)}
              </div>
            </div>
          ))}
        </div>
      )}
    </section>
  )
}
