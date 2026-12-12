import { Button, Card } from 'minerva-design'
import { useEffect, useState } from 'react'
import { SavedReplies, type SavedReply } from '../api'
import { useT } from '../i18n'
import viewStyles from './SavedReplyMenu.module.css'

export default function SavedReplyMenu({ onInsert }: { onInsert: (text: string) => void }) {
  const t = useT()
  const [list, setList] = useState<SavedReply[]>([])
  const [open, setOpen] = useState(false)
  useEffect(() => {
    SavedReplies.list().then((l) => setList(l ?? [])).catch(() => setList([]))
  }, [])
  if (list.length === 0) return null
  return (
    <div className={viewStyles['content']}>
      <Button variant="ghost" color="neutral" size="small"
        type="button"
        onClick={() => setOpen((v) => !v)}
        className={viewStyles['action']}
        aria-expanded={open}
      >
        {t('work.savedReplies')}
      </Button>
      {open && (
        <Card padding="none" className={viewStyles['viewport']}>
          {list.map((r) => (
            <Button variant="ghost" color="neutral" size="small"
              key={r.id}
              type="button"
              onClick={() => { onInsert(r.body); setOpen(false) }}
              className={viewStyles['action-wide']}
            >
              <div className={viewStyles['detail']}>{r.title}</div>
              <div className={viewStyles['title']}>{r.body}</div>
            </Button>
          ))}
        </Card>
      )}
    </div>
  )
}
