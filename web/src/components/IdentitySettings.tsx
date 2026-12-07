import { Button, Card, Input } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { useLocation, useNavigate } from 'react-router-dom'
import { ApiError, Identities, type ExternalIdentity, type IdentityProvider } from '../api'
import { useT } from '../i18n'
import viewStyles from './IdentitySettings.module.css'

type Action = { kind: 'link'; provider: IdentityProvider } | { kind: 'unlink'; identity: ExternalIdentity }

export default function IdentitySettings() {
  const t = useT()
  const location = useLocation()
  const navigate = useNavigate()
  const [settings, setSettings] = useState<Awaited<ReturnType<typeof Identities.list>> | null>(null)
  const [editor, setEditor] = useState<Action | null>(null)
  const [approval, setApproval] = useState<Awaited<ReturnType<typeof Identities.preview>> | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const token = new URLSearchParams(location.hash.slice(1)).get('identity-link')

  useEffect(() => {
    let active = true
    Identities.list().then((result) => {
      if (active) setSettings(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof ApiError ? err.message : t('common.failed'))
    })
    return () => { active = false }
  }, [t])

  useEffect(() => {
    setApproval(null)
    if (!token) return
    let active = true
    Identities.preview(token).then((result) => {
      if (active) setApproval(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof ApiError ? err.message : t('common.failed'))
    })
    return () => { active = false }
  }, [token, t])

  const providers = new Map(settings?.providers.map((provider) => [`${provider.kind}:${provider.name}`, provider]))
  const needsPassword = Boolean(editor && (!settings?.recent || editor.kind === 'unlink'))

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!editor) return
    const fields = new FormData(event.currentTarget)
    const credentials = {
      password: String(fields.get('password') ?? ''),
      totp_code: String(fields.get('totp_code') ?? ''),
    }
    setBusy(true)
    setError('')
    try {
      if (editor.kind === 'link') {
        const { authorization_url } = await Identities.begin(editor.provider, credentials)
        const destination = new URL(authorization_url)
        if (destination.protocol !== 'https:' && destination.protocol !== 'http:') throw new Error('invalid authorization URL')
        window.location.assign(destination.href)
      } else {
        await Identities.unlink(editor.identity.id, credentials)
        window.location.replace('/login')
      }
    } catch (err) {
      if (err instanceof ApiError && err.status === 403 && credentials.password === '') {
        setSettings((current) => current && { ...current, recent: false })
      }
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  async function confirmLink() {
    if (!token || !approval) return
    setBusy(true)
    setError('')
    try {
      const identity = await Identities.confirm(token)
      setSettings((current) => current && {
        ...current, identities: [...current.identities.filter((entry) => entry.id !== identity.id), identity],
      })
      navigate(location.pathname, { replace: true })
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className={viewStyles['title-section']} aria-label={t('identity.title')}>
      <div>
        <h2 className={viewStyles['subheading']}>{t('identity.title')}</h2>
        <p className="supporting-copy">{t('identity.description')}</p>
      </div>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {token && <Card padding="none" className={viewStyles['section']}>
        {approval && <div>
          <p className={viewStyles['copy']}>{t('identity.link_confirm', { provider: approval.provider })}</p>
          {approval.email && <p className="supporting-copy">{t('identity.link_email', { email: approval.email })}</p>}
        </div>}
        <div className={viewStyles['row']}>
          <Button variant="outline" color="neutral" size="small" type="button"  disabled={busy} onClick={() => navigate(location.pathname, { replace: true })}>{t('common.cancel')}</Button>
          {approval && <Button variant="solid" size="small" type="button"  disabled={busy} onClick={confirmLink}>{t('common.confirm')}</Button>}
        </div>
      </Card>}
      {settings && settings.identities.length === 0 && <p className="supporting-copy">{t('identity.empty')}</p>}
      {settings && settings.identities.length > 0 && (
        <ul className={viewStyles['list']}>
          {settings.identities.map((identity) => {
            const provider = providers.get(identity.provider)
            return <li key={identity.id} className={`panel ${viewStyles['toolbar']}`}>
              <div className={viewStyles['detail']}>
                <p className={viewStyles['copy']}>{provider?.display_name ?? identity.provider}</p>
                {identity.email && <p className={viewStyles['description']}>{identity.email}</p>}
                {!identity.available && <p className="muted-copy">{t('identity.disabled')}</p>}
              </div>
              <Button variant="outline" color="neutral" size="small" type="button"  disabled={editor !== null || !!token}
                onClick={() => setEditor({ kind: 'unlink', identity })}>{t('identity.unlink')}</Button>
            </li>
          })}
        </ul>
      )}
      {settings && settings.providers.length > 0 && !editor && !token && (
        <div className={viewStyles['row-spaced']}>
          {settings.providers.map((provider) => (
            <Button variant="outline" color="neutral" size="small" type="button" key={`${provider.kind}:${provider.name}`}  onClick={() => setEditor({ kind: 'link', provider })}>
              {t('identity.link', { provider: provider.display_name })}
            </Button>
          ))}
        </div>
      )}
      {editor && !token && (
        <form className={`panel ${viewStyles['form']}`} onSubmit={submit}>
          <fieldset className={viewStyles['list']} disabled={busy}>
            <p className={viewStyles['description-small']}>{editor.kind === 'unlink'
              ? t('identity.unlink_confirm', { provider: providers.get(editor.identity.provider)?.display_name ?? editor.identity.provider })
              : t('identity.link', { provider: editor.provider.display_name })}</p>
            {needsPassword && <>
              <label className={viewStyles['field-label']}>
                <span className="label">{t('passkey.password')}</span>
                <Input name="password"  type="password" autoComplete="current-password" required={!settings?.recent} />
              </label>
              {settings?.totp_enabled && <label className={viewStyles['field-label']}>
                <span className="label">{t('account.totp.code')}</span>
                <Input name="totp_code" className={viewStyles['totp-code-field']} inputMode="numeric" autoComplete="one-time-code" maxLength={6} required={!settings.recent} />
              </label>}
              {settings?.recent && <p className="supporting-caption">{t('identity.unlink_password')}</p>}
            </>}
            <div className={viewStyles['row']}>
              <Button variant="outline" color="neutral" size="small" type="button"  onClick={() => setEditor(null)}>{t('common.cancel')}</Button>
              <Button variant="solid" size="small" type="submit" >{t('common.confirm')}</Button>
            </div>
          </fieldset>
        </form>
      )}
    </section>
  )
}
