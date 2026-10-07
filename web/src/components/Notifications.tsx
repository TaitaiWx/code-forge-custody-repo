import { useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { Notifications, type Notif } from '../api'
import RelativeTime from './RelativeTime'
import { useT } from '../i18n'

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
    <div className="relative" ref={ref}>
      <button
        onClick={() => setOpen((v) => !v)}
        className="btn-ghost relative px-2"
        title={t('notif.title')}
      >
        <span>🔔</span>
        {count > 0 && (
          <span className={
            'absolute -top-0.5 -right-0.5 bg-accent text-bg text-[10px] rounded-full min-w-[16px] h-4 flex items-center justify-center px-1 ' +
            (bumped ? 'animate-pulse ring-2 ring-accent/40' : '')
          }>
            {count > 99 ? '99+' : count}
          </span>
        )}
      </button>
      {open && (
        <div className="absolute right-0 mt-1 w-[min(24rem,calc(100vw-2rem))] panel shadow-xl z-50 max-h-[480px] overflow-auto">
          <div className="flex items-center justify-between px-3 py-2 bg-bg-subtle text-xs">
            <span className="text-fg-muted">{t('notif.title')}</span>
            {count > 0 && (
              <button onClick={markAll} className="text-accent hover:underline">{t('notif.markallread')}</button>
            )}
          </div>
          {items.length === 0 ? (
            <div className="p-6 text-center text-sm text-fg-subtle">{t('notif.empty')}</div>
          ) : (
            <div className="rows">
              {items.map((n) => (
                <Link
                  key={n.id}
                  to={n.url || '/'}
                  onClick={() => { markRead(n.id); setOpen(false) }}
                  className={
                    'block px-3 py-2 row-hover ' +
                    (n.read_at ? 'opacity-60' : '')
                  }
                >
                  <div className="text-sm text-fg">{n.summary}</div>
                  <div className="text-xs text-fg-subtle mt-1 flex gap-2">
                    <span>{n.kind}</span>
                    <span>·</span>
                    <RelativeTime date={n.created_at} />
                  </div>
                </Link>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  )
}
