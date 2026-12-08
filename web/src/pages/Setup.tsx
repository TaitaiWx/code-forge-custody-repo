import { Alert, Button, Card, Input } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { ApiError, Setup, type User } from '../api'
import { useT } from '../i18n'
import PasswordStrength from '../components/PasswordStrength'
import viewStyles from './Setup.module.css'

// First-run wizard mounted when /api/setup/status returns needs_setup=true.
export default function SetupPage({ onLogin }: { onLogin: (u: User) => void }) {
  const t = useT()
  const navigate = useNavigate()
  const [username, setUsername] = useState('admin')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  async function submit(e: FormEvent) {
    e.preventDefault()
    setErr(null)
    if (password !== confirm) { setErr(t('reset.mismatch')); return }
    setBusy(true)
    try {
      const u = await Setup.init({ username: username.trim(), email: email.trim(), password })
      onLogin(u)
      navigate('/repos', { replace: true })
    } catch (e) {
      setErr(e instanceof ApiError ? e.message : 'Setup failed')
    } finally { setBusy(false) }
  }

  return (
    <div className={viewStyles['setup-page-content']}>
      <Card padding="none" className={viewStyles['setup-page-card']}>
        <form onSubmit={submit} className={viewStyles['setup-page-form']}>
          <div>
            <div className={viewStyles['setup-page-content-2']}>forged</div>
            <div className={viewStyles['setup-page-detail']}>{t('setup.title')}</div>
            <div className={viewStyles['setup-page-detail-compact']}>{t('setup.help')}</div>
          </div>
          <div>
            <label className="label">{t('setup.username')}</label>
            <Input value={username} onChange={(e) => setUsername(e.target.value)} className={viewStyles['setup-page-field']} required pattern="[A-Za-z][\w-]*" autoFocus />
          </div>
          <div>
            <label className="label">{t('setup.email')}</label>
            <Input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required />
          </div>
          <div>
            <label className="label">{t('setup.password')}</label>
            <Input type="password" value={password} onChange={(e) => setPassword(e.target.value)} minLength={8} required />
            <PasswordStrength password={password} />
          </div>
          <div>
            <label className="label">{t('reset.confirm')}</label>
            <Input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} minLength={8} required />
          </div>
          {err && <Alert color="danger" variant="subtle" size="small">{err}</Alert>}
          <Button variant="solid" size="small" type="submit" disabled={busy} className={viewStyles['setup-page-action']}>
            {busy ? t('setup.creating') : t('setup.submit')}
          </Button>
        </form>
      </Card>
    </div>
  )
}

export function useNeedsSetup(): { loading: boolean; needs: boolean | null } {
  const [s, setS] = useState<{ loading: boolean; needs: boolean | null }>({ loading: true, needs: null })
  useEffect(() => {
    Setup.status()
      .then((r) => setS({ loading: false, needs: r.needs_setup }))
      .catch(() => setS({ loading: false, needs: false }))
  }, [])
  return s
}
