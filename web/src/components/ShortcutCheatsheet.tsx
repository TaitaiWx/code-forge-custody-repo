import { Button, Modal, ModalBody, ModalFooter, TableRoot, TableBody, TableRow, TableCell } from 'minerva-design'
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
    g: () => setPendingBoth('g'),
    r: () => { if (pendingRef.current === 'g') { navigate('/repos'); setPendingBoth(null) } },
    b: () => { if (pendingRef.current === 'g') { navigate('/pipelines'); setPendingBoth(null) } },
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
    ['g b', t('history.workspace')],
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
        <TableRoot size="small" aria-label={t('keys.title')} className={viewStyles['table']}>
          <TableBody className="rows-table">
            {rows.map(([k, label]) => (
              <TableRow key={k}>
                <TableCell className={viewStyles['cell']}>
                  {k.split(' ').map((part, i) => (
                    <kbd key={i} className={viewStyles['kbd']}>{part}</kbd>
                  ))}
                </TableCell>
                <TableCell className={viewStyles['cell-muted']}>{label}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </TableRoot>
      </ModalBody>
      <ModalFooter>
        <Button variant="outline" color="neutral" size="small" onClick={() => setOpen(false)}>
          {t('common.close')}
        </Button>
      </ModalFooter>
    </Modal>
  )
}
