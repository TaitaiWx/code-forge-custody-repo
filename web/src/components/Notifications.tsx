import { Button, Card } from 'minerva-design'
import { useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { Notifications, type Notif } from '../api'
import RelativeTime from './RelativeTime'
import { useT } from '../i18n'
import viewStyles from './Notifications.module.css'
import { Icon } from './Icon'

export default function NotificationsBell() {
  const t = useT()
  const [open, setOpen] = useState(false)
  const [count, setCount] = useState(0)
  const [items, setItems] = useState<Notif[]>([])
  const [bumped, setBumped] = useState(false)
  const prevCount = useRef(0)
  const ref = useRef<HTMLDivElement>(null)

  async function refresh() {
    try {
      const c = await Notifications.unreadCount()
      setCount((prev) => {
        if (c.unread > prev) {
          setBumped(true)
          // Clear the pulse after the animation runs.
          window.setTimeout(() => setBumped(false), 1500)
        }
        prevCount.current = c.unread
        return c.unread
      })
      if (open) {
        const list = await Notifications.list(false, 30)
        setItems(list ?? [])
      }
    } catch {}
  }
  useEffect(() => {
    refresh()
    // 15s when closed, 5s when open (user is actively looking).
    const interval = open ? 5000 : 15000
    const tt = setInterval(refresh, interval)
    return () => clearInterval(tt)
  }, [open])

  useEffect(() => {
    function onClick(e: MouseEvent) {
      if (ref.current && !ref.current.contains(e.target as Node)) {
        setOpen(false)
      }
    }
    if (open) {
      document.addEventListener('mousedown', onClick)
      return () => document.removeEventListener('mousedown', onClick)
    }
  }, [open])

  async function markRead(id: number) {
    await Notifications.markRead(id)
    refresh()
  }
  async function markAll() {
    await Notifications.markAllRead()
    refresh()
  }

  return (
    <div className={viewStyles['notifications-bell-content']} ref={ref}>
      <Button variant="ghost" color="neutral" size="small"
        onClick={() => setOpen((v) => !v)}
        className={viewStyles['notifications-bell-action']}
        title={t('notif.title')}
      >
        <span className={viewStyles['notifications-bell-glyph']}><Icon name="bell" size={17} /></span>
        {count > 0 && (
          <span className={
            `${viewStyles['notifications-bell-detail']} ` +
            (bumped ? viewStyles['notifications-bell-variant'] : '')
          }>
            {count > 99 ? '99+' : count}
          </span>
        )}
      </Button>
      {open && (
        <Card padding="none" className={viewStyles['notifications-bell-viewport']}>
          <div className={viewStyles['notifications-bell-toolbar']}>
            <span className="muted-copy">{t('notif.title')}</span>
            {count > 0 && (
              <Button variant="ghost" color="neutral" size="small" onClick={markAll} className="accent-link">{t('notif.markallread')}</Button>
            )}
          </div>
          {items.length === 0 ? (
            <div className={viewStyles['notifications-bell-detail-centered']}>{t('notif.empty')}</div>
          ) : (
            <div className="rows">
              {items.map((n) => (
                <Link
                  key={n.id}
                  to={n.url || '/'}
                  onClick={() => { markRead(n.id); setOpen(false) }}
                  className={
                    `row-hover ${viewStyles['notifications-bell-link']} ` +
                    (n.read_at ? viewStyles['notifications-bell-variant-2'] : '')
                  }
                >
                  <div className={viewStyles['notifications-bell-detail-small']}>{n.summary}</div>
                  <div className={viewStyles['notifications-bell-row']}>
                    <span>{n.kind}</span>
                    <span>·</span>
                    <RelativeTime date={n.created_at} />
                  </div>
                </Link>
              ))}
            </div>
          )}
        </Card>
      )}
    </div>
  )
}
