import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ApiError, Register, SiteInfo, type User } from '../api'
import { useT } from '../i18n'
import PasswordStrength from '../components/PasswordStrength'

export default function RegisterPage({ onLogin }: { onLogin: (u: User) => void }) {
  const t = useT()
  const navigate = useNavigate()
  const [allowed, setAllowed] = useState<boolean | null>(null)
  const [username, setUsername] = useState('')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  useEffect(() => {
    SiteInfo.get().then((s) => setAllowed(s.allow_registration)).catch(() => setAllowed(false))
  }, [])

  async function submit(e: FormEvent) {
    e.preventDefault()
    setErr(null)
    if (password !== confirm) { setErr(t('reset.mismatch')); return }
    setBusy(true)
    try {
      const u = await Register.signup({ username: username.trim(), email: email.trim(), password })
      onLogin(u)
      navigate('/repos', { replace: true })
    } catch (e) {
      setErr(e instanceof ApiError ? e.message : 'Failed')
    } finally { setBusy(false) }
  }

  if (allowed === null) {
    return <div className="min-h-screen flex items-center justify-center text-fg-subtle">{t('common.loading')}</div>
  }

  return (
    <div className="min-h-screen flex items-center justify-center px-4">
      <div className="w-full max-w-sm space-y-5 panel p-6 sm:p-8">
        <div>
          <div className="text-2xl font-semibold tracking-tight">forged</div>
          <div className="text-sm text-fg-muted mt-1">{t('register.title')}</div>
        </div>
        {!allowed ? (
          <>
            <div className="text-sm text-amber-300 bg-amber-950/20 border border-amber-900/40 rounded px-3 py-2">
              {t('register.disabled')}
            </div>
            <Link to="/login" className="block text-center text-xs text-fg-muted hover:text-accent">{t('forgot.back')}</Link>
          </>
        ) : (
          <form onSubmit={submit} className="space-y-4">
            <div>
              <label className="label">{t('register.username')}</label>
              <input value={username} onChange={(e) => setUsername(e.target.value)} className="input font-mono" autoFocus required pattern="[A-Za-z][\w-]*" />
            </div>
            <div>
              <label className="label">{t('register.email')}</label>
              <input type="email" value={email} onChange={(e) => setEmail(e.target.value)} className="input" required />
            </div>
            <div>
              <label className="label">{t('register.password')}</label>
              <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} className="input" minLength={8} required />
              <PasswordStrength password={password} />
            </div>
            <div>
              <label className="label">{t('reset.confirm')}</label>
              <input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} className="input" minLength={8} required />
            </div>
            {err && <div className="text-sm text-red-400">{err}</div>}
            <button type="submit" disabled={busy} className="btn-primary w-full">
              {busy ? t('register.signing') : t('register.submit')}
            </button>
            <div className="text-center text-xs text-fg-muted">
              {t('register.have')} <Link to="/login" className="text-accent">{t('register.signin')}</Link>
            </div>
          </form>
        )}
      </div>
    </div>
  )
}
