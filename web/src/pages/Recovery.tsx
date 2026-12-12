import { Alert, Button, FormField, Input, LoadingState, TextLink } from 'minerva-design'
import { type FormEvent, useEffect, useRef, useState } from 'react'
import { Link, useNavigate, useSearchParams } from 'react-router-dom'
import { ApiError, Recovery } from '../api'
import AuthLayout, { BackToLogin } from '../components/AuthLayout'
import styles from '../components/AuthLayout.module.css'
import PasswordStrength from '../components/PasswordStrength'
import { useT } from '../i18n'

export function ForgotPasswordPage() {
  const t = useT()
  const [identifier, setIdentifier] = useState('')
  const [busy, setBusy] = useState(false)
  const [done, setDone] = useState(false)
  const [error, setError] = useState(false)
  async function submit(event: FormEvent) {
    event.preventDefault()
    setBusy(true)
    setError(false)
    try {
      const id = identifier.trim()
      await Recovery.forgot(id.includes('@') ? { email: id } : { username: id })
      setDone(true)
    } catch { setError(true) }
    finally { setBusy(false) }
  }
  return (
    <AuthLayout title={t('forgot.title')} icon="key" description={done ? undefined : t('forgot.help')}>
      {done ? <Alert variant="subtle" color="success" size="small">{t('forgot.sent')}</Alert> : (
        <form onSubmit={submit} className={styles.form}>
          <FormField label={t('auth.identifier')}>
            <Input autoFocus required autoComplete="username" autoCapitalize="none" spellCheck={false}
              name="identifier" value={identifier} onChange={(event) => setIdentifier(event.target.value)} />
          </FormField>
          {error && <Alert color="danger" variant="subtle" size="small">{t('common.failed')}</Alert>}
          <Button fullWidth type="submit" loading={busy} disabled={!identifier.trim()}>{t('forgot.submit')}</Button>
        </form>
      )}
      <BackToLogin />
    </AuthLayout>
  )
}

export function ResetPasswordPage() {
  const t = useT()
  const [params] = useSearchParams()
  const token = params.get('token') || ''
  const navigate = useNavigate()
  const [password, setPassword] = useState('')
  const [confirm, setConfirm] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  async function submit(event: FormEvent) {
    event.preventDefault()
    if (password !== confirm) { setError(t('reset.mismatch')); return }
    setError(null)
    setBusy(true)
    try {
      await Recovery.reset(token, password)
      navigate('/login?reset=1', { replace: true })
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally { setBusy(false) }
  }
  return (
    <AuthLayout title={t('reset.title')} icon="key">
      {token ? (
        <form onSubmit={submit} className={styles.form}>
          <FormField label={t('reset.password')}>
            <Input name="password" type="password" value={password} onChange={(e) => setPassword(e.target.value)}
              autoComplete="new-password" minLength={8} autoFocus required />
            <PasswordStrength password={password} />
          </FormField>
          <FormField label={t('reset.confirm')}>
            <Input name="confirm" type="password" value={confirm} onChange={(e) => setConfirm(e.target.value)}
              autoComplete="new-password" minLength={8} required />
          </FormField>
          {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}
          <Button type="submit" fullWidth loading={busy}>{t('reset.submit')}</Button>
        </form>
      ) : (
        <>
          <Alert color="danger" variant="subtle" size="small">{t('verify.fail')}</Alert>
          <TextLink asChild><Link to="/forgot">{t('forgot.submit')}</Link></TextLink>
        </>
      )}
      <BackToLogin />
    </AuthLayout>
  )
}

export function VerifyEmailPage({ inWorkspace = false }: { inWorkspace?: boolean }) {
  const t = useT()
  const [params] = useSearchParams()
  const token = params.get('token') || ''
  const [state, setState] = useState<'loading' | 'ok' | 'fail'>('loading')
  const request = useRef<{ token: string; result: Promise<void> } | null>(null)

  useEffect(() => {
    if (!token) { setState('fail'); return }
    let mounted = true
    setState('loading')
    // Verification redeems a single-use token. Reuse the request if the effect is replayed.
    if (request.current?.token !== token) request.current = { token, result: Recovery.verifyEmail(token) }
    request.current.result.then(
      () => { if (mounted) setState('ok') },
      () => { if (mounted) setState('fail') },
    )
    return () => { mounted = false }
  }, [token])

  const status = state === 'loading' ? <LoadingState size="small" label={t('common.loading')} />
    : <Alert variant="subtle" size="small" color={state === 'ok' ? 'success' : 'danger'}>{t(state === 'ok' ? 'verify.ok' : 'verify.fail')}</Alert>
  if (inWorkspace) return (
    <section className={styles.embedded}>
      <h1>{t('verify.title')}</h1>
      {status}
      <TextLink asChild><Link to="/account">{t('nav.account')}</Link></TextLink>
    </section>
  )
  return <AuthLayout title={t('verify.title')} icon="user">{status}<BackToLogin /></AuthLayout>
}
