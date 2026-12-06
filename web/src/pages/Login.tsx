import { FormEvent, useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { Auth, ApiError, OIDC, Passkeys, SAML, SiteInfo, type LoginResult, type OIDCProvider, type SAMLProvider, type User } from '../api'
import { useT } from '../i18n'
import { useDocumentTitle } from '../hooks'
import { loginWithPasskey, supportsPasskeys } from '../passkeys'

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
    <div className="min-h-screen flex items-center justify-center px-4">
      <form
        onSubmit={step === 'creds' ? submitCreds : submitTOTP}
        className="w-full max-w-sm space-y-5 panel p-6 sm:p-8"
      >
        <div>
          <div className="text-2xl font-semibold tracking-tight">forged</div>
          <div className="text-sm text-fg-muted mt-1">{t('login.title')}</div>
        </div>

        {step === 'creds' ? (
          <>
            <div>
              <label className="label">{t('login.username')}</label>
              <input
                autoFocus
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                className="input"
                autoComplete="username"
              />
            </div>
            <div>
              <label className="label">{t('login.password')}</label>
              <input
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                className="input"
                autoComplete="current-password"
              />
            </div>
          </>
        ) : (
          <div>
            <label className="label">{t('account.totp.code')}</label>
            <input
              autoFocus
              value={code}
              onChange={(e) => setCode(e.target.value)}
              className="input font-mono"
              placeholder="123456 / XXXX-XXXX-XXXX"
              autoComplete="one-time-code"
              maxLength={20}
            />
            <div className="text-[11px] text-fg-subtle mt-1.5">
              {t('account.totp.recovery.help')}
            </div>
          </div>
        )}

        {error && (
          <div className="text-sm text-red-400 bg-red-950/30 border border-red-900/40 rounded-md px-3 py-2">
            {error}
          </div>
        )}

        <button type="submit" disabled={submitting} className="btn-primary w-full">
          {submitting ? t('login.signing') : (step === 'creds' ? t('login.signin') : t('account.totp.confirm'))}
        </button>

        {step === 'creds' && (
          <>
            {passkeysAvailable && (
              <button type="button" onClick={submitPasskey} disabled={submitting} className="btn-secondary w-full justify-center">
                {t('passkey.login')}
              </button>
            )}
            <div className="flex items-center justify-between text-xs">
              <Link to="/forgot" className="text-fg-muted hover:text-accent">{t('login.forgot')}</Link>
              {allowRegister && (
                <Link to="/register" className="text-fg-muted hover:text-accent">{t('login.register')}</Link>
              )}
            </div>
            {(ssoProviders.length > 0 || samlProviders.length > 0) && (
              <>
                <div className="flex items-center gap-3 text-[11px] text-fg-subtle">
                  <span className="flex-1 h-px bg-line" />
                  <span>{t('sso.divider')}</span>
                  <span className="flex-1 h-px bg-line" />
                </div>
                <div className="space-y-2">
                  {ssoProviders.map((p) => (
                    <a key={'oidc-' + p.name}
                      href={OIDC.startURL(p.name)}
                      className="btn-secondary w-full justify-center">
                      {t('sso.continue_with', { provider: p.display_name })}
                    </a>
                  ))}
                  {samlProviders.map((p) => (
                    <a key={'saml-' + p.name}
                      href={SAML.startURL(p.name)}
                      className="btn-secondary w-full justify-center">
                      {t('sso.continue_with', { provider: p.display_name + ' (SAML)' })}
                    </a>
                  ))}
                </div>
              </>
            )}
          </>
        )}
        {step === 'totp' && (
          <div className="text-center text-xs">
            <button
              type="button"
              className="text-fg-muted hover:text-accent"
              onClick={() => { setStep('creds'); setCode(''); setError(null) }}
            >
              {t('common.cancel')}
            </button>
          </div>
        )}
      </form>
    </div>
  )
}
