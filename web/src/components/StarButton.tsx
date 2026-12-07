import { Button } from 'minerva-design'
import { useEffect, useState } from 'react'
import { Stars } from '../api'
import viewStyles from './StarButton.module.css'

export default function StarButton({ owner, name }: { owner: string; name: string }) {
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
    } finally {
      setBusy(false)
    }
  }
  return (
    <Button variant="outline" color="neutral" size="small" onClick={toggle} disabled={busy} className={viewStyles['action']}>
      <span>{state.starred ? '★' : '☆'}</span>
      <span>{state.starred ? 'Starred' : 'Star'}</span>
      <span className={viewStyles['caption']}>{state.count}</span>
    </Button>
  )
}
