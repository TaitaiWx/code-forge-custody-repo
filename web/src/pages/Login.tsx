import { Alert, Button, Divider, FormField, Input, TextLink } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useLocation } from 'react-router-dom'
import { Auth, ApiError, OIDC, Passkeys, SAML, SiteInfo, type LoginResult, type OIDCProvider, type SAMLProvider, type User } from '../api'
import { useT } from '../i18n'
import { loginWithPasskey, supportsPasskeys } from '../passkeys'
import AuthLayout from '../components/AuthLayout'
import { Icon } from '../components/Icon'
import styles from '../components/AuthLayout.module.css'

export default function Login({ onLogin, returnTo }: { onLogin: (u: User) => void; returnTo: string }) {
  const t = useT()
  const location = useLocation()
  const resetDone = new URLSearchParams(location.search).get('reset') === '1'
  const [allowRegister, setAllowRegister] = useState(false)
  const [ssoProviders, setSsoProviders] = useState<OIDCProvider[]>([])
  const [samlProviders, setSamlProviders] = useState<SAMLProvider[]>([])
  const [passkeysAvailable, setPasskeysAvailable] = useState(false)
  useEffect(() => {
    SiteInfo.get().then((s) => setAllowRegister(s.allow_registration)).catch(() => {})
    OIDC.list().then(setSsoProviders).catch(() => {})
    SAML.list().then(setSamlProviders).catch(() => {})
    if (supportsPasskeys()) Passkeys.available().then((r) => setPasskeysAvailable(r.available)).catch(() => {})
  }, [])
  const [step, setStep] = useState<'creds' | 'totp'>('creds')
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [code, setCode] = useState('')
  const [totpToken, setTotpToken] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [error, setError] = useState<string | null>(null)

  function completeLogin(result: LoginResult) {
    if (result.kind === 'totp') {
      setTotpToken(result.totpToken)
      setStep('totp')
    } else {
      onLogin(result.user)
    }
  }

  async function submitCreds(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      completeLogin(await Auth.login(username, password))
    } catch (err) {
      setError(err instanceof ApiError && err.status === 401 ? t('login.bad') : t('common.failed'))
    } finally { setSubmitting(false) }
  }

  async function submitPasskey() {
    setError(null)
    setSubmitting(true)
    try {
      const result = await loginWithPasskey()
      if (result !== null) completeLogin(result)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('passkey.browser_failed'))
    } finally { setSubmitting(false) }
  }

  async function submitTOTP(e: FormEvent) {
    e.preventDefault()
    setError(null)
    setSubmitting(true)
    try {
      const r = await Auth.loginTOTP(totpToken, code.trim())
      if (r.kind === 'totp') {
        setTotpToken(r.totpToken)
        setError(t('login.bad_code'))
        setCode('')
      } else {
        onLogin(r.user)
      }
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
      setStep('creds')
      setCode('')
    } finally { setSubmitting(false) }
  }

  const verifying = step === 'totp'
  return (
    <AuthLayout icon={verifying ? 'key' : 'lock'}
      title={t(verifying ? 'auth.verifyStep' : 'login.title')}
      description={t(verifying ? 'auth.verifyHelp' : 'auth.signInHelp')}>
      {resetDone && !verifying && <Alert variant="subtle" color="success" size="small">{t('reset.done')}</Alert>}
      <form className={styles.form} onSubmit={verifying ? submitTOTP : submitCreds}>
        {verifying ? (
          <FormField label={t('auth.code')}>
            <Input key="verification" autoFocus required name="code" value={code}
              onChange={(e) => setCode(e.target.value)} className={styles.code}
              autoComplete="one-time-code" autoCapitalize="none" spellCheck={false} maxLength={20} />
          </FormField>
        ) : (
          <>
            <FormField label={t('login.username')}>
              <Input autoFocus required name="username" value={username} onChange={(e) => setUsername(e.target.value)}
                autoComplete="username" autoCapitalize="none" spellCheck={false} />
            </FormField>
            <FormField label={t('login.password')}>
              <Input required name="password" type="password" value={password}
                onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" />
            </FormField>
          </>
        )}
        {error && <Alert color="danger" variant="subtle" size="small">{error}</Alert>}
        <Button fullWidth type="submit" loading={submitting} loadingText={t('login.signing')}>
          {t(verifying ? 'auth.verifySubmit' : 'login.signin')}
        </Button>
      </form>
      {verifying ? (
        <div className={styles.center}>
          <Button variant="ghost" size="small" color="neutral" disabled={submitting}
            onClick={() => { setStep('creds'); setCode(''); setError(null) }}>
            {t('common.cancel')}
          </Button>
        </div>
      ) : (
        <>
          {passkeysAvailable && (
            <Button variant="outline" color="neutral" fullWidth startIcon={<Icon name="key" size={16} />}
              onClick={submitPasskey} disabled={submitting}>{t('passkey.login')}</Button>
          )}
          {(ssoProviders.length > 0 || samlProviders.length > 0) && (
            <div className={styles.alternatives}>
              <Divider spacing={4}>{t('sso.divider')}</Divider>
              {ssoProviders.map((provider) => (
                <Button key={provider.name} variant="outline" color="neutral" fullWidth
                  onClick={() => window.location.assign(OIDC.startURL(provider.name, returnTo))}>
                  {t('sso.continue_with', { provider: provider.display_name })}
                </Button>
              ))}
              {samlProviders.map((provider) => (
                <Button key={provider.name} variant="outline" color="neutral" fullWidth
                  onClick={() => window.location.assign(SAML.startURL(provider.name))}>
                  {t('sso.continue_with', { provider: provider.display_name + ' (SAML)' })}
                </Button>
              ))}
            </div>
          )}
          <div className={styles.links}>
            <TextLink asChild><Link to="/forgot">{t('login.forgot')}</Link></TextLink>
            {allowRegister && <TextLink asChild><Link to="/register">{t('login.register')}</Link></TextLink>}
          </div>
        </>
      )}
    </AuthLayout>
  )
}
