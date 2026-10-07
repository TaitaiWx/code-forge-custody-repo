import { FormEvent, useEffect, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { ApiError, Setup, type User } from '../api'
import { useT } from '../i18n'
import PasswordStrength from '../components/PasswordStrength'

// First-run wizard. Mounted only when /api/setup/status returns needs_setup=true.
// Renders BEFORE auth so it doesn't redirect to /login.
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
    <div className="min-h-screen flex items-center justify-center px-4 bg-bg-subtle">
      <form onSubmit={submit} className="w-full max-w-md space-y-5 panel p-6 sm:p-8">
        <div>
          <div className="text-3xl font-semibold tracking-tight">forged</div>
          <div className="text-sm text-fg-muted mt-2">{t('setup.title')}</div>
          <div className="text-xs text-fg-subtle mt-3">{t('setup.help')}</div>
        </div>
        <div>
          <label className="label">{t('setup.username')}</label>
          <input value={username} onChange={(e) => setUsername(e.target.value)} className="input font-mono" required pattern="[A-Za-z][\w-]*" autoFocus />
        </div>
        <div>
          <label className="label">{t('setup.email')}</label>
          <input type="email" value={email} onChange={(e) => setEmail(e.target.value)} className="input" required />
        </div>
        <div>
          <label className="label">{t('setup.password')}</label>
          <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} className="input" minLength={8} required />
          <PasswordStrength password={password} />
        </div>
        <div>
          <label className="label">{t('reset.confirm')}</label>
          <input type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)} className="input" minLength={8} required />
        </div>
        {err && <div className="text-sm text-red-400">{err}</div>}
        <button type="submit" disabled={busy} className="btn-primary w-full">
          {busy ? t('setup.creating') : t('setup.submit')}
        </button>
      </form>
    </div>
  )
}

// Helper hook so App can quickly check if setup is required.
export function useNeedsSetup(): { loading: boolean; needs: boolean | null } {
  const [s, setS] = useState<{ loading: boolean; needs: boolean | null }>({ loading: true, needs: null })
  useEffect(() => {
    Setup.status()
      .then((r) => setS({ loading: false, needs: r.needs_setup }))
      .catch(() => setS({ loading: false, needs: false }))
  }, [])
  return s
}
