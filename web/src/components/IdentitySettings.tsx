import { useEffect, useState, type FormEvent } from 'react'
import { useLocation, useNavigate } from 'react-router-dom'
import { ApiError, Identities, type ExternalIdentity, type IdentityProvider } from '../api'
import { useT } from '../i18n'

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
    <section className="space-y-4" aria-label={t('identity.title')}>
      <div>
        <h2 className="text-lg font-semibold">{t('identity.title')}</h2>
        <p className="text-sm text-fg-muted">{t('identity.description')}</p>
      </div>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {token && <div className="panel space-y-3 p-4">
        {approval && <div>
          <p className="font-medium">{t('identity.link_confirm', { provider: approval.provider })}</p>
          {approval.email && <p className="text-sm text-fg-muted">{t('identity.link_email', { email: approval.email })}</p>}
        </div>}
        <div className="flex justify-end gap-2">
          <button type="button" className="btn-secondary" disabled={busy} onClick={() => navigate(location.pathname, { replace: true })}>{t('common.cancel')}</button>
          {approval && <button type="button" className="btn-primary" disabled={busy} onClick={confirmLink}>{t('common.confirm')}</button>}
        </div>
      </div>}
      {settings && settings.identities.length === 0 && <p className="text-sm text-fg-muted">{t('identity.empty')}</p>}
      {settings && settings.identities.length > 0 && (
        <ul className="space-y-3">
          {settings.identities.map((identity) => {
            const provider = providers.get(identity.provider)
            return <li key={identity.id} className="panel flex flex-wrap items-center justify-between gap-3 p-4">
              <div className="min-w-0 text-sm">
                <p className="font-medium">{provider?.display_name ?? identity.provider}</p>
                {identity.email && <p className="break-all text-fg-muted">{identity.email}</p>}
                {!identity.available && <p className="text-fg-muted">{t('identity.disabled')}</p>}
              </div>
              <button type="button" className="btn-secondary" disabled={editor !== null || !!token}
                onClick={() => setEditor({ kind: 'unlink', identity })}>{t('identity.unlink')}</button>
            </li>
          })}
        </ul>
      )}
      {settings && settings.providers.length > 0 && !editor && !token && (
        <div className="flex flex-wrap gap-2">
          {settings.providers.map((provider) => (
            <button type="button" key={`${provider.kind}:${provider.name}`} className="btn-secondary" onClick={() => setEditor({ kind: 'link', provider })}>
              {t('identity.link', { provider: provider.display_name })}
            </button>
          ))}
        </div>
      )}
      {editor && !token && (
        <form className="panel p-4" onSubmit={submit}>
          <fieldset className="space-y-3" disabled={busy}>
            <p className="text-sm">{editor.kind === 'unlink'
              ? t('identity.unlink_confirm', { provider: providers.get(editor.identity.provider)?.display_name ?? editor.identity.provider })
              : t('identity.link', { provider: editor.provider.display_name })}</p>
            {needsPassword && <>
              <label className="block">
                <span className="label">{t('passkey.password')}</span>
                <input name="password" className="input" type="password" autoComplete="current-password" required={!settings?.recent} />
              </label>
              {settings?.totp_enabled && <label className="block">
                <span className="label">{t('account.totp.code')}</span>
                <input name="totp_code" className="input font-mono" inputMode="numeric" autoComplete="one-time-code" maxLength={6} required={!settings.recent} />
              </label>}
              {settings?.recent && <p className="text-xs text-fg-muted">{t('identity.unlink_password')}</p>}
            </>}
            <div className="flex justify-end gap-2">
              <button type="button" className="btn-secondary" onClick={() => setEditor(null)}>{t('common.cancel')}</button>
              <button type="submit" className="btn-primary">{t('common.confirm')}</button>
            </div>
          </fieldset>
        </form>
      )}
    </section>
  )
}
