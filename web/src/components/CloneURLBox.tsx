import { useEffect, useState } from 'react'
import { RepoClone, type CloneURLs } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'

// Compact "Clone" widget rendered on every populated repo page.
// Renders an HTTPS/SSH switch and a copy button. Honors FORGED_PUBLIC_URL
// (resolved server-side) so behind a reverse proxy users see the public host.
export default function CloneURLBox({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const toast = useToast()
  const [urls, setUrls] = useState<CloneURLs | null>(null)
  const [mode, setMode] = useState<'https' | 'ssh'>('https')
  const [open, setOpen] = useState(false)

  useEffect(() => {
    RepoClone.urls(owner, name).then(setUrls).catch(() => {})
  }, [owner, name])

  if (!urls) return null

  const value = mode === 'https' ? urls.http_url : urls.ssh_url
  function copy() {
    navigator.clipboard.writeText(value)
    toast.success(t('common.copied'))
  }

  return (
    <div className="relative">
      <button
        onClick={() => setOpen((v) => !v)}
        className="btn-ghost text-xs flex items-center gap-1"
        aria-haspopup="menu"
        aria-expanded={open}
      >
        <span>{t('repo.clone.btn')}</span>
        <span className="text-fg-subtle">▾</span>
      </button>
      {open && (
        <div
          className="absolute right-0 mt-1 z-20 w-[420px] panel p-3 space-y-2 shadow-lg"
          onMouseLeave={() => setOpen(false)}
        >
          <div className="flex gap-1 text-xs">
            <button
              onClick={() => setMode('https')}
              className={'px-2 py-1 rounded ' + (mode === 'https' ? 'bg-accent/15 text-accent' : 'text-fg-muted hover:text-fg')}
            >HTTPS</button>
            <button
              onClick={() => setMode('ssh')}
              className={'px-2 py-1 rounded ' + (mode === 'ssh' ? 'bg-accent/15 text-accent' : 'text-fg-muted hover:text-fg')}
            >SSH</button>
          </div>
          <div className="flex items-center gap-2">
            <code className="font-mono text-xs flex-1 break-all bg-bg-subtle border border-line rounded px-2 py-1">
              {value}
            </code>
            <button onClick={copy} className="btn-ghost text-xs">copy</button>
          </div>
          {mode === 'ssh' && urls.ssh_host && (
            <div className="text-[11px] text-fg-subtle">
              host: <code className="font-mono">{urls.ssh_host}</code>
            </div>
          )}
        </div>
      )}
    </div>
  )
}
