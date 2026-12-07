import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { RepoClone, type CloneURLs } from '../api'
import { useT } from '../i18n'
import { useToast } from './Toast'
import viewStyles from './CloneURLBox.module.css'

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
    <div className={viewStyles['content']}>
      <Button variant="ghost" color="neutral" size="small"
        onClick={() => setOpen((v) => !v)}
        className={viewStyles['action']}
        aria-haspopup="menu"
        aria-expanded={open}
      >
        <span>{t('repo.clone.btn')}</span>
        <span className="secondary-copy">▾</span>
      </Button>
      {open && (
        <Card padding="none"
          className={viewStyles['section']}
          onMouseLeave={() => setOpen(false)}
        >
          <div className={viewStyles['row']}>
            <Button variant="ghost" color="neutral" size="small"
              onClick={() => setMode('https')}
              className={`${viewStyles['action-2']} ` + (mode === 'https' ? viewStyles['selected'] : viewStyles['muted'])}
            >HTTPS</Button>
            <Button variant="ghost" color="neutral" size="small"
              onClick={() => setMode('ssh')}
              className={`${viewStyles['action-2']} ` + (mode === 'ssh' ? viewStyles['selected'] : viewStyles['muted'])}
            >SSH</Button>
          </div>
          <div className="inline-controls">
            <code className={viewStyles['code']}>
              {value}
            </code>
            <Button variant="ghost" color="neutral" size="small" onClick={copy} className={viewStyles['action-compact']}>copy</Button>
          </div>
          {mode === 'ssh' && urls.ssh_host && (
            <div className={viewStyles['detail']}>
              host: <code className={viewStyles['code-2']}>{urls.ssh_host}</code>
            </div>
          )}
        </Card>
      )}
    </div>
  )
}
