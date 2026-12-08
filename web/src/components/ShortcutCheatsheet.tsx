import { Button, Modal, ModalBody, ModalFooter } from 'minerva-design'
import { useEffect, useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { useGlobalShortcuts } from '../hooks/keyboard'
import { useT } from '../i18n'
import viewStyles from './ShortcutCheatsheet.module.css'

export default function ShortcutCheatsheet() {
  const t = useT()
  const navigate = useNavigate()
  const [open, setOpen] = useState(false)
  const [pending, setPending] = useState<string | null>(null)
  const pendingRef = useRef<string | null>(null)
  useEffect(() => { pendingRef.current = pending }, [pending])
  const setPendingBoth = (v: string | null) => { pendingRef.current = v; setPending(v) }

  useEffect(() => {
    if (!pending) return
    const id = setTimeout(() => setPendingBoth(null), 1500)
    return () => clearTimeout(id)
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
    <Modal
      open={open}
      onOpenChange={setOpen}
      title={<h2 className={viewStyles['heading']}>{t('keys.title')}</h2>}
      size="small"
      closeLabel={t('common.close')}
    >
      <ModalBody>
        <table className={viewStyles['table']}>
          <tbody className="rows-table">
            {rows.map(([k, label]) => (
              <tr key={k}>
                <td className={viewStyles['cell']}>
                  {k.split(' ').map((part, i) => (
                    <kbd key={i} className={viewStyles['kbd']}>{part}</kbd>
                  ))}
                </td>
                <td className={viewStyles['cell-muted']}>{label}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </ModalBody>
      <ModalFooter>
        <Button variant="outline" color="neutral" size="small" onClick={() => setOpen(false)}>
          {t('common.close')}
        </Button>
      </ModalFooter>
    </Modal>
  )
}
