import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, Recovery } from '../api'
import { useT } from '../i18n'
import PasswordStrength from '../components/PasswordStrength'

export function ForgotPasswordPage() {
  const t = useT()
  const [identifier, setIdentifier] = useState('')
  const [busy, setBusy] = useState(false)
  const [done, setDone] = useState(false)
  async function submit(e: FormEvent) {
    e.preventDefault()
    setBusy(true)
    try {
      const isEmail = identifier.includes('@')
      const id = identifier.trim()
      await Recovery.forgot(isEmail ? { email: id } : { username: id })
    } catch {} // intentionally swallow — endpoint always 202s
    setDone(true)
    setBusy(false)
  }
  return (
    <div className="min-h-screen flex items-center justify-center px-4">
      <div className="w-full max-w-sm space-y-5 panel p-6 sm:p-8">
        <div>
          <div className="text-2xl font-semibold tracking-tight">forged</div>
          <div className="text-sm text-fg-muted mt-1">{t('forgot.title')}</div>
        </div>
        {done ? (
          <>
            <div className="text-sm text-emerald-400 bg-emerald-950/30 border border-emerald-900/40 rounded-md px-3 py-2">
              {t('forgot.sent')}
            </div>
            <Link to="/login" className="text-xs text-fg-muted hover:text-accent block text-center">{t('forgot.back')}</Link>
          </>
        ) : (
          <form onSubmit={submit} className="space-y-4">
            <p className="text-xs text-fg-muted">{t('forgot.help')}</p>
            <div>
              <label className="label">{t('login.username')} / {t('account.email')}</label>
              <input
                autoFocus
                value={identifier}
                onChange={(e) => setIdentifier(e.target.value)}
                className="input"
                required
              />
            </div>
            <button type="submit" disabled={busy || !identifier.trim()} className="btn-primary w-full">
              {t('forgot.submit')}
            </button>
            <Link to="/login" className="text-xs text-fg-muted hover:text-accent block text-center">{t('forgot.back')}</Link>
          </form>
        )}
      </div>
    </div>
  )
}

export function ResetPasswordPage() {
  const t = useT()
  const [params] = useSearchParams()
  const tok = params.get('token') || ''
  const navigate = useNavigate()
  const [pw, setPw] = useState('')
  const [confirm, setConfirm] = useState('')
  const [err, setErr] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  async function submit(e: FormEvent) {
    e.preventDefault()
    setErr(null)
    if (pw !== confirm) { setErr(t('reset.mismatch')); return }
    setBusy(true)
    try {
      await Recovery.reset(tok, pw)
      navigate('/login?reset=1', { replace: true })
    } catch (e) {
      setErr(e instanceof ApiError ? e.message : 'Failed')
    } finally { setBusy(false) }
  }
  return (
    <div className="min-h-screen flex items-center justify-center px-4">
      <form onSubmit={submit} className="w-full max-w-sm space-y-5 panel p-6 sm:p-8">
        <div>
          <div className="text-2xl font-semibold tracking-tight">forged</div>
          <div className="text-sm text-fg-muted mt-1">{t('reset.title')}</div>
        </div>
        <div>
          <label className="label">{t('reset.password')}</label>
          <input value={pw} onChange={(e) => setPw(e.target.value)} type="password" className="input" minLength={8} autoFocus required />
          <PasswordStrength password={pw} />
        </div>
        <div>
          <label className="label">{t('reset.confirm')}</label>
          <input value={confirm} onChange={(e) => setConfirm(e.target.value)} type="password" className="input" minLength={8} required />
        </div>
        {err && <div className="text-sm text-red-400">{err}</div>}
        <button type="submit" disabled={busy} className="btn-primary w-full">{t('reset.submit')}</button>
      </form>
    </div>
  )
}

export function VerifyEmailPage() {
  const t = useT()
  const [params] = useSearchParams()
  const tok = params.get('token') || ''
  const [state, setState] = useState<'loading' | 'ok' | 'fail'>('loading')
  useEffect(() => {
    Recovery.verifyEmail(tok).then(() => setState('ok')).catch(() => setState('fail'))
  }, [tok])
  return (
    <div className="min-h-screen flex items-center justify-center px-4">
      <div className="w-full max-w-sm space-y-5 panel p-6 sm:p-8">
        <div className="text-2xl font-semibold tracking-tight">forged</div>
        <div className="text-sm">
          {state === 'loading' && t('common.loading')}
          {state === 'ok' && <span className="text-emerald-400">{t('verify.ok')}</span>}
          {state === 'fail' && <span className="text-red-400">{t('verify.fail')}</span>}
        </div>
        <Link to="/login" className="btn-secondary w-full text-center">{t('forgot.back')}</Link>
      </div>
    </div>
  )
}
