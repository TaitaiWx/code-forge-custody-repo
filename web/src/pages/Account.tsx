import { Alert, LoadingState, PageHeader, Tab, TabList, TabPanel, Tabs, Button, Card, Checkbox, Input, Select, SelectItem, Textarea } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { useLocation, useNavigate, useSearchParams } from 'react-router-dom'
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
import Credentials from './Settings'
import IdentitySettings from '../components/IdentitySettings'
import viewStyles from './Account.module.css'

const accountTabs = ['security', 'profile', 'sessions', 'preferences', 'credentials'] as const

export default function AccountPage() {
  const t = useT()
  const [params, setParams] = useSearchParams()
  const { hash } = useLocation()
  const selected = new URLSearchParams(hash.slice(1)).has('identity-link')
    ? 'security'
    : accountTabs.find((value) => value === params.get('tab')) ?? 'security'
  const [me, setMe] = useState<User | null>(null)
  const [error, setError] = useState('')
  const [attempt, setAttempt] = useState(0)
  useDocumentTitle(t('account.title'))
  useEffect(() => {
    let current = true
    setError('')
    Auth.me().then((user) => { if (current) setMe(user) }).catch((err: unknown) => {
      if (current) setError(err instanceof Error ? err.message : t('common.failed'))
    })
    return () => { current = false }
  }, [attempt, t])

  return (
    <section className={viewStyles.account}>
      <PageHeader title={t('account.title')} description={me?.email} />
      {error ? <Alert color="danger" action={<Button size="small" onClick={() => setAttempt(attempt + 1)}>{t('workspace.retry')}</Button>}>{error}</Alert>
        : !me ? <LoadingState label={t('common.loading')} />
        : <Tabs activationMode="manual" value={selected} onChange={(value) => setParams(value === 'security' ? {} : { tab: value })} variant="soft">
            <TabList aria-label={t('account.title')}>
              {accountTabs.map((value) => <Tab key={value} value={value}>{t(`account.group.${value}`)}</Tab>)}
            </TabList>
            <TabPanel value="security"><div className={viewStyles.settings}>
              <PasskeySettings /><TOTPSection /><IdentitySettings /><PasswordForm /><RecoveryCodesSection />
            </div></TabPanel>
            <TabPanel value="profile"><div className={viewStyles.settings}>
              <ProfileForm me={me} onUpdate={setMe} /><DeleteAccountForm me={me} />
            </div></TabPanel>
            <TabPanel value="sessions"><div className={viewStyles.settings}><SessionsSection /><LoginHistorySection /></div></TabPanel>
            <TabPanel value="preferences"><div className={viewStyles.settings}><NotifPrefsSection /><SavedRepliesSection /></div></TabPanel>
            <TabPanel value="credentials"><div className={viewStyles.settings}>
              <Credentials admin={me.is_admin} signing={<GPGSection />} />
            </div></TabPanel>
          </Tabs>}
    </section>
  )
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
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['totp-section-subheading']}>{t('account.totp.title')}</h2>
      <Card padding="none" className={viewStyles['totp-section-card']}>
        {enabled === null ? <div className="quiet-copy">…</div> : enabled ? (
          <>
            <div className={viewStyles['totp-section-status']}>{t('account.totp.enabled')}</div>
            <div>
              <label className="label">{t('account.totp.code')}</label>
              <Input value={code} onChange={(e) => setCode(e.target.value)} className={viewStyles['totp-section-field']} placeholder="123456" />
            </div>
            <Button variant="outline" color="neutral" size="small" onClick={disable} className={viewStyles['totp-section-action']}>{t('account.totp.disable')}</Button>
          </>
        ) : secret ? (
          <>
            <div className="supporting-copy">{t('account.totp.scan')}</div>
            <code className={viewStyles['totp-section-code']}>{otpauth}</code>
            <div className={viewStyles['totp-section-detail']}>{secret}</div>
            <div>
              <label className="label">{t('account.totp.code')}</label>
              <Input value={code} onChange={(e) => setCode(e.target.value)} className={viewStyles['totp-section-field']} placeholder="123456" />
            </div>
            <Button variant="solid" size="small" onClick={verify}  disabled={!code}>{t('account.totp.confirm')}</Button>
          </>
        ) : (
          <>
            <Button variant="solid" size="small" onClick={enroll} >{t('account.totp.enroll')}</Button>
          </>
        )}
        {msg && <div className={viewStyles['totp-section-detail-small']}>{msg}</div>}
      </Card>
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
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['totp-section-subheading']}>{t('account.gpg.title')}</h2>
      <Card padding="none" className={viewStyles['gpg-section-section']}>
        <Textarea value={armored} onChange={(e) => setArmored(e.target.value)} className={viewStyles['gpg-section-editor']} placeholder="-----BEGIN PGP PUBLIC KEY BLOCK-----..." />
        <Button variant="solid" size="small" onClick={add}  disabled={!armored.trim()}>{t('common.create')}</Button>
        {msg && <div className="supporting-copy">{msg}</div>}
      </Card>
      <Card padding="none" className="rows">
        {list.length === 0 ? <div className={viewStyles['gpg-section-detail']}>—</div> : list.map((k) => (
          <div key={k.id} className={viewStyles['gpg-section-toolbar']}>
            <div>
              <div className={viewStyles['gpg-section-content']}>{k.key_id}</div>
              <div className={viewStyles['totp-section-detail']}>{k.fingerprint}</div>
              {k.emails && <div className="supporting-caption">{k.emails}</div>}
            </div>
            <Button variant="ghost" color="neutral" size="small" onClick={() => del(k.id)} className="validation-caption">{t('common.delete')}</Button>
          </div>
        ))}
      </Card>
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
        toast.info('Dev mode: ' + r.link)
      }
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally { setSending(false) }
  }
  const verified = me.email_verified === true
  return (
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['totp-section-subheading']}>{t('account.profile')}</h2>
      <form onSubmit={save} className={`panel ${viewStyles['gpg-section-section']}`}>
        <div>
          <label className="label">{t('account.username')}</label>
          <Input value={me.username} disabled className={viewStyles['profile-form-field']} />
        </div>
        <div>
          <label className="label">
            {t('account.email')}
            {verified ? (
              <span className={viewStyles['profile-form-status']}>{t('account.email.verified')}</span>
            ) : (
              <span className={viewStyles['profile-form-unverified']}>{t('account.email.unverified')}</span>
            )}
          </label>
          <Input value={email} onChange={(e) => setEmail(e.target.value)}  type="email" required />
        </div>
        {error && <div className="validation-message">{error}</div>}
        {saved && <div className={viewStyles['totp-section-status']}>{t('common.save')}d.</div>}
        <div className="split-header">
          {!verified ? (
            <Button variant="ghost" color="neutral" size="small" type="button" onClick={sendVerify} disabled={sending} className={viewStyles['profile-form-action']}>
              {t('account.email.send')}
            </Button>
          ) : <span />}
          <Button variant="solid" size="small" type="submit" >{t('common.save')}</Button>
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
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['totp-section-subheading']}>{t('account.password.title')}</h2>
      <form onSubmit={save} className={`panel ${viewStyles['gpg-section-section']}`}>
        <div>
          <label className="label">{t('account.password.current')}</label>
          <Input value={current} onChange={(e) => setCurrent(e.target.value)}  type="password" required />
        </div>
        <div>
          <label className="label">{t('account.password.new')}</label>
          <Input value={next} onChange={(e) => setNext(e.target.value)}  type="password" minLength={8} required />
        </div>
        <div>
          <label className="label">{t('account.password.confirm')}</label>
          <Input value={confirm} onChange={(e) => setConfirm(e.target.value)}  type="password" minLength={8} required />
        </div>
        {error && <div className="validation-message">{error}</div>}
        {saved && <div className={viewStyles['totp-section-status']}>{t('common.save')}</div>}
        <div className={viewStyles['password-form-content']}>
          <Button variant="solid" size="small" type="submit" >{t('account.password.change')}</Button>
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
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['totp-section-subheading']}>{t('account.replies.title')}</h2>
      <form onSubmit={add} className={`panel ${viewStyles['gpg-section-section']}`}>
        <div>
          <label className="label">{t('common.create')}</label>
          <Input value={title} onChange={(e) => setTitle(e.target.value)} className={viewStyles['gpg-section-content']} placeholder="lgtm" required />
        </div>
        <div>
          <label className="label">Markdown</label>
          <Textarea value={body} onChange={(e) => setBody(e.target.value)} className={viewStyles['saved-replies-section-editor']} required />
        </div>
        {error && <div className="validation-message">{error}</div>}
        <div className={viewStyles['password-form-content']}>
          <Button variant="solid" size="small" type="submit"  disabled={!title.trim() || !body.trim()}>{t('common.create')}</Button>
        </div>
      </form>
      <Card padding="none" className="rows">
        {list.length === 0 ? <div className={viewStyles['gpg-section-detail']}>—</div> : list.map((r) => (
          <div key={r.id} className={viewStyles['saved-replies-section-split']}>
            <div className="flexible-content">
              <div className={viewStyles['saved-replies-section-detail']}>{r.title}</div>
              <div className={viewStyles['saved-replies-section-detail-compact']}>{r.body}</div>
            </div>
            <Button variant="ghost" color="neutral" size="small"
              onClick={async () => { if (await confirm(t('common.delete') + '?')) { await SavedReplies.remove(r.id); refresh() } }}
              className="validation-caption"
            >
              {t('common.delete')}
            </Button>
          </div>
        ))}
      </Card>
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
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['delete-account-form-subheading']}>{t('account.delete.title')}</h2>
      <form onSubmit={del} className={`panel ${viewStyles['delete-account-form-form']}`}>
        <div className="supporting-caption">{t('account.delete.warning')}</div>
        <div>
          <label className="label">{t('login.password')}</label>
          <Input value={pw} onChange={(e) => setPw(e.target.value)}  type="password" required />
        </div>
        {error && <div className="validation-message">{error}</div>}
        <div className={viewStyles['password-form-content']}>
          <Button variant="outline" color="neutral" size="small" type="submit" className={viewStyles['totp-section-action']}>{t('account.delete.title')}</Button>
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
    <section className={viewStyles['totp-section-section']}>
      <h2 className={viewStyles['totp-section-subheading']}>{t('account.totp.recovery')}</h2>
      <Card padding="none" className={viewStyles['gpg-section-section']}>
        <p className="supporting-caption">{t('account.totp.recovery.help')}</p>
        {status && (
          <div className={viewStyles['recovery-codes-section-detail']}>{t('account.totp.recovery.status', { unused: status.unused, total: status.total })}</div>
        )}
        {codes && (
          <div className={viewStyles['recovery-codes-section-grid']}>
            {codes.map((c) => <div key={c}>{c}</div>)}
          </div>
        )}
        <div className={viewStyles['recovery-codes-section-row']}>
          <Button variant="outline" color="neutral" size="small" onClick={generate} className={viewStyles['profile-form-action']} disabled={busy}>{t('account.totp.recovery.regen')}</Button>
          {codes && <Button variant="ghost" color="neutral" size="small" onClick={copyAll} className={viewStyles['profile-form-action']}>{t('common.copied').replace('已', '')}</Button>}
        </div>
      </Card>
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
    <section className={viewStyles['totp-section-section']}>
      <div className={viewStyles['sessions-section-split']}>
        <h2 className={viewStyles['totp-section-subheading']}>{t('account.sessions.title')}</h2>
        <Button variant="ghost" color="neutral" size="small" onClick={revokeOthers} className="validation-caption">{t('account.sessions.revokeOthers')}</Button>
      </div>
      <p className="supporting-caption">{t('account.sessions.help')}</p>
      <Card padding="none" className="rows">
        {list === null ? (
          <div className={viewStyles['gpg-section-detail']}>{t('common.loading')}</div>
        ) : list.length === 0 ? (
          <div className={viewStyles['gpg-section-detail']}>—</div>
        ) : list.map((s) => (
          <div key={s.id} className={viewStyles['sessions-section-toolbar']}>
            <div className="flexible-content">
              <div className="inline-code">
                {s.id}
                {s.current && <span className={viewStyles['profile-form-status']}>{t('account.sessions.current')}</span>}
              </div>
              <div className="quiet-caption">
                {s.ip || '—'} · {s.user_agent ? truncate(s.user_agent, 60) : '—'}
              </div>
              <div className={viewStyles['sessions-section-detail']}>
                last seen {new Date(s.last_seen_at).toLocaleString()}
              </div>
            </div>
            {!s.current && (
              <Button variant="ghost" color="neutral" size="small" onClick={() => revoke(s.id)} className="validation-caption">{t('account.sessions.revoke')}</Button>
            )}
          </div>
        ))}
      </Card>
    </section>
  )
}

function truncate(s: string, n: number): string {
  return s.length > n ? s.slice(0, n) + '…' : s
}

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
      <h2 className={viewStyles['notif-prefs-section-subheading']}>{t('notifprefs.title')}</h2>
      <p className={viewStyles['notif-prefs-section-description']}>{t('notif.help')}</p>
      <Card padding="none" className={viewStyles['notif-prefs-section-section']}>
        <div className={viewStyles['notif-prefs-section-grid']}>
          {events.map((e) => (
            <div key={e.key} className={viewStyles['notif-prefs-section-field-label']}><Checkbox checked={Boolean(p[e.key])} onChange={(checked) => toggle(e.key, checked)}><span>{e.label}</span></Checkbox></div>
          ))}
        </div>
        <div className={viewStyles['notif-prefs-section-row']}>
          <span>{t('notif.digestCadence')}:</span>
          <Select size="small" className={viewStyles['notif-prefs-section-choice']}
            value={p.digest_cadence}
            onChange={(value) => toggle('digest_cadence', value as NotifPrefs['digest_cadence'])}>
            <SelectItem value="off">{t('notif.digestOff')}</SelectItem>
            <SelectItem value="daily">{t('notif.digestDaily')}</SelectItem>
            <SelectItem value="weekly">{t('notif.digestWeekly')}</SelectItem>
          </Select>
        </div>
        <Button variant="solid" size="small" onClick={save} disabled={busy} className={viewStyles['recovery-codes-section-detail']}>
          {busy ? t('common.saving') : t('common.save')}
        </Button>
      </Card>
    </section>
  )
}

function LoginHistorySection() {
  const t = useT()
  const [rows, setRows] = useState<LoginRecord[] | null>(null)
  useEffect(() => { LoginHistory.list(50).then(setRows).catch(() => setRows([])) }, [])
  if (rows === null) return <div className="quiet-caption">{t('common.loading')}</div>
  return (
    <section>
      <h2 className={viewStyles['notif-prefs-section-subheading']}>{t('account.loginHistory')}</h2>
      <p className={viewStyles['notif-prefs-section-description']}>{t('account.loginHistoryHelp')}</p>
      {rows.length === 0 ? (
        <div className="quiet-caption">{t('account.loginHistoryEmpty')}</div>
      ) : (
        <Card padding="none" className={`rows ${viewStyles['recovery-codes-section-detail']}`}>
          {rows.map((r) => (
            <div key={r.id} className={viewStyles['login-history-section-grid']}>
              <div className={viewStyles['login-history-section-detail']}>{new Date(r.ts).toLocaleString()}</div>
              <div className={`${viewStyles['login-history-section-content']} ` + (r.success ? viewStyles['login-history-section-success'] : viewStyles['login-history-section-error'])}>
                {r.success ? '✓' : '✗'}
              </div>
              <div className={viewStyles['login-history-section-detail-compact']}>{r.method}</div>
              <div className={viewStyles['login-history-section-detail-muted']}>{r.ip}</div>
              <div className={viewStyles['login-history-section-title']} title={r.user_agent || r.fail_reason}>
                {r.fail_reason || truncate(r.user_agent, 40)}
              </div>
            </div>
          ))}
        </Card>
      )}
    </section>
  )
}
