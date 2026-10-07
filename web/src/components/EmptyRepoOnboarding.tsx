import { useEffect, useState } from 'react'
import { ApiError, RepoOnboard, Setup, type EmptyRepoState } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'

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

  if (!state) return <div className="text-sm text-fg-subtle">{t('common.loading')}</div>

  const httpClone = `git clone ${state.http_url}`
  const sshClone  = `git clone ${state.ssh_url}`
  const pushExisting = `git remote add origin ${state.http_url}
git branch -M ${state.default_branch}
git push -u origin ${state.default_branch}`

  return (
    <div className="space-y-5">
      <div>
        <h2 className="text-lg font-semibold">{t('emptyrepo.title')}</h2>
        <p className="text-sm text-fg-muted mt-1">{t('emptyrepo.help')}</p>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
        <div className="panel p-5 space-y-3 border-accent/30 bg-accent/5">
          <div className="text-sm font-semibold">{t('emptyrepo.quick.title')}</div>
          <p className="text-xs text-fg-muted">{t('emptyrepo.quick.desc')}</p>
          <button onClick={quickInit} disabled={busy} className="btn-primary text-sm w-full">
            {busy ? t('emptyrepo.quick.creating') : t('emptyrepo.quick.btn')}
          </button>
        </div>

        <div className="panel p-5 space-y-3">
          <div className="text-sm font-semibold">{t('emptyrepo.push.title')}</div>
          <p className="text-xs text-fg-muted">{t('emptyrepo.push.desc')}</p>
          <div className="relative">
            <pre className="bg-bg-subtle border border-line rounded p-2 text-xs font-mono whitespace-pre-wrap break-all">{pushExisting}</pre>
            <button onClick={() => copy(pushExisting)} className="absolute top-1.5 right-1.5 btn-ghost text-[10px] px-1.5">copy</button>
          </div>
        </div>
      </div>

      <div className="panel p-5 space-y-3">
        <div className="text-sm font-semibold">{t('emptyrepo.clone.title')}</div>
        <CloneRow label={t('emptyrepo.clone.http')} value={httpClone} onCopy={copy} />
        <CloneRow label={t('emptyrepo.clone.ssh')}  value={sshClone}  onCopy={copy} />
      </div>

      {fp && fp.fingerprint && (
        <div className="panel p-5 space-y-2 border-amber-900/30 bg-amber-950/10">
          <div className="text-sm font-semibold">{t('emptyrepo.fingerprint.title')}</div>
          <p className="text-xs text-fg-muted">{t('emptyrepo.fingerprint.help')}</p>
          <div className="flex items-center gap-2">
            <code className="font-mono text-xs flex-1 break-all bg-bg-subtle border border-line rounded px-2 py-1">{fp.fingerprint}</code>
            <button onClick={() => copy(fp.fingerprint)} className="btn-ghost text-xs">{t('emptyrepo.fingerprint.copy')}</button>
          </div>
          {fp.public_key && (
            <details>
              <summary className="text-xs text-fg-subtle cursor-pointer">authorized_keys</summary>
              <code className="block font-mono text-[10px] mt-1.5 break-all bg-bg-subtle border border-line rounded px-2 py-1">{fp.public_key}</code>
            </details>
          )}
        </div>
      )}
    </div>
  )
}

function CloneRow({ label, value, onCopy }: { label: string; value: string; onCopy: (s: string) => void }) {
  return (
    <div>
      <div className="text-[11px] text-fg-subtle mb-1">{label}</div>
      <div className="flex items-center gap-2">
        <code className="font-mono text-xs flex-1 break-all bg-bg-subtle border border-line rounded px-2 py-1">{value}</code>
        <button onClick={() => onCopy(value)} className="btn-ghost text-xs">copy</button>
      </div>
    </div>
  )
}
