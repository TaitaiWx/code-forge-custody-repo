import { Button, Card, Input } from 'minerva-design'
import { useEffect, useRef, useState } from 'react'
import { UserSearch } from '../api'
import { useT } from '../i18n'
import viewStyles from './UserPicker.module.css'

type Hit = { username: string; email: string; is_admin: boolean }

// Debounced username/email autocomplete used by reviewer + collaborator pickers.
// Keeps form behavior intact (controlled value mirrors a hidden input);
// arrow keys and enter navigate the dropdown.
export default function UserPicker({
  value, onChange, onPick, placeholder, autoFocus,
}: {
  value: string
  onChange: (v: string) => void
  onPick?: (u: Hit) => void
  placeholder?: string
  autoFocus?: boolean
}) {
  const t = useT()
  const [hits, setHits] = useState<Hit[] | null>(null)
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(0)
  const timer = useRef<number | null>(null)

  useEffect(() => {
    if (!value || value.length < 1) {
      setHits(null)
      return
    }
    if (timer.current) window.clearTimeout(timer.current)
    timer.current = window.setTimeout(async () => {
      try {
        const r = await UserSearch.query(value)
        setHits(r)
        setActive(0)
      } catch { setHits([]) }
    }, 180)
    return () => { if (timer.current) window.clearTimeout(timer.current) }
  }, [value])

  function pick(h: Hit) {
    onChange(h.username)
    if (onPick) onPick(h)
    setOpen(false)
    setHits(null)
  }

  return (
    <div className={viewStyles['content']}>
      <Input
        value={value}
        onChange={(e) => { onChange(e.target.value); setOpen(true) }}
        onFocus={() => setOpen(true)}
        onBlur={() => window.setTimeout(() => setOpen(false), 150)}
        onKeyDown={(e) => {
          if (!open || !hits || hits.length === 0) return
          if (e.key === 'ArrowDown') { e.preventDefault(); setActive((i) => Math.min(i + 1, hits.length - 1)) }
          else if (e.key === 'ArrowUp') { e.preventDefault(); setActive((i) => Math.max(i - 1, 0)) }
          else if (e.key === 'Enter' && hits[active]) { e.preventDefault(); pick(hits[active]) }
          else if (e.key === 'Escape') { setOpen(false) }
        }}
        placeholder={placeholder ?? t('userpicker.placeholder')}

        autoFocus={autoFocus}
        autoComplete="off"
      />
      {open && hits !== null && (
        <Card padding="none" className={viewStyles['viewport']}>
          {hits.length === 0 ? (
            <div className={viewStyles['detail']}>{t('userpicker.empty')}</div>
          ) : hits.map((h, i) => (
            <Button variant="ghost" color="neutral" size="small"
              key={h.username}
              type="button"
              onMouseDown={(e) => { e.preventDefault(); pick(h) }}
              onMouseEnter={() => setActive(i)}
              className={
                `${viewStyles['action']} ` +
                (i === active ? viewStyles['selected'] : viewStyles['muted'])
              }
            >
              <span className={viewStyles['detail-2']}>{h.username}</span>
              <span className={viewStyles['caption']}>{h.email}</span>
              {h.is_admin && <span className={viewStyles['status']}>admin</span>}
            </Button>
          ))}
        </Card>
      )}
    </div>
  )
}
