import { Alert, Button, Card, Divider, FormField, Input, TextLink } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { Auth, ApiError, OIDC, Passkeys, SAML, SiteInfo, type LoginResult, type OIDCProvider, type SAMLProvider, type User } from '../api'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import { loginWithPasskey, supportsPasskeys } from '../passkeys'
import viewStyles from './Login.module.css'
import { ForgeMark } from '../components/Icon'

export default function Login({ onLogin }: { onLogin: (u: User) => void }) {
  const t = useT()
  useDocumentTitle(t('login.title'))
  const navigate = useNavigate()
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
      navigate('/repos', { replace: true })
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
        navigate('/repos', { replace: true })
      }
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
      setStep('creds')
      setCode('')
    } finally { setSubmitting(false) }
  }

  return (
    <div className={viewStyles['content']}>
      <div className={viewStyles['backdrop']} aria-hidden="true" />
      <section className={viewStyles['story']}>
        <Link to="/" className={viewStyles['storyBrand']}><ForgeMark size={37} /><span>forged<i>.</i></span></Link>
        <div className={viewStyles['storyCopy']}>
          <div className={viewStyles.storyTitle}>{t('login.welcome.title')}</div>
          <p>{t('login.welcome.body')}</p>
        </div>
        <div className={viewStyles['storyMeta']}>
          <span>Git & Pull Requests</span>
          <span>CI & Deployments</span>
          <span>Packages & AI</span>
        </div>
        <div className={viewStyles['storyFoot']}><span><i />{t('login.secure')}</span></div>
      </section>
      <Card
        as="form"
        padding="none"
        onSubmit={step === 'creds' ? submitCreds : submitTOTP}
        className={viewStyles.form}
      >
        <div>
          <Link to="/" className={viewStyles['formBrand']}><ForgeMark size={29} /><span>forged<i>.</i></span></Link>
          <h1 className={viewStyles.detail}>{t('login.title')}</h1>
        </div>

        {step === 'creds' ? (
          <>
            <FormField label={t('login.username')}>
              <Input
                autoFocus
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                autoComplete="username"
              />
            </FormField>
            <FormField label={t('login.password')}>
              <Input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                autoComplete="current-password"
              />
            </FormField>
          </>
        ) : (
          <FormField label={t('account.totp.code')} helperText={t('account.totp.recovery.help')}>
            <Input
              autoFocus
              value={code}
              onChange={(e) => setCode(e.target.value)}
              className={viewStyles['field']}
              placeholder="123456 / XXXX-XXXX-XXXX"
              autoComplete="one-time-code"
              maxLength={20}
            />
          </FormField>
        )}

        {error && (
          <Alert color="danger" variant="subtle" size="small">
            {error}
          </Alert>
        )}

        <Button variant="solid" size="medium" fullWidth type="submit" disabled={submitting} className={viewStyles['action']}>
          {submitting ? t('login.signing') : (step === 'creds' ? t('login.signin') : t('account.totp.confirm'))}
        </Button>

        {step === 'creds' && (
          <>
            {passkeysAvailable && (
              <Button variant="outline" color="neutral" size="small" fullWidth type="button" onClick={submitPasskey} disabled={submitting} className={viewStyles['action-wide']}>
                {t('passkey.login')}
              </Button>
            )}
            <div className={viewStyles['toolbar']}>
              <TextLink asChild><Link to="/forgot">{t('login.forgot')}</Link></TextLink>
              {allowRegister && (
                <TextLink asChild><Link to="/register">{t('login.register')}</Link></TextLink>
              )}
            </div>
            {(ssoProviders.length > 0 || samlProviders.length > 0) && (
              <>
                <Divider spacing={8}>{t('sso.divider')}</Divider>
                <div className={viewStyles['section']}>
                  {ssoProviders.map((p) => (
                    <Button
                      key={'oidc-' + p.name}
                      variant="outline"
                      color="neutral"
                      size="small"
                      fullWidth
                      onClick={() => { window.location.assign(OIDC.startURL(p.name)) }}
                    >
                      {t('sso.continue_with', { provider: p.display_name })}
                    </Button>
                  ))}
                  {samlProviders.map((p) => (
                    <Button
                      key={'saml-' + p.name}
                      variant="outline"
                      color="neutral"
                      size="small"
                      fullWidth
                      onClick={() => { window.location.assign(SAML.startURL(p.name)) }}
                    >
                      {t('sso.continue_with', { provider: p.display_name + ' (SAML)' })}
                    </Button>
                  ))}
                </div>
              </>
            )}
          </>
        )}
        {step === 'totp' && (
          <div className={viewStyles['detail-centered']}>
            <Button variant="ghost" color="neutral" size="small"
              type="button"
              className={viewStyles['link']}
              onClick={() => { setStep('creds'); setCode(''); setError(null) }}
            >
              {t('common.cancel')}
            </Button>
          </div>
        )}
      </Card>
    </div>
  )
}
