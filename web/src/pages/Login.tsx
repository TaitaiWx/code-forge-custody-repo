import { Button, Input } from 'minerva-design'
import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { Auth, ApiError, OIDC, Passkeys, SAML, SiteInfo, type LoginResult, type OIDCProvider, type SAMLProvider, type User } from '../api'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import { loginWithPasskey, supportsPasskeys } from '../passkeys'
import viewStyles from './Login.module.css'
import { ForgeMark, Icon } from '../components/Icon'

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
        // Wrong code; server re-staged. Tell user.
        setTotpToken(r.totpToken)
        setError(t('login.bad_code'))
        setCode('')
      } else {
        onLogin(r.user)
        navigate('/repos', { replace: true })
      }
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
      setStep('creds') // restart — staging token expired
      setCode('')
    } finally { setSubmitting(false) }
  }

  return (
    <div className={viewStyles['content']}>
      <div className={viewStyles['backdrop']} aria-hidden="true" />
      <section className={viewStyles['story']}>
        <Link to="/" className={viewStyles['storyBrand']}><ForgeMark size={37} /><span>forged<i>.</i></span></Link>
        <div className={viewStyles['storyCopy']}>
          <span>YOUR INFRASTRUCTURE. YOUR RULES.</span>
          <h1>{t('login.welcome.title')}</h1>
          <p>{t('login.welcome.body')}</p>
        </div>
        <div className={viewStyles['orbit']} aria-hidden="true">
          <div className={viewStyles['orbitRing']} /><div className={viewStyles['orbitRing2']} />
          <ForgeMark size={65} />
          <span className={viewStyles['orbitGit']}><Icon name="branch" size={17} />GIT</span>
          <span className={viewStyles['orbitPr']}><Icon name="pr" size={17} />REVIEW</span>
          <span className={viewStyles['orbitCi']}><Icon name="pipeline" size={17} />CI / CD</span>
        </div>
        <div className={viewStyles['storyFoot']}><span><i />{t('login.secure')}</span><code>SELF-HOSTED / FOREVER</code></div>
      </section>
      <form
        onSubmit={step === 'creds' ? submitCreds : submitTOTP}
        className={`panel ${viewStyles['form']}`}
      >
        <div>
          <Link to="/" className={viewStyles['formBrand']}><ForgeMark size={29} /><span>forged<i>.</i></span></Link>
          <span className={viewStyles['formKicker']}>SECURE ACCESS / 01</span>
          <div className={viewStyles['detail']}>{t('login.title')}</div>
        </div>

        {step === 'creds' ? (
          <>
            <div>
              <label className="label">{t('login.username')}</label>
              <Input
                autoFocus
                value={username}
                onChange={(e) => setUsername(e.target.value)}

                autoComplete="username"
              />
            </div>
            <div>
              <label className="label">{t('login.password')}</label>
              <Input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}

                autoComplete="current-password"
              />
            </div>
          </>
        ) : (
          <div>
            <label className="label">{t('account.totp.code')}</label>
            <Input
              autoFocus
              value={code}
              onChange={(e) => setCode(e.target.value)}
              className={viewStyles['field']}
              placeholder="123456 / XXXX-XXXX-XXXX"
              autoComplete="one-time-code"
              maxLength={20}
            />
            <div className={viewStyles['detail-muted']}>
              {t('account.totp.recovery.help')}
            </div>
          </div>
        )}

        {error && (
          <div className={viewStyles['status']}>
            {error}
          </div>
        )}

        <Button variant="solid" size="small" type="submit" disabled={submitting} className={viewStyles['action']}>
          {submitting ? t('login.signing') : (step === 'creds' ? t('login.signin') : t('account.totp.confirm'))}
        </Button>

        {step === 'creds' && (
          <>
            {passkeysAvailable && (
              <Button variant="outline" color="neutral" size="small" type="button" onClick={submitPasskey} disabled={submitting} className={viewStyles['action-wide']}>
                {t('passkey.login')}
              </Button>
            )}
            <div className={viewStyles['toolbar']}>
              <Link to="/forgot" className={viewStyles['link']}>{t('login.forgot')}</Link>
              {allowRegister && (
                <Link to="/register" className={viewStyles['link']}>{t('login.register')}</Link>
              )}
            </div>
            {(ssoProviders.length > 0 || samlProviders.length > 0) && (
              <>
                <div className={viewStyles['row']}>
                  <span className={viewStyles['detail-2']} />
                  <span>{t('sso.divider')}</span>
                  <span className={viewStyles['detail-2']} />
                </div>
                <div className={viewStyles['section']}>
                  {ssoProviders.map((p) => (
                    <a key={'oidc-' + p.name}
                      href={OIDC.startURL(p.name)}
                      className={`btn-secondary ${viewStyles['action-wide']}`}>
                      {t('sso.continue_with', { provider: p.display_name })}
                    </a>
                  ))}
                  {samlProviders.map((p) => (
                    <a key={'saml-' + p.name}
                      href={SAML.startURL(p.name)}
                      className={`btn-secondary ${viewStyles['action-wide']}`}>
                      {t('sso.continue_with', { provider: p.display_name + ' (SAML)' })}
                    </a>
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
      </form>
    </div>
  )
}
