import { Button, Popover, PopoverContent, PopoverTrigger, SegmentedControl } from 'minerva-design'
import { useEffect, useState } from 'react'
import { RepoClone, type CloneURLs } from '../api'
import { useT } from '../i18n'
import { Icon } from './Icon'
import { useToast } from './Toast'
import styles from './CloneURLBox.module.css'

export default function CloneURLBox({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const toast = useToast()
  const [urls, setUrls] = useState<CloneURLs | null>(null)
  const [mode, setMode] = useState<'https' | 'ssh'>('https')

  useEffect(() => {
    let active = true
    setUrls(null)
    RepoClone.urls(owner, name).then((value) => { if (active) setUrls(value) }).catch(() => {})
    return () => { active = false }
  }, [owner, name])
  if (!urls) return null
  const value = mode === 'https' ? urls.http_url : urls.ssh_url

  async function copy() {
    try {
      await navigator.clipboard.writeText(value)
      toast.success(t('common.copied'))
    } catch {
      toast.error(t('work.copyFailed'))
    }
  }

  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button
          variant="outline"
          color="neutral"
          size="small"
          startIcon={<Icon name="code" size={14} />}
          endIcon={<Icon name="chevronDown" size={12} />}
        >
          {t('repo.clone.btn')}
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className={styles.panel} aria-label={t('repo.clone.btn')}>
        <SegmentedControl<'https' | 'ssh'> size="small" value={mode} onChange={setMode}
          aria-label={t('work.cloneProtocol')} options={[{ value: 'https', label: 'HTTPS' }, { value: 'ssh', label: 'SSH' }]} />
        <div className={styles.command}>
          <code>{value}</code>
          <Button variant="ghost" color="neutral" size="small" onClick={copy} aria-label={t('common.copy')}>
            <Icon name="copy" size={15} />
          </Button>
        </div>
        {mode === 'ssh' && urls.ssh_host && <small>{t('work.sshHost')} · {urls.ssh_host}</small>}
      </PopoverContent>
    </Popover>
  )
}
