import { Button, Checkbox, Input } from 'minerva-design'
import { useEffect, useState, type FormEvent } from 'react'
import { ApiError, PushMirrors, type PushMirror } from '../api'
import { useT } from '../i18n'
import { confirm } from './Confirm'
import RelativeTime from './RelativeTime'
import viewStyles from './PushMirrorSettings.module.css'

export default function PushMirrorSettings({ owner, name, archived }: { owner: string; name: string; archived: boolean }) {
  const t = useT()
  const [settings, setSettings] = useState<Awaited<ReturnType<typeof PushMirrors.list>> | null>(null)
  const [editor, setEditor] = useState<'new' | PushMirror | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    if (busy) return
    let cancelled = false
    let timer: ReturnType<typeof setTimeout>
    async function refresh() {
      try {
        const data = await PushMirrors.list(owner, name)
        if (cancelled) return
        setSettings(data)
        if (data.available && !archived && data.mirrors.some((mirror) => mirror.enabled)) {
          const active = data.mirrors.some((mirror) => mirror.status === 'running' || mirror.status === 'pending')
          timer = setTimeout(refresh, active ? 2000 : 15000)
        }
      } catch (err) {
        if (!cancelled) {
          setError(err instanceof ApiError ? err.message : t('common.failed'))
        }
      }
    }
    void refresh()
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [owner, name, archived, busy, t])

  async function mutate(operation: () => Promise<unknown>) {
    setBusy(true)
    setError('')
    try {
      await operation()
      setEditor(null)
    } catch (err) {
      setError(err instanceof ApiError ? err.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }

  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = new FormData(event.currentTarget)
    const token = String(form.get('token') ?? '')
    const changes = {
      username: String(form.get('username') ?? ''),
      token: form.has('clear_token') ? '' : token || undefined,
      enabled: form.has('enabled'),
      prune_deleted: form.has('prune_deleted'),
      overwrite_diverged: form.has('overwrite_diverged'),
    }
    if (editor === 'new') {
      void mutate(() => PushMirrors.create(owner, name, { ...changes, url: String(form.get('url')) }))
    } else if (editor) {
      void mutate(() => PushMirrors.update(owner, name, editor.id, changes))
    }
  }

  async function remove(mirror: PushMirror) {
    if (await confirm(t('push_mirror.confirm_remove', { url: mirror.url }))) {
      await mutate(() => PushMirrors.remove(owner, name, mirror.id))
    }
  }

  const existing = editor === 'new' ? null : editor
  return (
    <section aria-label={t('push_mirror.title')}>
      <h2>{t('push_mirror.title')}</h2>
      <div className={viewStyles.body}>
        <div className={viewStyles.toolbar}>
          <p className="supporting-copy">
            {t(settings?.available === false ? 'push_mirror.unavailable' : 'push_mirror.description')}
          </p>
          {settings?.available && editor === null && (
            <Button variant="outline" color="neutral" size="small" type="button" disabled={busy} onClick={() => setEditor('new')}>
              {t('push_mirror.add')}
            </Button>
          )}
        </div>
        {error && <p role="alert" className="validation-message">{error}</p>}
        {editor !== null && (
          <form onSubmit={save} key={existing?.id ?? 'new'}>
            <fieldset className={viewStyles.fields} disabled={busy} aria-label={t('push_mirror.title')}>
              <label className={viewStyles.destination}>
                <span className="label">{t('push_mirror.url')}</span>
                <Input size="small" name="url" className={viewStyles.urlField} type="url" required maxLength={2048}
                  defaultValue={existing?.url} readOnly={existing !== null} />
              </label>
              <label>
                <span className="label">{t('push_mirror.username')}</span>
                <Input size="small" name="username" autoComplete="off" maxLength={256} defaultValue={existing?.username} />
              </label>
              <label>
                <span className="label">{t('push_mirror.token')}</span>
                <Input size="small" name="token" type="password" maxLength={4096} autoComplete="new-password"
                  placeholder={existing?.has_credential ? t('push_mirror.keep_token') : undefined} />
              </label>
              <div className={viewStyles.options}>
                {existing?.has_credential && <Checkbox name="clear_token">{t('push_mirror.clear_token')}</Checkbox>}
                <Checkbox name="enabled" defaultChecked={existing?.enabled ?? true} disabled={!settings?.available}>
                  {t('push_mirror.enabled')}
                </Checkbox>
                <Checkbox name="prune_deleted" defaultChecked={existing?.prune_deleted}>{t('push_mirror.prune')}</Checkbox>
                <Checkbox name="overwrite_diverged" defaultChecked={existing?.overwrite_diverged}>{t('push_mirror.overwrite')}</Checkbox>
              </div>
              <div className={viewStyles.actions}>
                <Button size="small" type="submit">{t('common.save')}</Button>
                <Button variant="ghost" color="neutral" size="small" type="button" onClick={() => setEditor(null)}>{t('common.cancel')}</Button>
              </div>
            </fieldset>
          </form>
        )}
        {settings?.available && settings.mirrors.length === 0 && editor === null && (
          <p className="supporting-caption">{t('push_mirror.empty')}</p>
        )}
        {settings && settings.mirrors.length > 0 && (
          <ul className={viewStyles.list}>
            {settings.mirrors.map((mirror) => (
              <li key={mirror.id} className={viewStyles.mirror}>
                <div className={viewStyles.metadata}>
                  <p className={viewStyles.url}>{mirror.url}</p>
                  <p className="muted-copy">{t(`push_mirror.status.${mirror.status}`)}</p>
                  {mirror.last_success_at && <p className="muted-copy">{t('push_mirror.success_at')} <RelativeTime date={mirror.last_success_at} /></p>}
                  {mirror.last_error && <p className="muted-copy">{mirror.last_error}</p>}
                </div>
                <div className={viewStyles.actions}>
                  <Button variant="ghost" color="neutral" size="small" type="button" disabled={busy || editor !== null || !settings.available || archived || !mirror.enabled || mirror.status === 'running'}
                    onClick={() => mutate(() => PushMirrors.sync(owner, name, mirror.id))}>{t('push_mirror.sync')}</Button>
                  <Button variant="ghost" color="neutral" size="small" type="button" disabled={busy || editor !== null} onClick={() => setEditor(mirror)}>{t('common.edit')}</Button>
                  <Button variant="ghost" color="danger" size="small" type="button" disabled={busy || editor !== null} onClick={() => remove(mirror)}>{t('push_mirror.remove')}</Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  )
}
