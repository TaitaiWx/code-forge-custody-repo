import { useEffect, useState, type FormEvent } from 'react'
import { ApiError, Passkeys, type Passkey } from '../api'
import { useT } from '../i18n'
import { registerPasskey, supportsPasskeys } from '../passkeys'
import RelativeTime from './RelativeTime'

export default function PasskeySettings() {
  const t = useT()
  const [settings, setSettings] = useState<Awaited<ReturnType<typeof Passkeys.list>> | null>(null)
  const [editor, setEditor] = useState<'new' | Passkey | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const supported = supportsPasskeys()

  useEffect(() => {
    let active = true
    Passkeys.list().then((result) => {
      if (active) setSettings(result)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof ApiError ? err.message : t('common.failed'))
    })
    return () => { active = false }
  }, [t])

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!editor) return
    const fields = new FormData(event.currentTarget)
    const reauthentication = {
      password: String(fields.get('password') ?? ''),
      totp_code: String(fields.get('totp_code') ?? ''),
    }
    setBusy(true)
    setError('')
    try {
      if (editor === 'new') {
        const key = await registerPasskey({ ...reauthentication, name: String(fields.get('name') ?? '') })
        if (key === null) return
        setSettings((current) => current && { ...current, passkeys: [...current.passkeys, key] })
      } else {
        await Passkeys.remove(editor.id, reauthentication)
        setSettings((current) => current && { ...current, passkeys: current.passkeys.filter((key) => key.id !== editor.id) })
      }
      setEditor(null)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('passkey.browser_failed'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className="space-y-4" aria-label={t('passkey.title')}>
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="text-lg font-semibold">{t('passkey.title')}</h2>
          <p className="text-sm text-fg-muted">{t('passkey.description')}</p>
        </div>
        {settings?.available && supported && <button type="button" disabled={editor !== null} className="btn-secondary" onClick={() => setEditor('new')}>
          {t('passkey.add')}
        </button>}
      </div>
      {error && <p role="alert" className="text-sm text-red-400">{error}</p>}
      {settings?.available === false && <p className="text-sm text-fg-muted">{t('passkey.unavailable')}</p>}
      {settings?.available && !supported && <p className="text-sm text-fg-muted">{t('passkey.unsupported')}</p>}
      {editor && (
        <form onSubmit={submit} className="panel p-4" key={editor === 'new' ? 'new' : editor.id}>
          <fieldset disabled={busy} className="space-y-3">
            {editor === 'new' ? <label className="block">
              <span className="label">{t('passkey.name')}</span>
              <input name="name" className="input" maxLength={64} required autoFocus />
            </label> : <p className="font-medium">{t('passkey.remove_confirm', { name: editor.name })}</p>}
            <label className="block">
              <span className="label">{t('passkey.password')}</span>
              <input name="password" className="input" type="password" autoComplete="current-password" required />
            </label>
            {settings?.totp_enabled && <label className="block">
              <span className="label">{t('account.totp.code')}</span>
              <input name="totp_code" className="input font-mono" inputMode="numeric" autoComplete="one-time-code" maxLength={6} required />
            </label>}
            <div className="flex justify-end gap-2">
              <button type="button" className="btn-secondary" onClick={() => setEditor(null)}>{t('common.cancel')}</button>
              <button type="submit" className="btn-primary">{t(editor === 'new' ? 'common.save' : 'passkey.remove')}</button>
            </div>
          </fieldset>
        </form>
      )}
      {settings?.available && settings.passkeys.length === 0 && editor === null && <p className="text-sm text-fg-muted">{t('passkey.empty')}</p>}
      {settings && settings.passkeys.length > 0 && (
        <ul className="space-y-3">
          {settings.passkeys.map((key) => (
            <li key={key.id} className="panel flex flex-wrap items-center justify-between gap-3 p-4">
              <div className="min-w-0 space-y-1">
                <p className="break-words font-medium">{key.name}</p>
                <p className="text-xs text-fg-muted">{key.rp_id}</p>
                {key.last_used_at && <p className="text-xs text-fg-muted">{t('passkey.last_used')} <RelativeTime date={key.last_used_at} /></p>}
              </div>
              <button type="button" className="btn-secondary" disabled={editor !== null} onClick={() => setEditor(key)}>{t('passkey.remove')}</button>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}
