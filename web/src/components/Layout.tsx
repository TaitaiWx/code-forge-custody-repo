import { Button, Input } from 'minerva-design'
import { FormEvent, useRef, useState } from 'react'
import { Link, useLocation, useNavigate } from 'react-router-dom'
import { Auth, type User } from '../api'
import NotificationsBell from './Notifications'
import { useLang, useT } from '../i18n'
import { useTheme } from '../theme'
import { useGlobalKey } from '../hooks'
import viewStyles from './Layout.module.css'

type Props = {
  // Nullable so anonymous visitors can browse public repo pages. The
  // backend serves public repo data without auth; rendering an "anon"
  // shell here lets the SPA show that data instead of forcing a login
  // bounce on `/:owner/:name`.
  user: User | null
  onLogout: () => void
  children: React.ReactNode
}

export default function Layout({ user, onLogout, children }: Props) {
  const navigate = useNavigate()
  const loc = useLocation()
  const t = useT()
  const [lang, setLang] = useLang()
  const { theme, toggle: toggleTheme } = useTheme()
  const [q, setQ] = useState('')
  const [menuOpen, setMenuOpen] = useState(false)
  const searchRef = useRef<HTMLInputElement>(null)

  // Press "/" anywhere to focus the search box (skip when already in a field).
  useGlobalKey(
    (e) => e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey,
    (e) => { e.preventDefault(); searchRef.current?.focus(); searchRef.current?.select() },
  )

  async function handleLogout() {
    try {
      await Auth.logout()
    } catch {}
    onLogout()
    navigate('/login', { replace: true })
  }

  function handleSearch(e: FormEvent) {
    e.preventDefault()
    if (!q.trim()) return
    navigate(`/search?q=${encodeURIComponent(q.trim())}`)
    setMenuOpen(false)
  }

  const navItem = (to: string, label: string) => {
    const active =
      to === '/repos' ? loc.pathname === '/repos' || loc.pathname === '/' : loc.pathname.startsWith(to)
    return (
      <Link
        key={to}
        to={to}
        onClick={() => setMenuOpen(false)}
        className={
          `${viewStyles['nav-item-link']} ` +
          (active ? viewStyles['nav-item-selected'] : viewStyles['nav-item-muted'])
        }
      >
        {label}
      </Link>
    )
  }

  const isOrgsActive = loc.pathname.startsWith('/orgs')
  const orgsItem = (
    <Link
      key="/orgs/new"
      to="/orgs/new"
      onClick={() => setMenuOpen(false)}
      className={
        `${viewStyles['nav-item-link']} ` +
        (isOrgsActive ? viewStyles['nav-item-selected'] : viewStyles['nav-item-muted'])
      }
    >
      {t('nav.orgs')}
    </Link>
  )

  const navItems = [
    navItem('/repos', t('nav.repos')),
    orgsItem,
    navItem('/discover', t('nav.discover')),
    navItem('/packages', t('nav.packages')),
    user ? navItem('/catalog', t('nav.catalog')) : null,
    navItem('/import', t('nav.import')),
    navItem('/settings/keys', t('nav.settings')),
    user?.is_admin ? navItem('/admin', t('nav.admin')) : null,
  ]

  return (
    <div className={viewStyles['stack']}>
      <header className={viewStyles['header']}>
        <div className={viewStyles['row']}>
          <Link to="/repos" className={viewStyles['link']}>
            forged
          </Link>
          <span className={viewStyles['caption']}>/</span>
          {/* Desktop nav */}
          <nav className={viewStyles['nav']}>{navItems}</nav>
          <form onSubmit={handleSearch} className={viewStyles['form']}>
            <Input
              ref={searchRef}
              value={q}
              onChange={(e) => setQ(e.target.value)}
              placeholder={t('nav.search.placeholder')}
              className={viewStyles['field']}
            />
          </form>
          <div className={viewStyles['detail']}>
            <Button variant="ghost" color="neutral" size="small"
              onClick={toggleTheme}
              className={viewStyles['action']}
              title={theme === 'dark' ? t('theme.light') : t('theme.dark')}
            >
              {theme === 'dark' ? '☼' : '☾'}
            </Button>
            <Button variant="ghost" color="neutral" size="small"
              onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')}
              className={viewStyles['action']}
              title="Language"
            >
              {t('lang.toggle')}
            </Button>
            {user ? <NotificationsBell /> : null}
            {user ? (
              <>
                <Link to={`/users/${user.username}`} className={viewStyles['link-muted']}>{user.username}</Link>
                <Button variant="ghost" color="neutral" size="small" onClick={handleLogout} >{t('nav.signout')}</Button>
              </>
            ) : (
              <Link to="/login" className="btn-ghost">{t('nav.signin') || 'sign in'}</Link>
            )}
          </div>
          {/* Mobile burger */}
          <Button variant="ghost" color="neutral" size="small"
            className={viewStyles['menu-action']}
            aria-label="menu"
            onClick={() => setMenuOpen((v) => !v)}
          >
            {menuOpen ? '✕' : '≡'}
          </Button>
        </div>
        {/* Mobile menu drawer */}
        {menuOpen && (
          <div className={viewStyles['content']}>
            <div className={viewStyles['stack-spaced']}>
              <form onSubmit={handleSearch}>
                <Input
                  value={q}
                  onChange={(e) => setQ(e.target.value)}
                  placeholder={t('nav.search.placeholder')}
                  className={viewStyles['field-compact']}
                />
              </form>
              <nav className={viewStyles['nav-dense']}>{navItems}</nav>
              <div className={viewStyles['row-spaced']}>
                <Button variant="ghost" color="neutral" size="small" onClick={toggleTheme} className={viewStyles['action']}>
                  {theme === 'dark' ? '☼' : '☾'}
                </Button>
                <Button variant="ghost" color="neutral" size="small" onClick={() => setLang(lang === 'zh' ? 'en' : 'zh')} className={viewStyles['action']}>
                  {t('lang.toggle')}
                </Button>
                {user ? <NotificationsBell /> : null}
                {user ? (
                  <>
                    <Link to={`/users/${user.username}`} className={viewStyles['link-2']}>{user.username}</Link>
                    <Button variant="ghost" color="neutral" size="small" onClick={handleLogout} >{t('nav.signout')}</Button>
                  </>
                ) : (
                  <Link to="/login" className={`btn-ghost ${viewStyles['link-3']}`}>{t('nav.signin') || 'sign in'}</Link>
                )}
              </div>
            </div>
          </div>
        )}
      </header>
      <main className={viewStyles['main']}>
        <div className={viewStyles['content-2']}>{children}</div>
      </main>
      <footer className={viewStyles['footer']}>
        <div className={viewStyles['toolbar']}>
          <span className="single-line-copy">{t('app.tagline')}</span>
          <div className="inline-controls-spaced">
            <a href="/api/docs" target="_blank" rel="noopener" className={viewStyles['link-4']}>API</a>
            <a href="/api/health" target="_blank" rel="noopener" className={viewStyles['link-4']}>{t('app.status')}</a>
          </div>
        </div>
      </footer>
    </div>
  )
}
