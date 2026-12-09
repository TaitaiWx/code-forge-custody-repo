import { Badge, Button, Empty, IconButton, Popover, PopoverContent, PopoverTrigger } from 'minerva-design'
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

  async function refresh() {
    try {
      const c = await Notifications.unreadCount()
      if (c.unread > prevCount.current) {
        setBumped(true)
        window.setTimeout(() => setBumped(false), 1500)
      }
      prevCount.current = c.unread
      setCount(c.unread)
      if (open) {
        const list = await Notifications.list(false, 30)
        setItems(list ?? [])
      }
    } catch {}
  }

  useEffect(() => {
    refresh()
    const interval = open ? 5000 : 15000
    const tt = setInterval(refresh, interval)
    return () => clearInterval(tt)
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
    <Popover open={open} onOpenChange={setOpen}>
      <span className={viewStyles['notifications-bell-content']}>
        <PopoverTrigger asChild>
          <IconButton
            icon={<Icon name="bell" size={17} />}
            label={count ? `${t('notif.title')} (${count})` : t('notif.title')}
            showTooltip={false}
            variant="ghost"
            color="neutral"
            size="small"
            className={viewStyles['notifications-bell-action']}
          />
        </PopoverTrigger>
        {count > 0 && (
          <Badge
            variant="solid"
            color="primary"
            size="small"
            content={count > 99 ? '99+' : count}
            className={`${viewStyles['notifications-bell-detail']} ${bumped ? viewStyles['notifications-bell-variant'] : ''}`}
          />
        )}
      </span>
      <PopoverContent aria-label={t('notif.title')} align="end" sideOffset={8} className={viewStyles['notifications-bell-viewport']}>
        <div className={viewStyles['notifications-bell-toolbar']}>
          <span className="muted-copy">{t('notif.title')}</span>
          {count > 0 && (
            <Button variant="ghost" color="primary" size="xsmall" onClick={markAll}>
              {t('notif.markallread')}
            </Button>
          )}
        </div>
        {items.length === 0 ? (
          <Empty size="small" description={t('notif.empty')} />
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
      </PopoverContent>
    </Popover>
  )
}
