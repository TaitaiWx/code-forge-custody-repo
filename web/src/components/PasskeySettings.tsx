import { Button, Input } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { ApiError, Passkeys, type Passkey } from '../api'
import { useT } from '../i18n'
import { registerPasskey, supportsPasskeys } from '../passkeys'
import RelativeTime from './RelativeTime'
import viewStyles from './PasskeySettings.module.css'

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
    <section className={viewStyles['title-section']} aria-label={t('passkey.title')}>
      <div className={viewStyles['split']}>
        <div>
          <h2 className={viewStyles['subheading']}>{t('passkey.title')}</h2>
          <p className="supporting-copy">{t('passkey.description')}</p>
        </div>
        {settings?.available && supported && <Button variant="outline" color="neutral" size="small" type="button" disabled={editor !== null}  onClick={() => setEditor('new')}>
          {t('passkey.add')}
        </Button>}
      </div>
      {error && <p role="alert" className="validation-message">{error}</p>}
      {settings?.available === false && <p className="supporting-copy">{t('passkey.unavailable')}</p>}
      {settings?.available && !supported && <p className="supporting-copy">{t('passkey.unsupported')}</p>}
      {editor && (
        <form onSubmit={submit} className={`panel ${viewStyles['form']}`} key={editor === 'new' ? 'new' : editor.id}>
          <fieldset disabled={busy} className={viewStyles['fieldset']}>
            {editor === 'new' ? <label className={viewStyles['field-label']}>
              <span className="label">{t('passkey.name')}</span>
              <Input name="name"  maxLength={64} required autoFocus />
            </label> : <p className={viewStyles['copy']}>{t('passkey.remove_confirm', { name: editor.name })}</p>}
            <label className={viewStyles['field-label']}>
              <span className="label">{t('passkey.password')}</span>
              <Input name="password"  type="password" autoComplete="current-password" required />
            </label>
            {settings?.totp_enabled && <label className={viewStyles['field-label']}>
              <span className="label">{t('account.totp.code')}</span>
              <Input name="totp_code" className={viewStyles['totp-code-field']} inputMode="numeric" autoComplete="one-time-code" maxLength={6} required />
            </label>}
            <div className={viewStyles['row']}>
              <Button variant="outline" color="neutral" size="small" type="button"  onClick={() => setEditor(null)}>{t('common.cancel')}</Button>
              <Button variant="solid" size="small" type="submit" >{t(editor === 'new' ? 'common.save' : 'passkey.remove')}</Button>
            </div>
          </fieldset>
        </form>
      )}
      {settings?.available && settings.passkeys.length === 0 && editor === null && <p className="supporting-copy">{t('passkey.empty')}</p>}
      {settings && settings.passkeys.length > 0 && (
        <ul className={viewStyles['fieldset']}>
          {settings.passkeys.map((key) => (
            <li key={key.id} className={`panel ${viewStyles['toolbar']}`}>
              <div className={viewStyles['section']}>
                <p className={viewStyles['key-name']}>{key.name}</p>
                <p className="supporting-caption">{key.rp_id}</p>
                {key.last_used_at && <p className="supporting-caption">{t('passkey.last_used')} <RelativeTime date={key.last_used_at} /></p>}
              </div>
              <Button variant="outline" color="neutral" size="small" type="button"  disabled={editor !== null} onClick={() => setEditor(key)}>{t('passkey.remove')}</Button>
            </li>
          ))}
        </ul>
      )}
    </section>
  )
}
