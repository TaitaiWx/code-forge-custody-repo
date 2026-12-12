import { Alert, Button, FormField, Input } from 'minerva-design'
import { type FormEvent, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { ApiError, Register, Setup, type User } from '../api'
import { useT } from '../i18n'
import PasswordStrength from './PasswordStrength'
import styles from './AuthLayout.module.css'

export default function CreateAccountForm({ initialSetup = false, onLogin }: {
  initialSetup?: boolean
  onLogin: (user: User) => void
}) {
  const t = useT()
  const navigate = useNavigate()
  const [username, setUsername] = useState(initialSetup ? 'admin' : '')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const prefix = initialSetup ? 'setup' : 'register'

  async function submit(event: FormEvent) {
    event.preventDefault()
    if (password !== confirm) { setError(t('reset.mismatch')); return }
    setError(null)
    setBusy(true)
    try {
      const create = initialSetup ? Setup.init : Register.signup
      onLogin(await create({ username: username.trim(), email: email.trim(), password }))
      navigate('/repos', { replace: true })
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  return (
    <form className={styles.form} onSubmit={submit}>
      <FormField label={t(`${prefix}.username`)}>
        <Input value={username} onChange={(e) => setUsername(e.target.value)} required autoFocus
          name="username" autoComplete="username" spellCheck={false} autoCapitalize="none" pattern="[A-Za-z][\w\-]*" />
      </FormField>
      <FormField label={t(`${prefix}.email`)}>
        <Input type="email" name="email" autoComplete="email" required value={email} onChange={(e) => setEmail(e.target.value)} />
      </FormField>
      <FormField label={t(`${prefix}.password`)}>
        <Input name="password" type="password" autoComplete="new-password" minLength={8} required
          value={password} onChange={(e) => setPassword(e.target.value)} />
        <PasswordStrength password={password} />
      </FormField>
      <FormField label={t('reset.confirm')}>
        <Input name="confirm" type="password" autoComplete="new-password" minLength={8} required
          value={confirm} onChange={(e) => setConfirm(e.target.value)} />
      </FormField>
      {error && <Alert variant="subtle" color="danger" size="small">{error}</Alert>}
      <Button type="submit" fullWidth loading={busy} loadingText={t(initialSetup ? 'setup.creating' : 'register.signing')}>
        {t(`${prefix}.submit`)}
      </Button>
    </form>
  )
}
