import { useEffect, useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { useGlobalShortcuts } from '../hooks/keyboard'
import { useT } from '../i18n'

// Site-wide keyboard shortcuts:
//   ?  open the cheatsheet
//   /  focus the search box (if visible)
//   gr go to repos page
//   gd go to discover
//   gp go to packages
//   gs go to settings
//   ge go to admin (admins)
// Esc closes the cheatsheet.
//
// The `g`-prefixed bindings use a 1.5 s window to capture the second key
// (vim-style). Only the cheatsheet itself opens on `?`.
export default function ShortcutCheatsheet() {
  const t = useT()
  const navigate = useNavigate()
  const [open, setOpen] = useState(false)
  const [pending, setPending] = useState<string | null>(null)
  // Mirror `pending` into a ref so the shortcut handlers below read the
  // current value at call-time, not the value captured when the listener
  // was bound. Without this, a fast `g` → `r` sequence loses the race:
  // the `r` handler runs with a stale pending=null closure because React
  // hasn't yet re-rendered after setPending('g'). Playwright was reliably
  // hitting that race and reporting "g r didn't navigate".
  const pendingRef = useRef<string | null>(null)
  useEffect(() => { pendingRef.current = pending }, [pending])
  const setPendingBoth = (v: string | null) => { pendingRef.current = v; setPending(v) }

  // Reset pending after 1.5 s.
  useEffect(() => {
    if (!pending) return
    const id = setTimeout(() => setPendingBoth(null), 1500)
    return () => clearTimeout(id)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pending])

  useGlobalShortcuts({
    '?': () => setOpen(true),
    Esc: () => setOpen(false),
    '/': () => {
      const el = document.querySelector<HTMLInputElement>('input[type="search"], input[placeholder*="搜索"], input[placeholder*="Search"]')
      el?.focus()
    },
    g: () => setPendingBoth('g'),
    r: () => { if (pendingRef.current === 'g') { navigate('/repos'); setPendingBoth(null) } },
    d: () => { if (pendingRef.current === 'g') { navigate('/discover'); setPendingBoth(null) } },
    p: () => { if (pendingRef.current === 'g') { navigate('/packages'); setPendingBoth(null) } },
    s: () => { if (pendingRef.current === 'g') { navigate('/settings/keys'); setPendingBoth(null) } },
    e: () => { if (pendingRef.current === 'g') { navigate('/admin'); setPendingBoth(null) } },
    a: () => { if (pendingRef.current === 'g') { navigate('/account'); setPendingBoth(null) } },
  })

  if (!open) return null

  const rows: Array<[string, string]> = [
    ['?',   t('keys.cheatsheet')],
    ['/',   t('keys.search')],
    ['g r', t('keys.gotoRepos')],
    ['g d', t('keys.gotoDiscover')],
    ['g p', t('keys.gotoPackages')],
    ['g a', t('keys.gotoAccount')],
    ['g e', t('keys.gotoAdmin')],
    ['Esc', t('keys.close')],
  ]

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/40"
      onClick={() => setOpen(false)}>
      <div className="panel p-5 max-w-md w-full mx-4 space-y-3"
        onClick={(e) => e.stopPropagation()}>
        <div className="flex items-baseline justify-between">
          <h2 className="text-base font-semibold">{t('keys.title')}</h2>
          <button onClick={() => setOpen(false)} className="btn-ghost text-xs">{t('common.close')}</button>
        </div>
        <table className="w-full text-sm">
          <tbody className="rows-table">
            {rows.map(([k, label]) => (
              <tr key={k}>
                <td className="py-1.5 pl-2 pr-4 font-mono text-xs">
                  {k.split(' ').map((part, i) => (
                    <kbd key={i} className="bg-bg-subtle border border-line rounded px-1.5 py-0.5 mx-0.5">{part}</kbd>
                  ))}
                </td>
                <td className="py-1.5 text-fg-muted">{label}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  )
}
