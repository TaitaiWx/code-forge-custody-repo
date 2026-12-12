import { Alert, Button, LoadingState } from 'minerva-design'
import { useEffect, useState } from 'react'
import { ApiError, RepoOnboard, Setup, type EmptyRepoState } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'
import viewStyles from './EmptyRepoOnboarding.module.css'

export default function EmptyRepoOnboarding({
  owner, name, onCreated,
}: {
  owner: string; name: string; onCreated: () => void
}) {
  const t = useT()
  const toast = useToast()
  const [state, setState] = useState<EmptyRepoState | null>(null)
  const [fp, setFP] = useState<{ fingerprint: string; public_key: string } | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    RepoOnboard.emptyState(owner, name).then(setState).catch((e) => setError(e instanceof ApiError ? e.message : t('common.failed')))
    Setup.sshFingerprint().then((r) => setFP({ fingerprint: r.fingerprint, public_key: r.public_key })).catch(() => {})
  }, [owner, name])

  async function quickInit() {
    setBusy(true)
    try {
      await RepoOnboard.initREADME(owner, name)
      toast.success(t('emptyrepo.quick.btn'))
      onCreated()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : t('common.failed'))
    } finally { setBusy(false) }
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text)
      toast.success(t('common.copied'))
    } catch { toast.error(t('work.copyFailed')) }
  }

  if (error) return <Alert color="danger" variant="subtle" size="small">{error}</Alert>
  if (!state) return <LoadingState size="small" label={t('common.loading')} />

  const httpClone = `git clone ${state.http_url}`
  const sshClone  = `git clone ${state.ssh_url}`
  const pushExisting = `git remote add origin ${state.http_url}
git branch -M ${state.default_branch}
git push -u origin ${state.default_branch}`

  return (
    <section className={viewStyles.section}>
      <header>
        <div>
          <h2>{t('emptyrepo.title')}</h2>
          <p>{t('emptyrepo.quick.desc')}</p>
        </div>
        <Button variant="solid" size="small" onClick={quickInit} disabled={busy}>
          {busy ? t('emptyrepo.quick.creating') : t('emptyrepo.quick.btn')}
        </Button>
      </header>
      <section>
        <h3>{t('emptyrepo.push.title')}</h3>
        <div className={viewStyles.command}>
          <pre>{pushExisting}</pre>
          <Button variant="ghost" color="neutral" size="small" onClick={() => copy(pushExisting)}>{t('common.copy')}</Button>
        </div>
      </section>
      <details>
        <summary>{t('emptyrepo.clone.title')}</summary>
        <CloneRow label={t('emptyrepo.clone.http')} value={httpClone} onCopy={copy} />
        <CloneRow label={t('emptyrepo.clone.ssh')} value={sshClone} onCopy={copy} />
      </details>
      {fp?.fingerprint && (
        <details>
          <summary>{t('emptyrepo.fingerprint.title')}</summary>
          <p>{t('emptyrepo.fingerprint.help')}</p>
          <div className={viewStyles.command}>
            <code>{fp.fingerprint}</code>
            <Button variant="ghost" color="neutral" size="small" onClick={() => copy(fp.fingerprint)}>{t('emptyrepo.fingerprint.copy')}</Button>
          </div>
          {fp.public_key && <details><summary>authorized_keys</summary><code>{fp.public_key}</code></details>}
        </details>
      )}
    </section>
  )
}

function CloneRow({ label, value, onCopy }: { label: string; value: string; onCopy: (s: string) => void }) {
  const t = useT()
  return (
    <div>
      <small>{label}</small>
      <div className={viewStyles.command}>
        <code>{value}</code>
        <Button variant="ghost" color="neutral" size="small" onClick={() => onCopy(value)}>{t('common.copy')}</Button>
      </div>
    </div>
  )
}
