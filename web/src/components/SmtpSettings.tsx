import { Button, Checkbox, FormField, Input, Select, SelectItem } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { AdminTest, api, ApiError } from '../api'
import { useLang, useT } from '../i18n'
import { useToast } from './Toast'
import styles from './SmtpSettings.module.css'

type Settings = {
  revision: number
  enabled: boolean
  host: string
  port: number
  tls: boolean
  from: string
  username: string
  has_password: boolean
  base: string
}

const endpoint = '/api/admin/smtp'

export default function SmtpSettings() {
  const [lang] = useLang()
  const zh = lang === 'zh'
  const t = useT()
  const toast = useToast()
  const [saved, setSaved] = useState<Settings>()
  const [draft, setDraft] = useState<Settings>()
  const [password, setPassword] = useState('')
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    let active = true
    api.get<Settings>(endpoint).then(value => {
      if (!active) return
      setSaved(value)
      setDraft(!value.enabled && !value.revision && !value.host ? { ...value, base: window.location.origin } : value)
    }).catch((e: unknown) => { if (active) setError(e instanceof ApiError ? e.message : t('common.failed')) })
    return () => { active = false }
  }, [t])

  if (!draft || !saved) return error ? <p role="alert">{error}</p> : null
  const edited = draft !== saved || !!password
  const retain = saved.has_password && saved.username === draft.username && saved.host === draft.host
    && saved.port === draft.port && saved.tls === draft.tls
  function update(patch: Partial<Settings>) {
    setDraft(value => value && { ...value, ...patch })
    setError('')
  }
  async function save(event: FormEvent) {
    event.preventDefault()
    if (!draft || busy) return
    setBusy(true)
    setError('')
    try {
      const { revision, enabled, host, port, tls, from, username, base } = draft
      const value = await api.put<Settings>(endpoint, {
        revision, enabled, host, port, tls, from, username, base,
        password: username && password ? password : undefined,
      })
      setPassword('')
      setSaved(value)
      setDraft(value)
      toast.success(zh ? '邮件配置已保存' : 'Mail settings saved')
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    } finally { setBusy(false) }
  }
  async function test() {
    setBusy(true)
    setError('')
    try {
      const result = await AdminTest.smtp()
      toast.success(t('system.test.smtp.ok', { to: result.to }))
    } catch (e) {
      setError(e instanceof ApiError ? e.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  return <section aria-labelledby="smtp-title">
    <div className="split-header">
      <h2 id="smtp-title">{zh ? '邮件投递' : 'Mail delivery'} · SMTP</h2>
      <Checkbox checked={draft.enabled} disabled={busy} onChange={enabled => update({ enabled })}>
        {zh ? '启用邮件' : 'Enable delivery'}
      </Checkbox>
    </div>
    <form className={styles.form} onSubmit={save}>
      <fieldset className={styles.fields} disabled={busy}>
        <FormField label={zh ? 'SMTP 服务器' : 'SMTP host'}>
          <Input value={draft.host} required={draft.enabled} onChange={e => update({ host: e.target.value })} />
        </FormField>
        <FormField label={zh ? '端口' : 'Port'}>
          <Input type="number" min={1} max={65535} required value={draft.port || ''} onChange={e => update({ port: Number(e.target.value) })} />
        </FormField>
        <FormField label={zh ? '加密方式' : 'Encryption'}>
          <Select value={draft.tls ? 'tls' : 'starttls'} onChange={value => update({ tls: value === 'tls', port: [465, 587].includes(draft.port) ? (value === 'tls' ? 465 : 587) : draft.port })}>
            <SelectItem value="starttls">STARTTLS</SelectItem>
            <SelectItem value="tls">TLS</SelectItem>
          </Select>
        </FormField>
        <FormField label={zh ? '发件地址' : 'From address'}>
          <Input value={draft.from} required={draft.enabled} onChange={e => update({ from: e.target.value })} />
        </FormField>
        <FormField label={zh ? '用户名' : 'Username'}>
          <Input autoComplete="off" value={draft.username} onChange={e => update({ username: e.target.value })} />
        </FormField>
        <FormField label={zh ? '密码或授权码' : 'Password or app password'}>
          <Input type="password" autoComplete="new-password" disabled={!draft.username} required={!!draft.username && !retain}
            placeholder={retain ? (zh ? '留空保留原密码' : 'Leave blank to keep') : ''}
            value={password} onChange={e => setPassword(e.target.value)} />
        </FormField>
        <FormField label={zh ? '邮件中的 Forge 地址' : 'Forge URL in emails'}>
          <Input type="url" required value={draft.base} onChange={e => update({ base: e.target.value })} />
        </FormField>
      </fieldset>
      {!window.isSecureContext && <p role="alert">{zh ? '当前连接未加密。请通过 HTTPS 或本机安全隧道提交凭据。' : 'Use HTTPS or a secure local tunnel to submit credentials.'}</p>}
      {error && <p role="alert">{error}</p>}
      <div className="inline-controls">
        <Button type="submit" size="small" disabled={busy || !edited}>{t('common.save')}</Button>
        <Button type="button" size="small" variant="outline" color="neutral" onClick={test} disabled={busy || edited || !saved.enabled}>{t('system.test.smtp')}</Button>
      </div>
    </form>
  </section>
}
