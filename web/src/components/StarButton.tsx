import { useEffect, useState } from 'react'
import { Stars } from '../api'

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
    <button onClick={toggle} disabled={busy} className="btn-secondary text-xs flex items-center gap-1.5">
      <span>{state.starred ? '★' : '☆'}</span>
      <span>{state.starred ? 'Starred' : 'Star'}</span>
      <span className="text-fg-subtle bg-bg-hover rounded-full px-1.5 ml-0.5">{state.count}</span>
    </button>
  )
}
