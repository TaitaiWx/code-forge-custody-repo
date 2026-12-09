import { Button, Card, Input, TextLink } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, Recovery } from '../api'
import { useT } from '../i18n'
import PasswordStrength from '../components/PasswordStrength'
import viewStyles from './Recovery.module.css'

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
    <div className={viewStyles['forgot-password-page-content']}>
      <Card padding="none" className={viewStyles['forgot-password-page-section']}>
        <div>
          <div className={viewStyles['forgot-password-page-content-2']}>forged</div>
          <div className={viewStyles['forgot-password-page-detail']}>{t('forgot.title')}</div>
        </div>
        {done ? (
          <>
            <div className={viewStyles['forgot-password-page-status']}>
              {t('forgot.sent')}
            </div>
            <Link to="/login" className={viewStyles['forgot-password-page-link']}>{t('forgot.back')}</Link>
          </>
        ) : (
          <form onSubmit={submit} className={viewStyles['forgot-password-page-form']}>
            <p className="supporting-caption">{t('forgot.help')}</p>
            <div>
              <label className="label">{t('login.username')} / {t('account.email')}</label>
              <Input
                autoFocus
                value={identifier}
                onChange={(e) => setIdentifier(e.target.value)}

                required
              />
            </div>
            <Button variant="solid" size="small" type="submit" disabled={busy || !identifier.trim()} className={viewStyles['forgot-password-page-action']}>
              {t('forgot.submit')}
            </Button>
            <Link to="/login" className={viewStyles['forgot-password-page-link']}>{t('forgot.back')}</Link>
          </form>
        )}
      </Card>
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
    <div className={viewStyles['forgot-password-page-content']}>
      <form onSubmit={submit} className={`panel ${viewStyles['forgot-password-page-section']}`}>
        <div>
          <div className={viewStyles['forgot-password-page-content-2']}>forged</div>
          <div className={viewStyles['forgot-password-page-detail']}>{t('reset.title')}</div>
        </div>
        <div>
          <label className="label">{t('reset.password')}</label>
          <Input value={pw} onChange={(e) => setPw(e.target.value)} type="password"  minLength={8} autoFocus required />
          <PasswordStrength password={pw} />
        </div>
        <div>
          <label className="label">{t('reset.confirm')}</label>
          <Input value={confirm} onChange={(e) => setConfirm(e.target.value)} type="password"  minLength={8} required />
        </div>
        {err && <div className="validation-message">{err}</div>}
        <Button variant="solid" size="small" type="submit" disabled={busy} className={viewStyles['forgot-password-page-action']}>{t('reset.submit')}</Button>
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
    <div className={viewStyles['forgot-password-page-content']}>
      <Card padding="none" className={viewStyles['forgot-password-page-section']}>
        <div className={viewStyles['forgot-password-page-content-2']}>forged</div>
        <div className={viewStyles['verify-email-page-detail']}>
          {state === 'loading' && t('common.loading')}
          {state === 'ok' && <span className={viewStyles['verify-email-page-status']}>{t('verify.ok')}</span>}
          {state === 'fail' && <span className={viewStyles['verify-email-page-status-error']}>{t('verify.fail')}</span>}
        </div>
        <TextLink asChild className={viewStyles['verify-email-page-link']}><Link to="/login">{t('forgot.back')}</Link></TextLink>
      </Card>
    </div>
  )
}
