import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { ApiError, RepoOnboard, Setup, type EmptyRepoState } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'
import viewStyles from './EmptyRepoOnboarding.module.css'

// Big GitHub-style "your empty repo" panel.
// Shown by Repo tree view when /repos/{o}/{n}/empty-state returns empty=true.
export default function EmptyRepoOnboarding({
  owner, name, onCreated,
}: {
  owner: string; name: string; onCreated: () => void
}) {
  const t = useT()
  const toast = useToast()
  const [state, setState] = useState<EmptyRepoState | null>(null)
  const [fp, setFP] = useState<{ fingerprint: string; public_key: string } | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    RepoOnboard.emptyState(owner, name).then(setState).catch(() => {})
    Setup.sshFingerprint().then((r) => setFP({ fingerprint: r.fingerprint, public_key: r.public_key })).catch(() => {})
  }, [owner, name])

  async function quickInit() {
    setBusy(true)
    try {
      await RepoOnboard.initREADME(owner, name)
      toast.success(t('emptyrepo.quick.btn'))
      onCreated()
    } catch (e) {
      toast.error(e instanceof ApiError ? e.message : 'Failed')
    } finally { setBusy(false) }
  }

  function copy(text: string) {
    navigator.clipboard.writeText(text)
    toast.success(t('common.copied'))
  }

  if (!state) return <div className="quiet-copy">{t('common.loading')}</div>

  const httpClone = `git clone ${state.http_url}`
  const sshClone  = `git clone ${state.ssh_url}`
  const pushExisting = `git remote add origin ${state.http_url}
git branch -M ${state.default_branch}
git push -u origin ${state.default_branch}`

  return (
    <div className={viewStyles['section']}>
      <div>
        <h2 className={viewStyles['subheading']}>{t('emptyrepo.title')}</h2>
        <p className={viewStyles['description']}>{t('emptyrepo.help')}</p>
      </div>

      <div className={viewStyles['grid']}>
        <Card padding="none" className={viewStyles['section-2']}>
          <div className={viewStyles['detail']}>{t('emptyrepo.quick.title')}</div>
          <p className="supporting-caption">{t('emptyrepo.quick.desc')}</p>
          <Button variant="solid" size="small" onClick={quickInit} disabled={busy} className={viewStyles['action']}>
            {busy ? t('emptyrepo.quick.creating') : t('emptyrepo.quick.btn')}
          </Button>
        </Card>

        <Card padding="none" className={viewStyles['section-3']}>
          <div className={viewStyles['detail']}>{t('emptyrepo.push.title')}</div>
          <p className="supporting-caption">{t('emptyrepo.push.desc')}</p>
          <div className={viewStyles['content']}>
            <pre className={viewStyles['code']}>{pushExisting}</pre>
            <Button variant="ghost" color="neutral" size="small" onClick={() => copy(pushExisting)} className={viewStyles['action-2']}>copy</Button>
          </div>
        </Card>
      </div>

      <Card padding="none" className={viewStyles['section-3']}>
        <div className={viewStyles['detail']}>{t('emptyrepo.clone.title')}</div>
        <CloneRow label={t('emptyrepo.clone.http')} value={httpClone} onCopy={copy} />
        <CloneRow label={t('emptyrepo.clone.ssh')}  value={sshClone}  onCopy={copy} />
      </Card>

      {fp && fp.fingerprint && (
        <Card padding="none" className={viewStyles['section-4']}>
          <div className={viewStyles['detail']}>{t('emptyrepo.fingerprint.title')}</div>
          <p className="supporting-caption">{t('emptyrepo.fingerprint.help')}</p>
          <div className="inline-controls">
            <code className={viewStyles['code-compact']}>{fp.fingerprint}</code>
            <Button variant="ghost" color="neutral" size="small" onClick={() => copy(fp.fingerprint)} className={viewStyles['action-compact']}>{t('emptyrepo.fingerprint.copy')}</Button>
          </div>
          {fp.public_key && (
            <details>
              <summary className={viewStyles['expander']}>authorized_keys</summary>
              <code className={viewStyles['code-flow']}>{fp.public_key}</code>
            </details>
          )}
        </Card>
      )}
    </div>
  )
}

function CloneRow({ label, value, onCopy }: { label: string; value: string; onCopy: (s: string) => void }) {
  return (
    <div>
      <div className={viewStyles['clone-row-detail']}>{label}</div>
      <div className="inline-controls">
        <code className={viewStyles['code-compact']}>{value}</code>
        <Button variant="ghost" color="neutral" size="small" onClick={() => onCopy(value)} className={viewStyles['action-compact']}>copy</Button>
      </div>
    </div>
  )
}
