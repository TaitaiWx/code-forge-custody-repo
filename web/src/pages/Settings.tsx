import { Alert, Button, Checkbox, Empty, FormField, FormLayout, Input, List, ListItem, LoadingState, SegmentedControl, Textarea } from 'minerva-design'
import { useEffect, useState, type FormEvent, type ReactNode } from 'react'
import { useSearchParams } from 'react-router-dom'
import { Keys, Repos, Tokens, type SSHKey, type Token } from '../api'
import { confirm } from '../components/Confirm'
import { useT } from '../i18n'
import { parseRepositoryPath } from '../repoPaths'
import styles from './Settings.module.css'

export default function Credentials({ signing, admin }: { signing: ReactNode; admin: boolean }) {
  const t = useT()
  const [params, setParams] = useSearchParams()
  const kind = (['ssh', 'gpg', 'token'] as const).find((value) => value === params.get('kind')) ?? 'ssh'
  return <div className={styles.credentials}>
    <SegmentedControl aria-label={t('account.group.credentials')} value={kind}
      onChange={(value) => setParams({ tab: 'credentials', kind: value })}
      options={[{ value: 'ssh', label: 'SSH' }, { value: 'gpg', label: 'GPG' }, { value: 'token', label: t('credentials.tokens') }]} />
    {kind === 'gpg' ? signing : <CredentialList key={kind} kind={kind} admin={admin} />}
  </div>
}

function CredentialList({ kind, admin }: { kind: 'ssh' | 'token'; admin: boolean }) {
  const t = useT()
  const ssh = kind === 'ssh'
  const [items, setItems] = useState<(SSHKey | Token)[] | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [loadError, setLoadError] = useState('')
  const [error, setError] = useState('')
  const [adding, setAdding] = useState(false)
  const [pending, setPending] = useState(false)
  const [revealed, setRevealed] = useState('')
  const [checkout, setCheckout] = useState(false)
  const [repository, setRepository] = useState('')
  const [days, setDays] = useState('90')
  const [manageKeys, setManageKeys] = useState(false)
  const [manageSite, setManageSite] = useState(false)
  const [name, setName] = useState('')
  const [publicKey, setPublicKey] = useState('')
  const title = ssh ? t('credentials.ssh') : t('credentials.tokens')
  const addLabel = ssh ? t('credentials.addKey') : t('credentials.addToken')
  useEffect(() => {
    let current = true
    setLoadError('')
    const request = ssh ? Keys.list() : Tokens.list()
    request.then((result) => { if (current) setItems(result ?? []) }).catch((err: unknown) => {
      if (current) setLoadError(err instanceof Error ? err.message : t('common.failed'))
    })
    return () => { current = false }
  }, [ssh, attempt, t])

  async function add(event: FormEvent) {
    event.preventDefault()
    if (pending) return
    setError('')
    setPending(true)
    try {
      if (ssh) await Keys.add(name.trim(), publicKey.trim())
      else {
        const scopes = ['repo']
        if (checkout) {
          const path = parseRepositoryPath(repository)
          if (!path) throw new Error(t('credentials.repoPath'))
          scopes[0] = 'git:read:' + (await Repos.get(path.owner, path.name)).id
        } else {
          if (manageKeys) scopes.push('account:ssh')
          if (admin && manageSite) scopes.push('admin')
        }
        setRevealed((await Tokens.create(name.trim(), scopes.join(','), Number(days))).plain)
        setManageKeys(false)
        setManageSite(false)
      }
      setName('')
      setPublicKey('')
      setAdding(false)
      setAttempt((value) => value + 1)
    } catch (err) { setError(err instanceof Error ? err.message : t('common.failed')) }
    finally { setPending(false) }
  }

  async function remove(id: number) {
    if (pending || !await confirm(t(ssh ? 'credentials.deleteKey' : 'credentials.deleteToken'))) return
    setError('')
    setPending(true)
    try {
      if (ssh) await Keys.remove(id)
      else await Tokens.remove(id)
      setAttempt((value) => value + 1)
    } catch (err) { setError(err instanceof Error ? err.message : t('common.failed')) }
    finally { setPending(false) }
  }

  return <section className={styles.section}>
    <header className={styles.header}>
      <div><h2>{title}</h2><p>{t(ssh ? 'credentials.keyHelp' : 'credentials.tokenHelp')}</p></div>
      <Button variant={adding ? 'outline' : 'solid'} disabled={pending} onClick={() => { setError(''); setManageKeys(false); setManageSite(false); setCheckout(false); setRepository(''); setDays('90'); setAdding(!adding) }}>
        {adding ? t('common.cancel') : addLabel}
      </Button>
    </header>
    {error && <Alert color="danger">{error}</Alert>}
    {revealed && <Alert color="warning" title={t('credentials.saveNow')}>
      <code className={styles.secret}>{revealed}</code>
      <Button size="small" variant="outline" color="neutral" onClick={() => setRevealed('')}>{t('credentials.saved')}</Button>
    </Alert>}
    {adding && <FormLayout onSubmit={add}>
      <FormField label={t('credentials.name')}><Input autoFocus required value={name} onChange={(event) => setName(event.target.value)} /></FormField>
      {!ssh && <>
        <FormField label={t('credentials.expiryDays')}><Input type="number" required min={1} max={365} value={days} onChange={event => setDays(event.target.value)} /></FormField>
        <Checkbox checked={checkout} disabled={pending} onChange={setCheckout}>{t('credentials.readOnly')}</Checkbox>
        {checkout && <FormField label={t('credentials.repoPath')}><Input required placeholder="owner/repo" value={repository} onChange={event => setRepository(event.target.value)} /></FormField>}
      </>}
      {!ssh && !checkout && <Checkbox checked={manageKeys} disabled={pending} onChange={setManageKeys}>{t('credentials.manageKeys')}</Checkbox>}
      {!ssh && !checkout && admin && <Checkbox checked={manageSite} disabled={pending} onChange={setManageSite}>{t('credentials.manageSite')}</Checkbox>}
      {ssh && <FormField label={t('credentials.publicKey')}><Textarea required value={publicKey} placeholder="ssh-ed25519 AAAA…"
        onChange={(event) => setPublicKey(event.target.value)} /></FormField>}
      <div><Button variant="solid" type="submit" disabled={pending || !name.trim() || (ssh && !publicKey.trim())}>{addLabel}</Button></div>
    </FormLayout>}
    {loadError ? <Alert color="danger" action={<Button size="small" onClick={() => setAttempt(attempt + 1)}>{t('workspace.retry')}</Button>}>{loadError}</Alert>
      : items === null ? <LoadingState label={t('common.loading')} />
      : items.length === 0 ? <Empty size="small" description={t(ssh ? 'credentials.emptyKeys' : 'credentials.emptyTokens')} />
      : <List bordered dividers={false} aria-label={title}>
          {items.map((item) => <ListItem key={item.id} primary={'title' in item ? item.title : item.name}
            secondary={<div className={styles.meta}>
              <code>{'fingerprint' in item ? item.fingerprint : item.scopes}</code>
              <span>{t('credentials.created')} {new Date(item.created_at).toLocaleString()}
                {'expires_at' in item && item.expires_at && <> · {t('credentials.expires')} {new Date(item.expires_at * 1000).toLocaleString()}</>}
                {item.last_used_at && <> · {t('credentials.lastUsed')} {new Date(item.last_used_at).toLocaleString()}</>}</span>
            </div>}
            actions={<Button size="small" variant="ghost" color="danger" disabled={pending}
              onClick={() => void remove(item.id)}>{t(ssh ? 'common.delete' : 'credentials.revoke')}</Button>} />)}
        </List>}
  </section>
}
