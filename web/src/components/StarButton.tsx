import { Button } from 'minerva-design'
import { useEffect, useState } from 'react'
import { useT } from '../i18n'
import { toast } from './Toast'
import { Icon } from './Icon'
import { Stars } from '../api'
import viewStyles from './StarButton.module.css'

export default function StarButton({ owner, name }: { owner: string; name: string }) {
  const t = useT()
  const [state, setState] = useState<{ starred: boolean; count: number } | null>(null)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    Stars.status(owner, name).then(setState).catch(() => setState({ starred: false, count: 0 }))
  }, [owner, name])

  if (!state) return null

  async function toggle() {
    setBusy(true)
    try {
      const r = state!.starred ? await Stars.unstar(owner, name) : await Stars.star(owner, name)
      setState(r)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : t('common.failed'))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Button
      variant="outline"
      color="neutral"
      size="small"
      aria-pressed={state.starred}
      onClick={toggle}
      disabled={busy}
      startIcon={<Icon name="star" size={14} fill={state.starred ? 'currentColor' : 'none'} />}
      className={viewStyles['action']}
    >
      <span className={viewStyles['inner']}>
        <span>{t(state.starred ? 'repo.unstar' : 'repo.star')}</span>
        <span className={viewStyles['caption']}>{state.count}</span>
      </span>
    </Button>
  )
}
