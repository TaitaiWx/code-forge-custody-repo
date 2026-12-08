import { Alert, Button, Card, Input, LoadingState } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { ApiError, Register, SiteInfo, type User } from '../api'
import { useT } from '../i18n'
import PasswordStrength from '../components/PasswordStrength'
import viewStyles from './Register.module.css'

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
    return <LoadingState size="small" label={t('common.loading')} className={viewStyles['register-page-detail']} />
  }

  return (
    <div className={viewStyles['register-page-content']}>
      <Card padding="none" className={viewStyles['register-page-section']}>
        <div>
          <div className={viewStyles['register-page-content-2']}>forged</div>
          <div className={viewStyles['register-page-detail-small']}>{t('register.title')}</div>
        </div>
        {!allowed ? (
          <>
            <Alert color="warning" variant="subtle" size="small">
              {t('register.disabled')}
            </Alert>
            <Link to="/login" className={viewStyles['register-page-link']}>{t('forgot.back')}</Link>
          </>
        ) : (
          <form onSubmit={submit} className={viewStyles['register-page-form']}>
            <div>
              <label className="label">{t('register.username')}</label>
              <Input value={username} onChange={(e) => setUsername(e.target.value)} className={viewStyles['register-page-field']} autoFocus required pattern="[A-Za-z][\w-]*" />
            </div>
            <div>
              <label className="label">{t('register.email')}</label>
              <Input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required />
            </div>
            <div>
              <label className="label">{t('register.password')}</label>
              <Input type="password" value={password} onChange={(e) => setPassword(e.target.value)} minLength={8} required />
              <PasswordStrength password={password} />
            </div>
            <div>
              <label className="label">{t('reset.confirm')}</label>
              <Input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} minLength={8} required />
            </div>
            {err && <Alert color="danger" variant="subtle" size="small">{err}</Alert>}
            <Button variant="solid" size="small" type="submit" disabled={busy} className={viewStyles['register-page-action']}>
              {busy ? t('register.signing') : t('register.submit')}
            </Button>
            <div className={viewStyles['register-page-detail-centered']}>
              {t('register.have')} <Link to="/login" className={viewStyles['register-page-link-2']}>{t('register.signin')}</Link>
            </div>
          </form>
        )}
      </Card>
    </div>
  )
}
